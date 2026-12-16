//! 证据只在事实自己的库里读：别库事实的 id 拿到本库路径下问，答 NotFound，
//! 不吐出别库的原句。

use sqlx::MySqlPool;
use uuid::Uuid;

#[tokio::test]
async fn another_bases_fact_is_not_found() -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = utopia_store::test_db::pool(&url).await?;
    utopia_store::db::migrate_mysql(&pool).await?;
    let (org, ws, a, b) = (
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
    );
    let (doc, chunk, ent, fact) = (
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
    );
    sqlx::raw_sql(&format!(
        "INSERT INTO organizations (id, name) VALUES (UUID_TO_BIN('{org}'), 'evidence-test');
         INSERT INTO workspaces (id, org_id, name) VALUES (UUID_TO_BIN('{ws}'),UUID_TO_BIN('{org}'), 'evidence-test');
         INSERT INTO knowledge_bases (id, workspace_id, name) VALUES (UUID_TO_BIN('{a}'),UUID_TO_BIN('{ws}'), 'a'), (UUID_TO_BIN('{b}'),UUID_TO_BIN('{ws}'), 'b');
         INSERT INTO documents (id, kb_id, filename, sha256, status, external_key)
           VALUES (UUID_TO_BIN('{doc}'),UUID_TO_BIN('{b}'), 'b.md', '{doc}', 'ready', 'file:///b.md');
         INSERT INTO chunks (id, kb_id, document_id, seq, text) VALUES (UUID_TO_BIN('{chunk}'),UUID_TO_BIN('{b}'),UUID_TO_BIN('{doc}'), 0, 'x');
         INSERT INTO entities (id, kb_id, canonical_name) VALUES (UUID_TO_BIN('{ent}'),UUID_TO_BIN('{b}'), 'e');
         INSERT INTO facts (id, kb_id, subject_id, object_id, confidence)
           VALUES (UUID_TO_BIN('{fact}'),UUID_TO_BIN('{b}'),UUID_TO_BIN('{ent}'),UUID_TO_BIN('{ent}'), 0.9);
         INSERT INTO fact_evidence (fact_id, chunk_id, quote, document_id, doc_version)
           VALUES (UUID_TO_BIN('{fact}'),UUID_TO_BIN('{chunk}'), 'b only',UUID_TO_BIN('{doc}'), 1);"
    ))
    .execute(&pool)
    .await?;

    let from_a = utopia_store::graph::fact_evidence(&pool, a, fact).await;
    let from_b = utopia_store::graph::fact_evidence(&pool, b, fact).await?;

    sqlx::query("DELETE FROM knowledge_bases WHERE id IN (SELECT UUID_TO_BIN(_j.v) FROM JSON_TABLE(CAST(? AS JSON), '$[*]' COLUMNS (v VARCHAR(36) PATH '$')) _j)")
        .bind(utopia_store::json_array(&[a, b]))
        .execute(&pool)
        .await?;
    sqlx::query("DELETE FROM organizations WHERE id = ?")
        .bind(org)
        .execute(&pool)
        .await?;
    assert!(matches!(from_a, Err(utopia_core::AppError::NotFound)));
    assert_eq!(from_b.len(), 1);
    Ok(())
}
