//! 同名候选只有一个时没有可比的，不必数它的事实（#1296）。
//!
//! PG 上这条测试还顺手查过 `pg_prepared_statements`，断言「数事实」那条语句没被这个
//! 会话跑过。OB 上查不了：没有 `pg_prepared_statements`，`GV$OB_SQL_AUDIT.QUERY_SQL`
//! 在这个租户上被抹空（长度 0），会话级状态变量也只剩 `Threads_connected` / `Uptime`。
//! 所以这里只留行为断言——唯一的同名候选就是它，不新建实体。

use sqlx::mysql::MySqlPoolOptions;
use utopia_store::names;
use uuid::Uuid;

#[tokio::test]
async fn a_single_name_candidate_is_attached_without_counting_its_facts() -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = utopia_store::test_db::options()
        .max_connections(1)
        .connect(&url)
        .await?;
    let (org, ws, kb) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
    let (person, entity) = (Uuid::now_v7(), Uuid::now_v7());
    let tag = "single-name-candidate";
    sqlx::query("INSERT INTO organizations (id, name) VALUES (?, ?)")
        .bind(org)
        .bind(tag)
        .execute(&pool)
        .await?;
    sqlx::query("INSERT INTO workspaces (id, org_id, name) VALUES (?, ?, ?)")
        .bind(ws)
        .bind(org)
        .bind(tag)
        .execute(&pool)
        .await?;
    sqlx::query("INSERT INTO knowledge_bases (id, workspace_id, name) VALUES (?, ?, ?)")
        .bind(kb)
        .bind(ws)
        .bind(tag)
        .execute(&pool)
        .await?;
    sqlx::query("INSERT INTO entity_types (id, kb_id, `key`, label) VALUES (?, ?, ?, ?)")
        .bind(person)
        .bind(kb)
        .bind("person")
        .bind("Person")
        .execute(&pool)
        .await?;
    sqlx::query(
        "INSERT INTO entities (id, kb_id, type_id, canonical_name) VALUES (?, ?, ?, ?)",
    )
    .bind(entity)
    .bind(kb)
    .bind(person)
    .bind("林小满")
    .execute(&pool)
    .await?;
    names::record(&pool, kb, entity, "林小满", None, None).await?;

    let run = async {
        let r = utopia_store::resolution::resolve_mention(
            &pool,
            kb,
            Some(person),
            "林小满",
            None,
            None,
            None,
            &[],
        )
        .await?;
        assert!(!r.created && r.entity_id == entity, "唯一的同名候选就是它");
        anyhow::Ok(())
    }
    .await;

    sqlx::query("DELETE FROM organizations WHERE id = ?")
        .bind(org)
        .execute(&pool)
        .await?;
    run
}