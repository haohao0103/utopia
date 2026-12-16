//! An empty balance stops open extraction, fails the job once and raises the alert (#1095).
//! Skipped without `UTOPIA_DATABASE_URL`.
use super::*;
use axum::{extract::State, http::StatusCode, response::IntoResponse, routing::post, Router};
use serde_json::json;
use std::sync::{Arc, Mutex};
use uuid::Uuid;

/// `Some` is a reply, `None` is the empty-balance 429 from OpenAI.
type Script = Arc<Mutex<Vec<Option<String>>>>;

async fn reply(State(script): State<Script>) -> axum::response::Response {
    let Some(text) = script.lock().unwrap().remove(0) else {
        let body = json!({"error": {"message": "You exceeded your current quota.",
            "type": "insufficient_quota", "code": "credit_balance_exhausted"}});
        return (StatusCode::TOO_MANY_REQUESTS, axum::Json(body)).into_response();
    };
    let frame = json!({"choices":[{"delta":{"content":text},"finish_reason":"stop"}]});
    (
        [("content-type", "text/event-stream")],
        format!("data: {frame}\n\ndata: [DONE]\n\n"),
    )
        .into_response()
}

#[tokio::test]
async fn an_empty_balance_stops_the_document_and_keeps_what_was_applied() -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = utopia_store::test_db::pool(&url).await?;
    utopia_store::db::migrate_mysql(&pool).await?;
    let [org, ws, kb, doc] = [(); 4].map(|_| Uuid::now_v7());
    sqlx::raw_sql(&format!(
        "INSERT INTO organizations(id,name) VALUES (UUID_TO_BIN('{org}'),'open-out-of-credit');
         INSERT INTO workspaces(id,org_id,name) VALUES (UUID_TO_BIN('{ws}'),UUID_TO_BIN('{org}'),'open-out-of-credit');
         INSERT INTO knowledge_bases(id,workspace_id,name) VALUES (UUID_TO_BIN('{kb}'),UUID_TO_BIN('{ws}'),'open-out-of-credit');
         INSERT INTO documents(id,kb_id,filename,sha256) VALUES (UUID_TO_BIN('{doc}'),UUID_TO_BIN('{kb}'),'acme.txt','x');
         INSERT INTO chunks(id,kb_id,document_id,seq,text) VALUES
             (UUID_TO_BIN(UUID()),UUID_TO_BIN('{kb}'),UUID_TO_BIN('{doc}'),0,'Acme is based in London.'),
             (UUID_TO_BIN(UUID()),UUID_TO_BIN('{kb}'),UUID_TO_BIN('{doc}'),1,'Acme runs the harbour facility.'),
             (UUID_TO_BIN(UUID()),UUID_TO_BIN('{kb}'),UUID_TO_BIN('{doc}'),2,'Acme was founded in 1990.');"
    ))
    .execute(&pool)
    .await?;
    let first = json!({
        "e": [["Acme", "organization", 1]],
        "s": [["Acme is based in London.", "Acme", "based in", null, "London", null, null, null]],
        "n": []
    });
    let script: Script = Arc::new(Mutex::new(vec![Some(first.to_string()), None, None]));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = format!("http://{}", listener.local_addr()?);
    let router = Router::new()
        .route("/chat/completions", post(reply))
        .with_state(script.clone());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    utopia_store::settings::upsert(
        &pool,
        ws,
        Some(&endpoint),
        None,
        Some("scripted"),
        None,
        None,
        None,
        None,
    )
    .await?;
    let dir = tempfile::tempdir()?;
    let cfg = utopia_core::config::AppConfig {
        data_dir: dir.path().to_string_lossy().into_owned(),
        ..Default::default()
    };
    let search = Arc::new(utopia_search::SearchIndex::open(
        &dir.path().join("search"),
    )?);
    let state = AppState::new(pool.clone(), &cfg, search, "test-only".into());
    let alerts_before: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM alerts")
        .fetch_all(&pool)
        .await?;

    let run = async {
        let Err(err) = crate::extraction::extract_document(&state, doc, Proposer::default()).await
        else {
            anyhow::bail!("extraction succeeded with no balance");
        };
        // As `main.rs` does for a hopeless error
        anyhow::ensure!(crate::alerting::hopeless(&err), "not hopeless: {err:#}");
        let err = err.context(utopia_core::Terminal);
        let job = utopia_store::jobs::Job {
            id: 0,
            kind: "extract_document".into(),
            payload: json!({}),
            attempts: 1,
            max_attempts: 3,
            locked_at: chrono::Utc::now(),
        };
        crate::alerting::observe_job_failure(&state, &job, &err).await;
        // OB 没有 DELETE … RETURNING：先读出要删的 kind，再按同一条件删
        let alerts: Vec<String> = sqlx::query_scalar(
            "SELECT kind FROM alerts
              WHERE id NOT IN (SELECT UUID_TO_BIN(_j.v) FROM JSON_TABLE(CAST(? AS JSON), '$[*]'
                      COLUMNS (v VARCHAR(36) PATH '$')) _j)
                AND (CAST(JSON_UNQUOTE(JSON_EXTRACT(detail, '$.job')) AS CHAR) COLLATE utf8mb4_0900_as_cs) = 'extract_document'
              ORDER BY id",
        )
        .bind(utopia_store::json_array(&alerts_before))
        .fetch_all(&pool)
        .await?;
        sqlx::query(
            "DELETE FROM alerts
              WHERE id NOT IN (SELECT UUID_TO_BIN(_j.v) FROM JSON_TABLE(CAST(? AS JSON), '$[*]'
                      COLUMNS (v VARCHAR(36) PATH '$')) _j)
                AND (CAST(JSON_UNQUOTE(JSON_EXTRACT(detail, '$.job')) AS CHAR) COLLATE utf8mb4_0900_as_cs) = 'extract_document'",
        )
        .bind(utopia_store::json_array(&alerts_before))
        .execute(&pool)
        .await?;
        // OB 没有 bool 数组：JSON_ARRAYAGG 不保证顺序，按 seq 取回来在 Rust 侧排
        let (facts, status): (i64, String) = sqlx::query_as(
            "SELECT (SELECT count(*) FROM facts WHERE kb_id=? AND layer='open'),
                    graph_status
               FROM documents WHERE id=?",
        )
        .bind(kb)
        .bind(doc)
        .fetch_one(&pool)
        .await?;
        let extracted: Vec<bool> = sqlx::query_scalar(
            "SELECT extracted_at IS NOT NULL FROM chunks WHERE document_id=? ORDER BY seq",
        )
        .bind(doc)
        .fetch_all(&pool)
        .await?;
        Ok((alerts, facts, extracted, status))
    }
    .await;
    sqlx::query("DELETE FROM organizations WHERE id=?")
        .bind(org)
        .execute(&pool)
        .await?;
    let (alerts, facts, extracted, status) = run?;
    assert_eq!(
        script.lock().unwrap().len(),
        1,
        "the third chunk is not called"
    );
    assert_eq!(alerts, vec![utopia_store::alerts::kind::LLM_OUT_OF_CREDIT]);
    assert_eq!(facts, 1, "chunk 0 stays in the graph");
    assert_eq!(
        extracted,
        vec![true, false, false],
        "the next run resumes at chunk 1"
    );
    assert_eq!(status, "failed");
    Ok(())
}

