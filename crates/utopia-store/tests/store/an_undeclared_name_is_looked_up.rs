//! `existing_by_name`（#559）：一个没声明的主宾是不是库里已经有的东西。
//! 不问类型，认别名，并掉的不算；没有就是没有。

use sqlx::MySqlPool;
use uuid::Uuid;

struct Fixture {
    org: Uuid,
    kb: Uuid,
    acme: Uuid,
    merged: Uuid,
}

async fn seed(pool: &MySqlPool) -> anyhow::Result<Fixture> {
    let (org, ws, kb) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
    let (organization, acme, merged) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
    sqlx::query("INSERT INTO organizations (id, name) VALUES (?, 'lookup-test')")
        .bind(org)
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO workspaces (id, org_id, name) VALUES (?, ?, 'lookup-test')")
        .bind(ws)
        .bind(org)
        .execute(pool)
        .await?;
    sqlx::query(
        "INSERT INTO knowledge_bases (id, workspace_id, name) VALUES (?, ?, 'lookup-test')",
    )
    .bind(kb)
    .bind(ws)
    .execute(pool)
    .await?;
    sqlx::query("INSERT INTO entity_types (id, kb_id, `key`, label) VALUES (?, ?, 'organization', 'Organization')")
        .bind(organization)
        .bind(kb)
        .execute(pool)
        .await?;
    // 有类型的、带别名的一个；并掉的一个（同名，不该被找到）。
    // 别名是一条名字事实（0041），不再是 entities 上的一列
    sqlx::query(
        "INSERT INTO entities (id, kb_id, type_id, canonical_name)
         VALUES (?, ?, ?, 'Acme Corporation')",
    )
    .bind(acme)
    .bind(kb)
    .bind(organization)
    .execute(pool)
    .await?;
    utopia_store::names::record(pool, kb, acme, "Acme Corporation", None, None).await?;
    utopia_store::names::record(pool, kb, acme, "ACME", None, None).await?;
    sqlx::query(
        "INSERT INTO entities (id, kb_id, canonical_name, merged_into) VALUES (?, ?, 'Nova Labs', ?)",
    )
    .bind(merged)
    .bind(kb)
    .bind(acme)
    .execute(pool)
    .await?;
    Ok(Fixture {
        org,
        kb,
        acme,
        merged,
    })
}

async fn teardown(pool: &MySqlPool, f: &Fixture) -> anyhow::Result<()> {
    sqlx::query("DELETE FROM knowledge_bases WHERE id = ?")
        .bind(f.kb)
        .execute(pool)
        .await?;
    sqlx::query("DELETE FROM organizations WHERE id = ?")
        .bind(f.org)
        .execute(pool)
        .await?;
    Ok(())
}

#[tokio::test]
async fn a_known_name_is_found_by_any_spelling_and_an_unknown_one_is_not() -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = utopia_store::test_db::pool(&url).await?;
    let f = seed(&pool).await?;
    let run = async {
        let find = |name: &'static str| {
            let pool = pool.clone();
            async move { utopia_store::resolution::existing_by_name(&pool, f.kb, name).await }
        };
        assert_eq!(find("Acme Corporation").await?, Some(f.acme), "原名");
        assert_eq!(find("acme corporation").await?, Some(f.acme), "大小写不论");
        assert_eq!(find("ACME").await?, Some(f.acme), "别名也算");
        assert_eq!(
            find("Acme").await?,
            Some(f.acme),
            "泛用后缀词干互推：Acme ↔ Acme Corporation"
        );
        assert_eq!(find("Nova Labs").await?, None, "并掉的不算");
        assert_eq!(find("lawsuit against Acme").await?, None, "描述不是实体");
        let _ = f.merged;
        anyhow::Ok(())
    }
    .await;
    teardown(&pool, &f).await?;
    run
}

#[tokio::test]
async fn markdown_mentions_recall_names_in_either_order() -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = utopia_store::test_db::pool(&url).await?;
    let f = seed(&pool).await?;
    let run = async {
        // Open-graph extraction resolves names before they have an ontology type.
        sqlx::query("UPDATE entities SET type_id = NULL WHERE id = ?")
            .bind(f.acme)
            .execute(&pool)
            .await?;
        utopia_store::names::record(&pool, f.kb, f.acme, "`docs/setup.md`", None, None).await?;
        for mention in [
            "**Acme Corporation**",
            "__Acme Corporation__",
            "**ACME**",
            "docs/setup.md",
            "`docs/setup.md`",
        ] {
            assert_eq!(
                utopia_store::resolution::existing_by_name(&pool, f.kb, mention).await?,
                Some(f.acme),
                "{mention} must recall the existing name"
            );
            let resolved = utopia_store::resolution::resolve_mention(
                &pool,
                f.kb,
                None,
                mention,
                None,
                None,
                None,
                &[],
            )
            .await?;
            assert_eq!(resolved.entity_id, f.acme);
            assert!(!resolved.created);
            assert!(resolved.reviews.is_empty());
        }
        let canonical: String =
            sqlx::query_scalar("SELECT canonical_name FROM entities WHERE id = ?")
                .bind(f.acme)
                .fetch_one(&pool)
                .await?;
        assert_eq!(canonical, "Acme Corporation");

        // Marked-first names must remain recallable by later plain mentions.
        let written = "**Pump 2**";
        let created = utopia_store::resolution::resolve_mention(
            &pool,
            f.kb,
            None,
            written,
            None,
            None,
            None,
            &[],
        )
        .await?;
        assert!(created.created);
        let canonical: String =
            sqlx::query_scalar("SELECT canonical_name FROM entities WHERE id = ?")
                .bind(created.entity_id)
                .fetch_one(&pool)
                .await?;
        assert_eq!(canonical, "Pump 2");
        let recorded: String = sqlx::query_scalar(
            "SELECT (CAST(JSON_UNQUOTE(JSON_EXTRACT(object_value, '$.value')) AS CHAR) COLLATE utf8mb4_0900_as_cs) FROM facts
             WHERE subject_id = ? AND predicate_id = ?",
        )
        .bind(created.entity_id)
        .bind(utopia_store::names::ensure_known_as(&pool, f.kb).await?)
        .fetch_one(&pool)
        .await?;
        assert_eq!(recorded, "Pump 2");
        let recalled = utopia_store::resolution::resolve_mention(
            &pool,
            f.kb,
            None,
            "Pump 2",
            None,
            None,
            None,
            &[],
        )
        .await?;
        assert_eq!(recalled.entity_id, created.entity_id);
        assert!(!recalled.created);
        assert!(recalled.reviews.is_empty());
        anyhow::Ok(())
    }
    .await;
    teardown(&pool, &f).await?;
    run
}
