//! 一次上传没有日期（0045 决定 3，#714）。
//!
//! 上传、同步的时刻是记录时间，不是文档的日期：没读出日期的文档 `doc_time` 为空、
//! 来源 'none'，`dated_at` 是 None——每一个写入者都这样。正文里读出的日期落成
//! 'content'，来源系统给的落成 'source'，只有这两种算文档的日期；老值
//! 'upload_time' / 'file_mtime' 读作没有日期。时间语境原样进出。
//!
//! 没有 `UTOPIA_DATABASE_URL` 时跳过而不是失败。自建自拆，绝不碰已有的库。

use chrono::{TimeZone, Utc};
use sqlx::MySqlPool;
use utopia_store::documents;
use uuid::Uuid;

const ORG: &str = "upload-has-no-date-test";

#[tokio::test]
async fn version_repair_records_only_unversioned_retained_originals() -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = utopia_store::test_db::pool(&url).await?;
    utopia_store::db::migrate_mysql(&pool).await?;
    let mut tx = pool.begin().await?;
    // Temp copies retain the real migrated column types and checks. The repair
    // deliberately scans all documents; it must not touch concurrent fixtures.
    // OB 没有 `LIKE … INCLUDING ALL`，也没有 `ON COMMIT DROP`：临时表按会话存在，
    // 用完自己丢掉，否则连接回池后它会一直遮住真表。
    // 副本不能跟真表同名：`CREATE TEMPORARY TABLE documents LIKE documents` 在 OB 上
    // 直接报 1066 Not unique table/alias（同名的两张表它分不开），所以换个名字建，
    // 迁移文本里的表名跟着换——修复语句本身一个字不动
    const DOCS: &str = "tmp_documents";
    const VERSIONS: &str = "tmp_document_versions";
    for (table, like) in [(DOCS, "documents"), (VERSIONS, "document_versions")] {
        sqlx::query(&format!("DROP TEMPORARY TABLE IF EXISTS {table}"))
            .execute(&mut *tx)
            .await?;
        sqlx::query(&format!("CREATE TEMPORARY TABLE {table} LIKE {like}"))
            .execute(&mut *tx)
            .await?;
    }
    let (current, recorded, purged, kb, version_id) = (
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
    );
    let written = Utc.with_ymd_and_hms(2024, 2, 29, 0, 0, 0).unwrap();
    sqlx::query(&format!(
        "INSERT INTO {DOCS}(id,kb_id,filename,sha256,size_bytes,doc_time,doc_time_source,purged_at)
         VALUES (?,?,'current.txt','current',7,?,'content',NULL),
                (?,?,'recorded.txt','current-2',9,NULL,'none',NULL),
                (?,?,'purged.txt','purged',6,NULL,'none',now(6))",
    ))
    .bind(current).bind((kb).clone()).bind(written).bind(recorded).bind((kb).clone()).bind(purged).bind((kb).clone())
    .execute(&mut *tx).await?;
    sqlx::query(&format!(
        "INSERT INTO {VERSIONS}(id,document_id,version,sha256,size_bytes,ingested_at)
         VALUES (?,?,3,'historical',4,'2020-01-01T00:00:00Z')",
    ))
    .bind(version_id)
    .bind(recorded)
    .execute(&mut *tx)
    .await?;
    let migration = include_str!("../../../../migrations/0111_an_uploaded_original_has_a_version.sql")
        .replace("documents", DOCS)
        .replace("document_versions", VERSIONS);
    // OB 没有 transaction_timestamp()：先取这一刻，补出来的版本记的是它之后
    let started: chrono::DateTime<Utc> = sqlx::query_scalar("SELECT now(6)")
        .fetch_one(&mut *tx)
        .await?;
    for _ in 0..2 {
        sqlx::raw_sql(&migration).execute(&mut *tx).await?;
    }
    let (version, sha256, size_bytes, doc_time, ingested_at): (
        i32,
        String,
        i64,
        Option<chrono::DateTime<Utc>>,
        chrono::DateTime<Utc>,
    ) = sqlx::query_as(&format!(
        "SELECT version,sha256,size_bytes,doc_time,ingested_at
         FROM {VERSIONS} WHERE document_id=?",
    ))
    .bind(current)
    .fetch_one(&mut *tx)
    .await?;
    assert_eq!(
        (version, sha256.as_str(), size_bytes, doc_time),
        (1, "current", 7, Some(written))
    );
    assert!(ingested_at >= started, "补出来的版本记的是此刻");
    let versions: Vec<(Uuid, Uuid, i32, String)> = sqlx::query_as(&format!(
        "SELECT id,document_id,version,sha256 FROM {VERSIONS} WHERE document_id<>?",
    ))
    .bind(current)
    .fetch_all(&mut *tx)
    .await?;
    assert_eq!(
        versions,
        vec![(version_id, recorded, 3, "historical".into())]
    );
    for table in [DOCS, VERSIONS] {
        sqlx::query(&format!("DROP TEMPORARY TABLE IF EXISTS {table}"))
            .execute(&mut *tx)
            .await?;
    }
    tx.rollback().await?;
    Ok(())
}

