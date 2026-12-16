//! 否决一条开放陈述会排一次类型化重算（#1366）：陈述全没了的类型化行退掉，
//! 还有别的活陈述撑着的行留着。排不进去时否决照样成功：作废已经提交，下一次对齐会重算。

use sqlx::MySqlPool;
use utopia_store::{graph, materialize, phrase_bindings};
use uuid::Uuid;

#[tokio::test]
async fn rejecting_a_statement_queues_the_recompute_and_retires_only_unsupported_rows(
) -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = utopia_store::test_db::pool(&url).await?;
    let [org, ws, kb, class, alone, shared, place, property, binding, only, first, second] =
        std::array::from_fn(|_| Uuid::now_v7());
    let run = async {
        // Hill Mill's typed row stands on two statements, Harbor Bakery's on one
        sqlx::raw_sql(&format!(
            "INSERT INTO organizations(id,name) VALUES (UUID_TO_BIN('{org}'),'reject-typed');
             INSERT INTO workspaces(id,org_id,name) VALUES (UUID_TO_BIN('{ws}'),UUID_TO_BIN('{org}'),'reject-typed');
             INSERT INTO knowledge_bases(id,workspace_id,name) VALUES (UUID_TO_BIN('{kb}'),UUID_TO_BIN('{ws}'),'reject-typed');
             INSERT INTO entity_types(id,kb_id,`key`,label) VALUES (UUID_TO_BIN('{class}'),UUID_TO_BIN('{kb}'),'thing','Thing');
             INSERT INTO entities(id,kb_id,type_id,canonical_name, attrs) VALUES
                  (UUID_TO_BIN('{alone}'),UUID_TO_BIN('{kb}'),UUID_TO_BIN('{class}'),'Harbor Bakery', CAST('{{}}' AS JSON)),
                  (UUID_TO_BIN('{shared}'),UUID_TO_BIN('{kb}'),UUID_TO_BIN('{class}'),'Hill Mill', CAST('{{}}' AS JSON)),
                  (UUID_TO_BIN('{place}'),UUID_TO_BIN('{kb}'),UUID_TO_BIN('{class}'),'Port Ellen', CAST('{{}}' AS JSON));
             INSERT INTO relation_types (id,kb_id,`key`,label,temporal)
                  VALUES (UUID_TO_BIN('{property}'),UUID_TO_BIN('{kb}'),'based_in','based in','state');
             INSERT INTO phrase_bindings
                  (id,kb_id,phrase,subject_type_id,object_type_id,object_is_value,
                   relation_type_id,direction,status, examples)
                  VALUES (UUID_TO_BIN('{binding}'),UUID_TO_BIN('{kb}'),'is based in',UUID_TO_BIN('{class}'),UUID_TO_BIN('{class}'),false,UUID_TO_BIN('{property}'),'forward','bound', CAST('[]' AS JSON));
             INSERT INTO facts (id,kb_id,subject_id,object_id,layer,phrase,confidence) VALUES
                  (UUID_TO_BIN('{only}'),UUID_TO_BIN('{kb}'),UUID_TO_BIN('{alone}'),UUID_TO_BIN('{place}'),'open','is based in',0.9),
                  (UUID_TO_BIN('{first}'),UUID_TO_BIN('{kb}'),UUID_TO_BIN('{shared}'),UUID_TO_BIN('{place}'),'open','is based in',0.9),
                  (UUID_TO_BIN('{second}'),UUID_TO_BIN('{kb}'),UUID_TO_BIN('{shared}'),UUID_TO_BIN('{place}'),'open','is based in',0.8);"
        ))
        .execute(&pool)
        .await?;
        materialize::materialize(&pool, kb).await?;
        let row = |subject: Uuid| {
            let pool = pool.clone();
            async move {
                sqlx::query_scalar::<_, Uuid>(
                    "SELECT id FROM facts WHERE kb_id = ? AND subject_id = ? AND layer = 'typed'
                       AND predicate_id = ? AND invalidated_at IS NULL",
                )
                .bind(kb)
                .bind(subject)
                .bind(property)
                .fetch_optional(&pool)
                .await
            }
        };
        let (Some(lone), Some(both)) = (row(alone).await?, row(shared).await?) else {
            anyhow::bail!("the bound statements were not typed");
        };
        sqlx::query("DELETE FROM jobs WHERE (CAST(JSON_UNQUOTE(JSON_EXTRACT(payload, '$.kb_id')) AS CHAR) COLLATE utf8mb4_0900_as_cs) = ?")
            .bind(kb.to_string())
            .execute(&pool)
            .await?;

        graph::reject_fact(&pool, kb, only).await?;
        graph::reject_fact(&pool, kb, first).await?;
        let queued: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM jobs WHERE kind = ? AND (CAST(JSON_UNQUOTE(JSON_EXTRACT(payload, '$.kb_id')) AS CHAR) COLLATE utf8mb4_0900_as_cs) = ? AND status = 'queued'",
        )
        .bind(phrase_bindings::MATERIALIZE_KIND)
        .bind(kb.to_string())
        .fetch_one(&pool)
        .await?;
        assert_eq!(queued, 1, "a rejected statement queues one recompute, and a second reject does not queue another");

        materialize::materialize(&pool, kb).await?;
        assert_eq!(row(alone).await?, None, "the row whose only statement was rejected retires");
        assert_eq!(row(shared).await?, Some(both), "the row another live statement supports stays");
        assert_ne!(lone, both);
        anyhow::Ok(())
    }
    .await;
    sqlx::query("DELETE FROM jobs WHERE (CAST(JSON_UNQUOTE(JSON_EXTRACT(payload, '$.kb_id')) AS CHAR) COLLATE utf8mb4_0900_as_cs) = ?")
        .bind(kb.to_string())
        .execute(&pool)
        .await?;
    sqlx::query("DELETE FROM knowledge_bases WHERE id = ?")
        .bind(kb)
        .execute(&pool)
        .await?;
    sqlx::query("DELETE FROM organizations WHERE id = ?")
        .bind(org)
        .execute(&pool)
        .await?;
    run
}

