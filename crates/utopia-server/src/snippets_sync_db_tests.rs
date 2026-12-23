//! Snippets 同步全链路连库验收（0077 Cut 1.1）。
//!
//! 三类输入（CSV / JSON / Markdown 术语表）落地为可检索文档；全集对账在
//! 大面积缺席时默认拒绝、显式确认后才打墓碑，恢复条目自动清除 missing_since。

use super::preview;
use crate::ingest_sources::SyncStats;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use utopia_core::config::AppConfig;
use uuid::Uuid;
use wiremock::{matchers::method, Mock, MockServer, Request, ResponseTemplate};

struct Fixture {
    state: crate::state::AppState,
    pool: sqlx::MySqlPool,
    kb: Uuid,
    workspace: Uuid,
    source: Uuid,
    _server: MockServer,
    feed: Arc<Mutex<String>>,
    dir: PathBuf,
}

impl Fixture {
    async fn new(format: &str) -> anyhow::Result<Option<Self>> {
        let Some(url) = utopia_store::test_db::url() else {
            return Ok(None);
        };
        let pool = utopia_store::test_db::pool(&url).await?;
        let (org, workspace, kb, source) = (
            Uuid::now_v7(),
            Uuid::now_v7(),
            Uuid::now_v7(),
            Uuid::now_v7(),
        );
        sqlx::query("INSERT INTO organizations(id,name) VALUES(?,'snippets-test')")
            .bind(org)
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO workspaces(id,org_id,name) VALUES(?,?,'snippets-test')")
            .bind(workspace)
            .bind(org)
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO knowledge_bases(id,workspace_id,name) VALUES(?,?,'snippets-test')")
            .bind(kb)
            .bind(workspace)
            .execute(&pool)
            .await?;

        let server = MockServer::start().await;
        let feed = Arc::new(Mutex::new(String::new()));
        let current = Arc::clone(&feed);
        Mock::given(method("GET"))
            .respond_with(move |_: &Request| {
                ResponseTemplate::new(200).set_body_string(current.lock().unwrap().clone())
            })
            .mount(&server)
            .await;
        sqlx::query(
            "INSERT INTO sources(id,kb_id,kind,name,config) VALUES(?,?,'snippets','fixture',?)",
        )
        .bind(source)
        .bind(kb)
        .bind(serde_json::json!({
            "url": format!("{}/feed", server.uri()),
            "format": format,
        }))
        .execute(&pool)
        .await?;

        let dir = std::env::temp_dir().join(format!("utopia-snippets-{source}"));
        let cfg = AppConfig {
            data_dir: dir.to_string_lossy().into_owned(),
            ..Default::default()
        };
        let search = Arc::new(utopia_search::SearchIndex::open(&dir.join("search"))?);
        let state = crate::state::AppState::new(pool.clone(), &cfg, search, "test-only".into());
        Ok(Some(Self {
            state,
            pool,
            kb,
            workspace,
            source,
            _server: server,
            feed,
            dir,
        }))
    }

    fn set_feed(&self, body: &str) {
        *self.feed.lock().unwrap() = body.to_string();
    }

    async fn sync(&self, ack: bool) -> anyhow::Result<SyncStats> {
        crate::ingest_sources::sync_source_with_ack(&self.state, self.source, ack).await
    }

    async fn counts(&self) -> anyhow::Result<(i64, i64)> {
        let docs: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM documents WHERE source_id = ?")
            .bind(self.source)
            .fetch_one(&self.pool)
            .await?;
        let snippets: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM snippets WHERE source_id = ?")
                .bind(self.source)
                .fetch_one(&self.pool)
                .await?;
        Ok((docs, snippets))
    }

    async fn live_and_tombstoned(&self) -> anyhow::Result<(i64, i64)> {
        let live: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM documents
              WHERE source_id = ? AND deleted_at IS NULL AND missing_since IS NULL",
        )
        .bind(self.source)
        .fetch_one(&self.pool)
        .await?;
        let tombstoned: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM documents
              WHERE source_id = ? AND deleted_at IS NULL AND missing_since IS NOT NULL",
        )
        .bind(self.source)
        .fetch_one(&self.pool)
        .await?;
        Ok((live, tombstoned))
    }

    async fn snippet_domain(&self, external_key: &str) -> anyhow::Result<Option<Uuid>> {
        Ok(sqlx::query_scalar(
            "SELECT domain_id FROM snippets WHERE source_id = ? AND external_key = ?",
        )
        .bind(self.source)
        .bind(external_key)
        .fetch_one(&self.pool)
        .await?)
    }

    async fn latest_run(&self) -> anyhow::Result<utopia_core::models::SyncRun> {
        utopia_store::sources::list_runs(&self.pool, self.source, 1)
            .await?
            .into_iter()
            .next()
            .ok_or_else(|| anyhow::anyhow!("sync produced no run row"))
    }

    async fn audit_count(&self, action: &str) -> anyhow::Result<i64> {
        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM audit_events WHERE action = ? AND target_id = ?",
        )
        .bind(action)
        .bind(self.source)
        .fetch_one(&self.pool)
        .await?;
        Ok(count)
    }

    async fn cleanup(self) -> anyhow::Result<()> {
        sqlx::query("DELETE FROM knowledge_bases WHERE id = ?")
            .bind(self.kb)
            .execute(&self.pool)
            .await?;
        let _ = std::fs::remove_dir_all(&self.dir);
        Ok(())
    }
}