async fn seed(pool: &MySqlPool) -> anyhow::Result<(Uuid, Uuid)> {
    let (org, ws, kb, src) = (
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
    );
    sqlx::query("INSERT INTO organizations (id, name) VALUES (?, ?)")
        .bind(org)
        .bind(ORG)
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO workspaces (id, org_id, name) VALUES (?, ?, ?)")
        .bind(ws)
        .bind(org)
        .bind(ORG)
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO knowledge_bases (id, workspace_id, name) VALUES (?, ?, ?)")
        .bind(kb)
        .bind(ws)
        .bind(ORG)
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO sources (id, kb_id, name, config) VALUES (?, ?, '临时来源', CAST('{}' AS JSON))")
        .bind(src)
        .bind(kb)
        .execute(pool)
        .await?;
    Ok((kb, src))
}

#[tokio::test]
async fn an_undated_document_has_no_date_from_any_writer() -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = utopia_store::test_db::pool(&url).await?;
    sqlx::query("DELETE FROM organizations WHERE name = ?")
        .bind(ORG)
        .execute(&pool)
        .await?;
    let (kb, src) = seed(&pool).await?;

    let run = async {
        // 上传，正文里没读出日期
        let doc =
            documents::create_from_upload(&pool, kb, "a.txt", "text/plain", 1, "sha-a", None, None)
                .await?;
        assert_eq!((doc.doc_time, doc.doc_time_source.as_str()), (None, "none"));
        assert!(doc.dated_at().is_none());
        assert!(doc.time_context.is_none() && doc.time_context_at.is_none());

        // 同步来的没给日期
        let synced = documents::create(
            &pool,
            kb,
            "b.txt",
            "text/plain",
            1,
            "sha-b",
            Some(src),
            None,
            Some("key-b"),
        )
        .await?;
        assert_eq!(
            (synced.doc_time, synced.doc_time_source.as_str()),
            (None, "none")
        );
        let queued = documents::create_with_version_and_processing(
            &pool,
            kb,
            "c.txt",
            "text/plain",
            1,
            "sha-c",
            Some(src),
            None,
            Some("key-c"),
        )
        .await?;
        assert_eq!(
            (queued.doc_time, queued.doc_time_source.as_str()),
            (None, "none")
        );
        let mut tx = pool.begin().await?;
        let upserted = documents::upsert_source_document_tx(
            &mut tx,
            kb,
            src,
            "key-d",
            "d.txt",
            "text/plain",
            1,
            "sha-d",
            None,
        )
        .await?;
        tx.commit().await?;
        assert_eq!(
            (upserted.doc_time, upserted.doc_time_source.as_str()),
            (None, "none")
        );

        // 来源系统给的日期留着它的来源
        let published = Utc.with_ymd_and_hms(2011, 3, 4, 8, 0, 0).unwrap();
        let dated = documents::create(
            &pool,
            kb,
            "e.txt",
            "text/plain",
            1,
            "sha-e",
            Some(src),
            Some(published),
            Some("key-e"),
        )
        .await?;
        assert_eq!(
            (dated.doc_time, dated.doc_time_source.as_str()),
            (Some(published), "source")
        );
        assert_eq!(dated.dated_at(), Some(published));

        // 正文里读出的日期
        let written = Utc.with_ymd_and_hms(2024, 2, 29, 0, 0, 0).unwrap();
        documents::set_content_date(&pool, doc.id, written).await?;
        let doc = documents::get(&pool, doc.id).await?;
        assert_eq!(
            (doc.dated_at(), doc.doc_time_source.as_str()),
            (Some(written), "content")
        );

        // 时间语境原样进出
        let context = serde_json::json!({
            "date": "2024-02-29",
            "periods": [{ "name": "fiscal 2024", "from": "2023-01-29", "to": "2024-01-28" }],
            "anchors": [{ "mention": "the acquisition", "date": "2011-03-04" }]
        });
        documents::set_time_context(&pool, doc.id, &context).await?;
        let doc = documents::get(&pool, doc.id).await?;
        assert_eq!(doc.time_context, Some(context));
        assert!(doc.time_context_at.is_some());

        // 老值读作没有日期
        for old in ["upload_time", "file_mtime"] {
            let mut d = doc.clone();
            d.doc_time = Some(Utc::now());
            d.doc_time_source = old.into();
            assert!(
                d.dated_at().is_none(),
                "{old} is recorded time, not a document date"
            );
        }
        Ok::<(), anyhow::Error>(())
    }
    .await;

    sqlx::query("DELETE FROM organizations WHERE name = ?")
        .bind(ORG)
        .execute(&pool)
        .await?;
    run
}