//! 绑到属性上的开放陈述算成类型化行时，值按属性的 datatype 与单位读（`materialize::attribute_value`）。
//!
//! 一家公司三条陈述：「注册资本 2.3亿元」绑到单位万元的 number 属性，「成立 2008年11月」
//! 绑到 date 属性，「注册资本 5000万美元」货币对不上。前两条算出 23000 与 2008-11；第三条
//! 不写——陈述还在开放图谱里，原文的字没丢。从前三条都照抄原文的字落进类型化图谱。
//!
//! 没有 `UTOPIA_DATABASE_URL` 时跳过而不是失败。自建自拆，绝不碰已有的库。

use serde_json::json;
use sqlx::MySqlPool;
use utopia_store::materialize::materialize;
use uuid::Uuid;

#[tokio::test]
async fn an_attribute_value_is_read_in_its_unit() -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = utopia_store::test_db::pool(&url).await?;
    let (org, ws, kb) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
    sqlx::query("INSERT INTO organizations (id, name) VALUES (?, 'attribute-unit-test')")
        .bind(org)
        .execute(&pool)
        .await?;
    sqlx::query("INSERT INTO workspaces (id, org_id, name) VALUES (?, ?, 'attribute-unit-test')")
        .bind(ws)
        .bind(org)
        .execute(&pool)
        .await?;
    sqlx::query(
        "INSERT INTO knowledge_bases (id, workspace_id, name) VALUES (?, ?, 'attribute-unit-test')",
    )
    .bind(kb)
    .bind(ws)
    .execute(&pool)
    .await?;

    let run = async {
        let id = Uuid::now_v7;
        let (company, capital, founded, lanshan) = (id(), id(), id(), id());
        let (in_yuan, in_dollars, month) = (id(), id(), id());
        // 插进去的只有本地生成的 UUID 和写死的字
        sqlx::raw_sql(&format!(
            r#"
            INSERT INTO entity_types (id, kb_id, `key`, label, color, shape) VALUES
                (UUID_TO_BIN('{company}'),UUID_TO_BIN('{kb}'),'company','公司','#7fd0ff','circle');
            INSERT INTO relation_types (id, kb_id, `key`, label, temporal, kind, datatype, unit) VALUES
                (UUID_TO_BIN('{capital}'),UUID_TO_BIN('{kb}'),'registered_capital','注册资本','eternal','attribute','number','万元'),
                (UUID_TO_BIN('{founded}'),UUID_TO_BIN('{kb}'),'founded_on','成立日期','eternal','attribute','date',NULL);
            INSERT INTO entities (id, kb_id, type_id, canonical_name, attrs) VALUES
                (UUID_TO_BIN('{lanshan}'),UUID_TO_BIN('{kb}'),UUID_TO_BIN('{company}'),'蓝山生物', CAST('{{}}' AS JSON));
            INSERT INTO facts (id, kb_id, subject_id, object_value, layer, phrase, confidence) VALUES
                (UUID_TO_BIN('{in_yuan}'),UUID_TO_BIN('{kb}'),UUID_TO_BIN('{lanshan}'),'{{"value": "2.3亿元"}}','open','注册资本',0.9),
                (UUID_TO_BIN('{in_dollars}'),UUID_TO_BIN('{kb}'),UUID_TO_BIN('{lanshan}'),'{{"value": "5000万美元"}}','open','注册资本',0.9),
                (UUID_TO_BIN('{month}'),UUID_TO_BIN('{kb}'),UUID_TO_BIN('{lanshan}'),'{{"value": "2008年11月"}}','open','成立',0.9);
            INSERT INTO phrase_bindings (id, kb_id, phrase, subject_type_id, object_type_id,
                                         object_is_value, relation_type_id, direction, status, examples) VALUES
                (UUID_TO_BIN('{b1}'),UUID_TO_BIN('{kb}'),'注册资本',UUID_TO_BIN('{company}'),NULL,true,UUID_TO_BIN('{capital}'),'forward','bound', CAST('[]' AS JSON)),
                (UUID_TO_BIN('{b2}'),UUID_TO_BIN('{kb}'),'成立',UUID_TO_BIN('{company}'),NULL,true,UUID_TO_BIN('{founded}'),'forward','bound', CAST('[]' AS JSON));
            "#,
            b1 = id(),
            b2 = id(),
        ))
        .execute(&pool)
        .await?;

        materialize(&pool, kb).await?;
        let typed: Vec<(Uuid, serde_json::Value)> = sqlx::query_as(
            "SELECT predicate_id, object_value FROM facts
              WHERE kb_id = ? AND layer = 'typed' AND invalidated_at IS NULL
              ORDER BY CAST(object_value AS CHAR)",
        )
        .bind(kb)
        .fetch_all(&pool)
        .await?;
        assert_eq!(
            typed,
            vec![
                (founded, json!({"value": "2008-11"})),
                (capital, json!({"value": 23000.0})),
            ]
        );

        anyhow::Ok(())
    }
    .await;

    sqlx::query("DELETE FROM organizations WHERE id = ?")
        .bind(org)
        .execute(&pool)
        .await?;
    run
}