#[tokio::test]
async fn three_feed_formats_are_searchable_and_rerun_is_idempotent() -> anyhow::Result<()> {
    let cases = [
        (
            "csv",
            "term,definition,aliases,tags\nOrchard Retention,Orchard retention measures repeat visits,留存率,增长\n",
            "Orchard Retention",
            "csv_row",
            "Orchard",
            "Orchard retention",
        ),
        (
            "json",
            r#"[{"key":"ledger.close","term":"Ledger Closure","kind":"metric","definition":"Ledger closure marks month-end accounting","aliases":["关账"]}]"#,
            "ledger.close",
            "metric",
            "Ledger",
            "Ledger closure",
        ),
        (
            "glossary_md",
            "# Glossary\n\n## Bluebird Metric\n\nBluebird metric counts bluebird sightings in spring.\n",
            "Bluebird Metric",
            "term",
            "Bluebird",
            "Bluebird metric",
        ),
    ];
    for (format, body, key, kind, query, expected_text) in cases {
        let Some(fx) = Fixture::new(format).await? else {
            return Ok(());
        };
        fx.set_feed(body);

        let first = fx.sync(false).await?;
        assert_eq!(first.created, 1, "{format}: first sync should add one document");
        assert!(!first.refused);

        let stored = utopia_store::snippets::list_for_source(&fx.pool, fx.source).await?;
        assert_eq!(stored.len(), 1, "{format}: expected one snippet metadata row");
        assert_eq!(stored[0].external_key, key);
        assert_eq!(stored[0].kind, kind);

        let run = fx.latest_run().await?;
        assert_eq!(run.status, "ok", "{format}");
        assert_eq!(run.created_docs, 1, "{format}");
        let summary = run.summary.expect("run summary");
        assert_eq!(summary["added"], 1, "{format}");
        assert_eq!(summary["unchanged"], 0, "{format}");
        assert_eq!(summary["tombstoned"], 0, "{format}");
        assert_eq!(fx.audit_count("source.snippets_synced").await?, 1, "{format}");

        let doc = utopia_store::documents::find_by_external_key(&fx.pool, fx.source, key)
            .await?
            .expect("materialized document");
        crate::pipeline::process_document(&fx.state, doc.id).await?;
        let hits = crate::retrieval::hybrid(
            &fx.state,
            fx.kb,
            fx.workspace,
            query,
            6,
            None,
            None,
        )
        .await?;
        assert!(
            hits.iter()
                .any(|c| c.document_id == doc.id && c.text.contains(expected_text)),
            "{format}: synced document should be retrievable with its text"
        );

        let again = fx.sync(false).await?;
        assert_eq!(again.created, 0, "{format}: rerun must not create duplicates");
        assert_eq!(again.updated, 0, "{format}");
        assert_eq!(again.unchanged, 1, "{format}");
        assert_eq!(fx.counts().await?, (1, 1), "{format}: rerun must stay at one doc");
        let run = fx.latest_run().await?;
        assert_eq!(run.status, "ok", "{format}");
        assert_eq!(run.summary.unwrap()["unchanged"], 1, "{format}");
        assert_eq!(fx.audit_count("source.snippets_synced").await?, 2, "{format}");

        fx.cleanup().await?;
    }
    Ok(())
}