/// #1187: one sentence of the memory log cannot be read. The attempt is still reported as
/// incomplete, but the sentence after it gets what an extracted sentence gets: its pending
/// statement and the time-resolution job. Before, the error returned ahead of both.
#[tokio::test]
async fn a_memory_that_cannot_be_extracted_does_not_hold_back_the_next() -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = utopia_store::test_db::pool(&url).await?;
    utopia_store::db::migrate_mysql(&pool).await?;
    let [org, ws, kb] = [(); 3].map(|_| Uuid::now_v7());
    sqlx::raw_sql(&format!(
        "INSERT INTO organizations(id,name) VALUES (UUID_TO_BIN('{org}'),'memory-incomplete');
         INSERT INTO workspaces(id,org_id,name) VALUES (UUID_TO_BIN('{ws}'),UUID_TO_BIN('{org}'),'memory-incomplete');
         INSERT INTO knowledge_bases(id,workspace_id,name) VALUES (UUID_TO_BIN('{kb}'),UUID_TO_BIN('{ws}'),'memory-incomplete');"
    ))
    .execute(&pool)
    .await?;
    let now = chrono::Utc::now();
    utopia_store::memory::append_episode(&pool, kb, "Something no model can read.", now).await?;
    let (doc, second) =
        utopia_store::memory::append_episode(&pool, kb, "Acme is based in London.", now).await?;
    let good = json!({
        "e": [["Acme", "organization", 1]],
        "s": [["Acme is based in London.", "Acme", "based in", null, "London", null, null, null]],
        "n": []
    });
    let script: Script = Arc::new(Mutex::new(vec![
        Some("I cannot help with that.".to_string()),
        Some(good.to_string()),
    ]));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = format!("http://{}", listener.local_addr()?);
    let router = Router::new()
        .route("/chat/completions", post(reply))
        .with_state(script.clone());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    utopia_store::settings::upsert(
        &pool,
        ws,
        Some(&endpoint),
        None,
        Some("scripted"),
        None,
        None,
        None,
        None,
    )
    .await?;
    let dir = tempfile::tempdir()?;
    let cfg = utopia_core::config::AppConfig {
        data_dir: dir.path().to_string_lossy().into_owned(),
        ..Default::default()
    };
    let search = Arc::new(utopia_search::SearchIndex::open(
        &dir.path().join("search"),
    )?);
    let state = AppState::new(pool.clone(), &cfg, search, "test-only".into());

    let run = async {
        let Err(err) = crate::extraction::extract_document(&state, doc, Proposer::default()).await
        else {
            anyhow::bail!("an attempt that left a sentence unread was reported as complete");
        };
        let (pending, resolving): (i64, i64) = sqlx::query_as(
            "SELECT (SELECT count(*) FROM pending_facts WHERE chunk_id=?),
                    (SELECT count(*) FROM jobs WHERE kind='resolve_time'
                        AND (CAST(JSON_UNQUOTE(JSON_EXTRACT(payload, '$.document_id')) AS CHAR) COLLATE utf8mb4_0900_as_cs)=?)",
        )
        .bind(second)
        .bind(doc.to_string())
        .fetch_one(&pool)
        .await?;
        Ok((format!("{err:#}"), pending, resolving))
    }
    .await;
    sqlx::query("DELETE FROM jobs WHERE (CAST(JSON_UNQUOTE(JSON_EXTRACT(payload, '$.document_id')) AS CHAR) COLLATE utf8mb4_0900_as_cs)=? OR (CAST(JSON_UNQUOTE(JSON_EXTRACT(payload, '$.kb_id')) AS CHAR) COLLATE utf8mb4_0900_as_cs)=?")
        .bind(doc.to_string())
        .bind(kb.to_string())
        .execute(&pool)
        .await?;
    sqlx::query("DELETE FROM organizations WHERE id=?")
        .bind(org)
        .execute(&pool)
        .await?;
    let (err, pending, resolving) = run?;
    assert!(err.contains("1 of 2 chunks"), "{err}");
    assert_eq!(pending, 1, "the second sentence awaits a nod");
    assert_eq!(resolving, 1, "and its time words are queued for reading");
    Ok(())
}