/// 重算排不进队列时否决仍然成功：陈述作废了，队列里没有重算任务，调用方拿到的是 Ok 而不是 500。
/// 用 `jobs` 上的 BEFORE INSERT 触发器只拒本测试这个库的物化任务来制造入队失败。
#[tokio::test]
async fn rejecting_still_succeeds_when_the_recompute_cannot_be_queued() -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = utopia_store::test_db::pool(&url).await?;
    let [org, ws, kb, class, who, place, fact] = std::array::from_fn(|_| Uuid::now_v7());
    let guard = format!("reject_without_queue_{}", kb.simple());
    let run = async {
        sqlx::raw_sql(&format!(
            "INSERT INTO organizations(id,name) VALUES (UUID_TO_BIN('{org}'),'reject-no-queue');
             INSERT INTO workspaces(id,org_id,name) VALUES (UUID_TO_BIN('{ws}'),UUID_TO_BIN('{org}'),'reject-no-queue');
             INSERT INTO knowledge_bases(id,workspace_id,name) VALUES (UUID_TO_BIN('{kb}'),UUID_TO_BIN('{ws}'),'reject-no-queue');
             INSERT INTO entity_types(id,kb_id,`key`,label) VALUES (UUID_TO_BIN('{class}'),UUID_TO_BIN('{kb}'),'thing','Thing');
             INSERT INTO entities(id,kb_id,type_id,canonical_name, attrs) VALUES
                  (UUID_TO_BIN('{who}'),UUID_TO_BIN('{kb}'),UUID_TO_BIN('{class}'),'Harbor Bakery', CAST('{{}}' AS JSON)),
                  (UUID_TO_BIN('{place}'),UUID_TO_BIN('{kb}'),UUID_TO_BIN('{class}'),'Port Ellen', CAST('{{}}' AS JSON));
             INSERT INTO facts (id,kb_id,subject_id,object_id,layer,phrase,confidence) VALUES
                  (UUID_TO_BIN('{fact}'),UUID_TO_BIN('{kb}'),UUID_TO_BIN('{who}'),UUID_TO_BIN('{place}'),'open','is based in',0.9);
             CREATE TRIGGER {guard} BEFORE INSERT ON jobs FOR EACH ROW
             BEGIN
               IF NEW.kind = '{kind}' AND (CAST(JSON_UNQUOTE(JSON_EXTRACT(NEW.payload, '$.kb_id')) AS CHAR) COLLATE utf8mb4_0900_as_cs) = '{kb}' THEN
                 SIGNAL SQLSTATE '45000' SET MESSAGE_TEXT = 'test rejects the recompute queue';
               END IF;
             END;",
            kind = phrase_bindings::MATERIALIZE_KIND,
        ))
        .execute(&pool)
        .await?;

        graph::reject_fact(&pool, kb, fact).await?;

        let (invalidated,): (bool,) =
            sqlx::query_as("SELECT invalidated_at IS NOT NULL FROM facts WHERE id = ?")
                .bind(fact)
                .fetch_one(&pool)
                .await?;
        assert!(invalidated, "the statement is retracted although the queue refused");
        let queued: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM jobs WHERE kind = ? AND (CAST(JSON_UNQUOTE(JSON_EXTRACT(payload, '$.kb_id')) AS CHAR) COLLATE utf8mb4_0900_as_cs) = ?",
        )
        .bind(phrase_bindings::MATERIALIZE_KIND)
        .bind(kb.to_string())
        .fetch_one(&pool)
        .await?;
        assert_eq!(queued, 0, "nothing was queued");
        assert!(
            matches!(
                graph::reject_fact(&pool, kb, fact).await,
                Err(utopia_core::AppError::NotFound)
            ),
            "a second reject of the retracted statement is 404, as before"
        );
        anyhow::Ok(())
    }
    .await;
    sqlx::raw_sql(&format!("DROP TRIGGER IF EXISTS {guard}"))
        .execute(&pool)
        .await?;
    sqlx::query("DELETE FROM knowledge_bases WHERE id = ?")
        .bind(kb)
        .execute(&pool)
        .await?;
    sqlx::query("DELETE FROM organizations WHERE id = ?")
        .bind(org)
        .execute(&pool)
        .await?;
    run
}