#[tokio::test]
async fn bulk_delete_is_refused_then_acknowledged_then_restored() -> anyhow::Result<()> {
    let Some(fx) = Fixture::new("csv").await? else {
        return Ok(());
    };
    let five = "term,definition\nTerm A,Definition alpha\nTerm B,Definition beta\nTerm C,Definition gamma\nTerm D,Definition delta\nTerm E,Definition epsilon\n";
    fx.set_feed(five);
    let first = fx.sync(false).await?;
    assert_eq!(first.created, 5);
    assert_eq!(fx.live_and_tombstoned().await?, (5, 0));

    // 会话收缩到 1/5：预览与同步共用判定，默认拒绝且零文档变更
    let one = "term,definition\nTerm A,Definition alpha\n";
    fx.set_feed(one);
    let source = utopia_store::sources::get(&fx.pool, fx.source).await?;
    let preview = preview(&fx.state, &source).await?;
    assert_eq!(preview.discovered, 1);
    assert_eq!(preview.unchanged, 1);
    assert_eq!(preview.tombstoned, 4);
    assert_eq!(preview.live, 5);
    assert!((preview.delete_ratio - 0.8).abs() < f64::EPSILON);
    assert_eq!(preview.threshold, 0.75);
    assert!(preview.would_refuse);

    let refused = fx.sync(false).await?;
    assert!(refused.refused);
    assert_eq!(refused.created, 0);
    assert_eq!(refused.updated, 0);
    assert_eq!(refused.tombstoned, 4);
    assert_eq!(fx.live_and_tombstoned().await?, (5, 0), "refusal must not touch documents");
    assert_eq!(fx.counts().await?, (5, 5));

    let run = fx.latest_run().await?;
    assert_eq!(run.status, "refused");
    assert_eq!(run.created_docs, 0);
    assert_eq!(run.updated_docs, 0);
    assert!(run
        .refused_reason
        .as_deref()
        .is_some_and(|r| r.contains("bulk delete refused")));
    let summary = run.summary.expect("refused summary");
    assert_eq!(summary["tombstoned"], 4);
    assert_eq!(summary["refused"], 1);
    assert_eq!(fx.audit_count("source.snippets_sync_refused").await?, 1);

    // 显式确认后放行，缺席条目打墓碑
    let acknowledged = fx.sync(true).await?;
    assert!(!acknowledged.refused);
    assert_eq!(acknowledged.tombstoned, 4);
    assert_eq!(fx.live_and_tombstoned().await?, (1, 4));
    let run = fx.latest_run().await?;
    assert_eq!(run.status, "ok");
    assert_eq!(run.summary.unwrap()["tombstoned"], 4);
    assert_eq!(fx.audit_count("source.snippets_synced").await?, 2);

    // 条目恢复：自动清除 missing_since，不新增文档
    fx.set_feed(five);
    let restored = fx.sync(false).await?;
    assert!(!restored.refused);
    assert_eq!(restored.tombstoned, 0);
    assert_eq!(restored.updated, 4);
    assert_eq!(restored.unchanged, 1);
    assert_eq!(fx.live_and_tombstoned().await?, (5, 0));
    assert_eq!(fx.counts().await?, (5, 5));

    let run = fx.latest_run().await?;
    assert_eq!(run.status, "ok");
    let summary = run.summary.unwrap();
    assert_eq!(summary["updated"], 4);
    assert_eq!(summary["unchanged"], 1);
    assert_eq!(summary["tombstoned"], 0);
    assert_eq!(fx.audit_count("source.snippets_synced").await?, 3);

    fx.cleanup().await?;
    Ok(())
}

#[tokio::test]
async fn explicit_feed_domain_key_wins_over_rules_until_the_feed_drops_it() -> anyhow::Result<()> {
    let Some(fx) = Fixture::new("csv").await? else {
        return Ok(());
    };
    let finance = Uuid::now_v7();
    let growth = Uuid::now_v7();
    for (id, name, slug) in [(finance, "Finance", "finance"), (growth, "Growth", "growth")] {
        sqlx::query("INSERT INTO ontology_domains(id, kb_id, name, slug) VALUES(?, ?, ?, ?)")
            .bind(id)
            .bind(fx.kb)
            .bind(name)
            .bind(slug)
            .execute(&fx.pool)
            .await?;
    }
    sqlx::query(
        "INSERT INTO ontology_domain_rules(id, domain_id, kb_id, match_kind, match_value, priority)
         VALUES(?, ?, ?, 'tag_value', 'orchardtag', 10)",
    )
    .bind(Uuid::now_v7())
    .bind(growth)
    .bind(fx.kb)
    .execute(&fx.pool)
    .await?;

    fx.set_feed(
        "term,definition,tags,domain_key\n\
         OrchardClose,Orchard close is month end,orchardtag,finance\n\
         RuleOnly,Rule only definition,orchardtag,\n",
    );
    fx.sync(false).await?;
    assert_eq!(
        fx.snippet_domain("OrchardClose").await?,
        Some(finance),
        "feed domain_key is an explicit assignment the tag rule must not override"
    );
    assert_eq!(
        fx.snippet_domain("RuleOnly").await?,
        Some(growth),
        "entries without domain_key still fall back to the rules"
    );

    // feed 不再给出 domain_key：显式归属清掉，条目交回规则匹配
    fx.set_feed(
        "term,definition,tags,domain_key\n\
         OrchardClose,Orchard close is month end,orchardtag,\n\
         RuleOnly,Rule only definition,orchardtag,\n",
    );
    fx.sync(false).await?;
    assert_eq!(
        fx.snippet_domain("OrchardClose").await?,
        Some(growth),
        "dropping domain_key returns the snippet to rule matching"
    );

    fx.cleanup().await?;
    Ok(())
}