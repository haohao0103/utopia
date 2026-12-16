use sqlx::{mysql::MySqlPoolOptions, MySqlPool};
use std::time::Duration;
use utopia_ingest::{ChunkPiece, Provenance};
use uuid::Uuid;

fn pieces() -> Vec<ChunkPiece> {
    vec![ChunkPiece {
        seq: 0,
        text: "Revenue was 100.".into(),
        char_start: 0,
        char_end: 16,
        heading: None,
        provenance: Provenance::stated(),
    }]
}

#[tokio::test]
async fn overlapping_reprocessing_keeps_one_live_copy_of_each_chunk() -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = utopia_store::test_db::pool(&url).await?;
    let (org, ws, kb, doc) = (
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
    );
    sqlx::query("INSERT INTO organizations (id, name) VALUES (?, 'chunk-race')")
        .bind(org)
        .execute(&pool)
        .await?;
    sqlx::query("INSERT INTO workspaces (id, org_id, name) VALUES (?, ?, 'chunk-race')")
        .bind(ws)
        .bind(org)
        .execute(&pool)
        .await?;
    sqlx::query(
        "INSERT INTO knowledge_bases (id, workspace_id, name) VALUES (?, ?, 'chunk-race')",
    )
    .bind(kb)
    .bind(ws)
    .execute(&pool)
    .await?;
    // OB 的 Uuid 绑定是 16 字节二进制，`CAST(... AS CHAR)` 会变成非法 utf8 而被
    // `sha256` 列拒掉（1265）。这里要的是每轮唯一的 sha256，直接给 32 位十六进制文本。
    sqlx::query("INSERT INTO documents (id, kb_id, filename, sha256, status) VALUES (?, ?, 'report.txt', ?, 'pending')")
        .bind(doc)
        .bind(kb)
        .bind(doc.simple().to_string())
        .execute(&pool)
        .await?;

    let result = async {
        let mut gate = pool.begin().await?;
        sqlx::query("SELECT id FROM documents WHERE id = ? FOR UPDATE")
            .bind(doc).execute(&mut *gate).await?;
        // Separate one-connection pools let us observe both writers at a real DB
        // lock, rather than assuming that a sleep has produced the interleaving.
        let mut tasks = Vec::new();
        for _ in 0..2 {
            let writer = utopia_store::test_db::options().max_connections(1).connect(&url).await?;
            tasks.push(tokio::spawn(async move {
                utopia_store::documents::replace_chunks(&writer, kb, doc, &pieces()).await
            }));
        }
        // OB 没有 pg_stat_activity，锁等待看 `oceanbase.GV$OB_LOCKS`：`BLOCK = 1` 是正在
        // 等锁的会话，`ID3` 以 `tablet_id-` 开头。会话 ID 由 OB 代理分配，与客户端
        // `CONNECTION_ID()` 对不上，所以不能按 pid 过滤；改为数 `documents` 这张表上
        // 等锁的会话数——两个写者都卡在父记录的 `FOR NO KEY UPDATE` 上。
        let waiting = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let count: i64 = sqlx::query_scalar(
                    "SELECT count(DISTINCT l.SESSION_ID) FROM oceanbase.`GV$OB_LOCKS` l
                      WHERE l.BLOCK = 1 AND EXISTS (
                          SELECT 1 FROM oceanbase.DBA_OB_TABLE_LOCATIONS t
                           WHERE t.TABLE_NAME = 'documents' AND t.DATABASE_NAME = DATABASE()
                             AND l.ID3 LIKE CONCAT(t.TABLET_ID, '-%'))",
                )
                .fetch_one(&pool)
                .await?;
                if count == 2 { break Ok::<_, sqlx::Error>(()); }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }).await;
        // Before the fix both have already read an empty chunk set and are
        // blocked by the insert's FK check. With the fix they wait before reading.
        gate.commit().await?;
        let mut returned = Vec::new();
        for task in tasks { returned.push(task.await??); }
        waiting??;
        let live: i64 = sqlx::query_scalar("SELECT count(*) FROM chunks WHERE document_id = ? AND superseded_at IS NULL")
            .bind(doc).fetch_one(&pool).await?;
        Ok::<_, anyhow::Error>((live, returned))
    }.await;
    sqlx::query("DELETE FROM organizations WHERE id = ?")
        .bind(org)
        .execute(&pool)
        .await?;
    let (live, returned) = result?;
    assert_eq!(
        live, 1,
        "overlapping processing must not duplicate the document's live text"
    );
    assert_eq!(
        returned[0], returned[1],
        "both runs must return the adopted chunk id for indexing"
    );
    Ok(())
}