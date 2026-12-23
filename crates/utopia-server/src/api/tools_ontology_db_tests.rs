//! Cut 2 本体 MCP 工具集连库验收（0077 Cut 2 / ADR 0076 §2）。
//!
//! 全部写操作经真实认证的 MCP `respond` 入口（Bearer PAT）执行，覆盖：
//! - EXPOSED / WRITABLE 白名单与 PAT scope + KB 角色双重授权；
//! - 5 个本体工具的主链路、`structuredContent` 与来源引用；
//! - 证据跨库整单拒绝零写入、缺失/提案去重、反馈进既有治理队列；
//! - Agent 只能建/改自己的 `created_via='agent'` 草稿，绝不能发布或改已发布页；
//! - Cut 1.3 两态：发布可见 → 编辑回 draft 旧发布版仍可见且不泄露未发布草稿 →
//!   下线撤回物化后不可见 → 软删彻底不可见；
//! - `audit_events` 留痕带 `token_id`。

use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::Json;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::Arc;
use utopia_core::models::User;
use utopia_store::{domains, pages};
use uuid::Uuid;

use crate::api::domains_routes;
use crate::auth::SessionOrToken;

struct Persona {
    user: User,
    kb: Uuid,
    write_token: String,
    write_token_id: Uuid,
    read_token: String,
}

impl Persona {
    fn session(&self) -> SessionOrToken {
        SessionOrToken {
            user: self.user.clone(),
            pat: None,
        }
    }
    fn pat_session(&self, scope: &str, token_id: Uuid) -> SessionOrToken {
        SessionOrToken {
            user: self.user.clone(),
            pat: Some(utopia_store::tokens::Authenticated {
                user_id: self.user.id,
                token_id,
                scope: scope.to_string(),
                kb_ids: Some(vec![self.kb]),
            }),
        }
    }
}

struct OntoFixture {
    state: crate::state::AppState,
    org: Uuid,
    kb: Uuid,
    other_kb: Uuid,
    document: Uuid,
    chunk: Uuid,
    other_doc: Uuid,
    other_chunk: Uuid,
    ty_id: Uuid,
    admin: Persona,
    editor: Persona,
    editor2: Persona,
    viewer: Persona,
    dir: PathBuf,
}

impl OntoFixture {
    async fn new(tag: &str) -> anyhow::Result<Option<Self>> {
        let Some(url) = utopia_store::test_db::url() else {
            return Ok(None);
        };
        let pool = utopia_store::test_db::pool(&url).await?;
        utopia_store::db::migrate_mysql(&pool).await?;

        let (org, ws, kb, other_kb) = (
            Uuid::now_v7(),
            Uuid::now_v7(),
            Uuid::now_v7(),
            Uuid::now_v7(),
        );
        sqlx::query("INSERT INTO organizations(id,name) VALUES(?,'onto-mcp-test')")
            .bind(org)
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO workspaces(id,org_id,name) VALUES(?,?,'onto-mcp-test')")
            .bind(ws)
            .bind(org)
            .execute(&pool)
            .await?;
        sqlx::query(
            "INSERT INTO knowledge_bases(id,workspace_id,name) VALUES(?,?,'onto-mcp'),(?,?,'onto-mcp-other')",
        )
        .bind(kb)
        .bind(ws)
        .bind(other_kb)
        .bind(ws)
        .execute(&pool)
        .await?;

        let (ty_id, rel_id, attr_id) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
        sqlx::raw_sql(&format!(
            "INSERT INTO entity_types(id,kb_id,`key`,label,description) VALUES
                (UUID_TO_BIN('{ty_id}'),UUID_TO_BIN('{kb}'),'pump','Centrifugal Pump Type','工业泵类 ontology pump seed');
             INSERT INTO relation_types(id,kb_id,`key`,label,kind,datatype) VALUES
                (UUID_TO_BIN('{rel_id}'),UUID_TO_BIN('{kb}'),'feeds_into','feeds into','relation',NULL),
                (UUID_TO_BIN('{attr_id}'),UUID_TO_BIN('{kb}'),'flow_rate','flow rate','attribute','number');"
        ))
        .execute(&pool)
        .await?;

        let (document, chunk, other_doc, other_chunk) = (
            Uuid::now_v7(),
            Uuid::now_v7(),
            Uuid::now_v7(),
            Uuid::now_v7(),
        );
        sqlx::query(
            "INSERT INTO documents(id,kb_id,filename,sha256,created_at) VALUES(?,?,?,repeat('a',64),'2026-01-01'),(?,?,?,repeat('b',64),'2026-01-01')",
        )
        .bind(document)
        .bind(kb)
        .bind("pump-manual.md")
        .bind(other_doc)
        .bind(other_kb)
        .bind("other-manual.md")
        .execute(&pool)
        .await?;
        sqlx::query(
            "INSERT INTO chunks(id,kb_id,document_id,seq,text,created_at) VALUES(?,?,?,0,'Pump maintenance manual content', '2026-01-01'),(?,?,?,0,'Other knowledge base secret chunk','2026-01-01')",
        )
        .bind(chunk)
        .bind(kb)
        .bind(document)
        .bind(other_chunk)
        .bind(other_kb)
        .bind(other_doc)
        .execute(&pool)
        .await?;

        // 本库已验收能力问题一条（accepted）
        sqlx::query(
            "INSERT INTO competency_questions(id,kb_id,question,origin,status) VALUES(?,?,'Which pump feeds the reactor?','person','accepted')",
        )
        .bind(Uuid::now_v7())
        .bind(kb)
        .execute(&pool)
        .await?;

        let dir = std::env::temp_dir().join(format!("utopia-onto-mcp-{tag}-{}", Uuid::now_v7()));
        let search = Arc::new(utopia_search::SearchIndex::open(&dir.join("search"))?);
        let cfg = utopia_core::config::AppConfig {
            data_dir: dir.to_string_lossy().into_owned(),
            ..Default::default()
        };
        let state = crate::state::AppState::new(pool.clone(), &cfg, search, "test-only".into());

        async fn mk_person(
            pool: &sqlx::MySqlPool,
            org: Uuid,
            kb: Uuid,
            role: &str,
            label: &str,
        ) -> anyhow::Result<Persona> {
            let uid = Uuid::now_v7();
            sqlx::query(
                "INSERT INTO users(id,org_id,email,display_name,password_hash,is_admin) VALUES(?,?,?,?, 'unused', 0)",
            )
            .bind(uid)
            .bind(org)
            .bind(format!("{label}-{uid}@onto.test"))
            .bind(label)
            .execute(pool)
            .await?;
            sqlx::query("INSERT INTO kb_members(kb_id,user_id,role) VALUES(?,?,?)")
                .bind(kb)
                .bind(uid)
                .bind(role)
                .execute(pool)
                .await?;
            let user = utopia_store::accounts::find_user_by_id(pool, uid)
                .await?
                .expect("user row");
            let kbs = [kb];
            let (w_info, write_token) = utopia_store::tokens::issue(
                pool,
                uid,
                &format!("{label}-w"),
                "write",
                Some(&kbs),
                None,
            )
            .await?;
            let (_, read_token) =
                utopia_store::tokens::issue(pool, uid, &format!("{label}-r"), "read", Some(&kbs), None)
                    .await?;
            Ok(Persona {
                user,
                kb,
                write_token,
                write_token_id: w_info.id,
                read_token,
            })
        }

        let admin = mk_person(&pool, org, kb, "admin", "admin").await?;
        let editor = mk_person(&pool, org, kb, "editor", "editor").await?;
        let editor2 = mk_person(&pool, org, kb, "editor", "editor2").await?;
        let viewer = mk_person(&pool, org, kb, "viewer", "viewer").await?;

        Ok(Some(Self {
            state,
            org,
            kb,
            other_kb,
            document,
            chunk,
            other_doc,
            other_chunk,
            ty_id,
            admin,
            editor,
            editor2,
            viewer,
            dir,
        }))
    }

    async fn mcp(&self, token: &str, method: &str, params: Value) -> Value {
        let mut headers = HeaderMap::new();
        headers.insert(
            "authorization",
            format!("Bearer {token}").parse().unwrap(),
        );
        super::respond(
            State(self.state.clone()),
            Path(self.kb),
            headers,
            Json(json!({"jsonrpc":"2.0","id":1,"method":method,"params":params})),
        )
        .await
        .unwrap_or_else(|_| panic!("mcp respond transport failed"))
        .0
    }

    async fn call(&self, token: &str, tool: &str, args: Value) -> Value {
        self.mcp(token, "tools/call", json!({"name": tool, "arguments": args}))
            .await
    }

    /// 调成功到达执行层的工具调用，断言 JSON-RPC 无 error 并返回 result（含 isError 判定）
    async fn call_tool_ok(&self, token: &str, tool: &str, args: Value) -> Value {
        let resp = self.call(token, tool, args).await;
        assert!(resp.get("error").is_none(), "{tool} rpc error: {resp}");
        resp["result"].clone()
    }

    async fn tool_err(&self, token: &str, tool: &str, args: Value, must_contain: &[&str]) -> Value {
        let res = self.call_tool_ok(token, tool, args).await;
        assert_eq!(res["isError"], true, "expected isError=true for {tool}: {res}");
        let text = res["content"][0]["text"].as_str().unwrap_or("");
        for needle in must_contain {
            assert!(
                text.to_lowercase().contains(&needle.to_lowercase()),
                "error text `{text}` should contain `{needle}`"
            );
        }
        res
    }

    async fn clean(self) -> anyhow::Result<()> {
        let pool = self.state.pool.clone();
        sqlx::query("DELETE FROM organizations WHERE id=?")
            .bind(self.org)
            .execute(&pool)
            .await?;
        let dir = self.dir.clone();
        drop(self);
        for attempt in 0..10 {
            match std::fs::remove_dir_all(&dir) {
                Ok(()) => break,
                Err(e) if e.kind() == std::io::ErrorKind::DirectoryNotEmpty && attempt < 9 => {
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                }
                Err(e) => return Err(e.into()),
            }
        }
        Ok(())
    }
}

async fn miss_total(pool: &sqlx::MySqlPool, kb: Uuid) -> i64 {
    sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM ontology_misses WHERE kb_id = ?")
        .bind(kb)
        .fetch_one(pool)
        .await
        .unwrap()
}

async fn n_rows(
    pool: &sqlx::MySqlPool,
    table: &str,
    key_col: &str,
    key: &str,
    kb: Uuid,
) -> i64 {
    let sql = format!("SELECT COUNT(*) FROM `{table}` WHERE kb_id = ? AND {key_col} = ?");
    sqlx::query_scalar::<_, i64>(&sql)
        .bind(kb)
        .bind(key)
        .fetch_one(pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn cut2_mcp_whitelist_feedback_and_cross_kb_evidence() -> anyhow::Result<()> {
    let Some(f) = OntoFixture::new("t1").await? else {
        return Ok(());
    };
    let pool = &f.state.pool;

    // ── 1. tools/list 白名单随令牌 scope + KB 角色变化 ────────────────────────
    let list_w = f.mcp(&f.editor.write_token, "tools/list", json!({})).await;
    let names_w: Vec<&str> = list_w["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    for t in [
        "search_ontology",
        "get_ontology_page",
        "list_competency_questions",
        "submit_ontology_feedback",
        "create_ontology_page_draft",
        "remember",
    ] {
        assert!(names_w.contains(&t), "write token should list {t}: {names_w:?}");
    }

    let list_r = f.mcp(&f.editor.read_token, "tools/list", json!({})).await;
    let names_r: Vec<&str> = list_r["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    for t in [
        "search_ontology",
        "get_ontology_page",
        "list_competency_questions",
    ] {
        assert!(names_r.contains(&t), "read token should list {t}");
    }
    for t in [
        "submit_ontology_feedback",
        "create_ontology_page_draft",
        "remember",
    ] {
        assert!(!names_r.contains(&t), "read token must NOT list {t}");
    }

    let list_vw = f.mcp(&f.viewer.write_token, "tools/list", json!({})).await;
    let names_vw: Vec<&str> = list_vw["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert!(!names_vw.contains(&"submit_ontology_feedback"));
    assert!(!names_vw.contains(&"create_ontology_page_draft"));

    // 白名单拒绝：read PAT 调写工具、viewer 持 write PAT 调写工具 → JSON-RPC -32601，且零写入
    let deny1 = f
        .call(
            &f.editor.read_token,
            "submit_ontology_feedback",
            json!({"kind":"proposal_entity_type","key":"blocked_by_scope","chunk_ids":[f.chunk]}),
        )
        .await;
    assert_eq!(deny1["error"]["code"], -32601, "{deny1}");
    let deny2 = f
        .call(
            &f.viewer.write_token,
            "create_ontology_page_draft",
            json!({"title":"Viewer Draft","slug":"viewer-draft"}),
        )
        .await;
    assert_eq!(deny2["error"]["code"], -32601, "{deny2}");
    let deny3 = f
        .call(
            &f.editor.write_token,
            "definitely_not_a_tool",
            json!({}),
        )
        .await;
    assert_eq!(deny3["error"]["code"], -32601, "{deny3}");

    // ── 2. 3 个只读工具经 MCP 调用 ────────────────────────────────────────────
    let s1 = f
        .call_tool_ok(
            &f.editor.read_token,
            "search_ontology",
            json!({"query":"pump","types":["entity_type"]}),
        )
        .await;
    assert_eq!(s1["isError"], false, "{s1}");
    let items = s1["structuredContent"]["items"].as_array().expect("items array");
    assert!(items.iter().any(|i| i["key"] == "pump"));
    assert!(s1["structuredContent"]["returned"].as_u64().unwrap() >= 1);

    // 非法 domain_id（不属于本库）被拒绝
    f.tool_err(
        &f.editor.read_token,
        "search_ontology",
        json!({"query":"pump","domain_id": Uuid::now_v7()}),
        &["domain_id"],
    )
    .await;

    let cq = f
        .call_tool_ok(
            &f.editor.read_token,
            "list_competency_questions",
            json!({"status":"all"}),
        )
        .await;
    assert_eq!(cq["isError"], false, "{cq}");
    assert!(cq["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("Which pump feeds the reactor?"));

    // check_call 参数守卫：空 kind 在 MCP 层直接拒（isError=true 且提示 missing kind）
    let bad_kind = f
        .call_tool_ok(
            &f.editor.write_token,
            "submit_ontology_feedback",
            json!({"kind": "   "}),
        )
        .await;
    assert_eq!(bad_kind["isError"], true, "{bad_kind}");
    assert!(bad_kind["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("kind"));

    // ── 3. 缺失反馈进 ontology_misses，重复提交不堆叠 ─────────────────────────
    let misses_0 = miss_total(pool, f.kb).await;
    let miss_args = json!({
        "kind": "missing_entity_type",
        "key": "centrifugal_pump",
        "label": "Centrifugal Pump",
        "reason": "docs mention this type but ontology lacks it",
        "chunk_ids": [f.chunk.to_string()]
    });
    let r_miss = f
        .call_tool_ok(&f.editor.write_token, "submit_ontology_feedback", miss_args.clone())
        .await;
    assert_eq!(r_miss["isError"], false, "{r_miss}");
    assert_eq!(miss_total(pool, f.kb).await, misses_0 + 1);
    let r_miss2 = f
        .call_tool_ok(&f.editor.write_token, "submit_ontology_feedback", miss_args)
        .await;
    assert_eq!(r_miss2["isError"], false, "{r_miss2}");
    assert_eq!(
        miss_total(pool, f.kb).await,
        misses_0 + 1,
        "same missing key must not duplicate rows"
    );

    // ── 4. 提案进 ontology_proposals open 队列（支持 evidence 嵌套对象），open 去重 ──
    let prop_args = json!({
        "kind": "proposal_entity_type",
        "key": "gearbox",
        "label": "Gearbox",
        "description": "A mechanical gearbox assembly",
        "serves": ["pump maintenance"],
        "evidence": { "chunk_ids": [f.chunk.to_string()], "document_ids": [f.document.to_string()] }
    });
    for _ in 0..2 {
        let rp = f
            .call_tool_ok(&f.editor.write_token, "submit_ontology_feedback", prop_args.clone())
            .await;
        assert_eq!(rp["isError"], false, "{rp}");
    }
    assert_eq!(n_rows(pool, "ontology_proposals", "`key`", "gearbox", f.kb).await, 1);
    let prop_status: String = sqlx::query_scalar(
        "SELECT status FROM ontology_proposals WHERE kb_id = ? AND `key` = 'gearbox'",
    )
    .bind(f.kb)
    .fetch_one(pool)
    .await?;
    assert_eq!(prop_status, "open");

    // ── 5. 跨库证据整单拒绝、零写入（覆盖 chunk_ids / document_ids / page_ids） ──
    let other_page = pages::create_page(
        pool,
        f.other_kb,
        None,
        "Other KB Page",
        Some("other-kb-page"),
        None,
        "other kb body",
        f.editor.user.id,
        "person",
        None,
    )
    .await?;
    let prop_before: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM ontology_proposals WHERE kb_id = ?")
            .bind(f.kb)
            .fetch_one(pool)
            .await?;
    let miss_before: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM ontology_misses WHERE kb_id = ?")
            .bind(f.kb)
            .fetch_one(pool)
            .await?;
    let page_before: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM ontology_pages WHERE kb_id = ?")
            .bind(f.kb)
            .fetch_one(pool)
            .await?;

    f.tool_err(
        &f.editor.write_token,
        "submit_ontology_feedback",
        json!({"kind":"proposal_entity_type","key":"evil_cross_chunk","chunk_ids":[f.other_chunk.to_string()]}),
        &["evidence_outside_kb"],
    )
    .await;
    f.tool_err(
        &f.editor.write_token,
        "submit_ontology_feedback",
        json!({"kind":"missing_entity_type","key":"evil_cross_doc","document_ids":[f.other_doc.to_string()]}),
        &["evidence_outside_kb"],
    )
    .await;
    f.tool_err(
        &f.editor.write_token,
        "submit_ontology_feedback",
        json!({
            "kind":"missing_page",
            "title":"Cross KB Evidence Page",
            "page_ids":[other_page.id.to_string()],
            "chunk_ids":[f.chunk.to_string()]
        }),
        &["evidence_outside_kb"],
    )
    .await;
    // 完全无证据也拒绝
    f.tool_err(
        &f.editor.write_token,
        "submit_ontology_feedback",
        json!({"kind":"missing_entity_type","key":"no_evidence_key"}),
        &["evidence"],
    )
    .await;

    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM ontology_proposals WHERE kb_id = ?")
            .bind(f.kb)
            .fetch_one(pool)
            .await?,
        prop_before,
        "cross-kb evidence must not write any proposal row"
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM ontology_misses WHERE kb_id = ?")
            .bind(f.kb)
            .fetch_one(pool)
            .await?,
        miss_before,
        "cross-kb evidence must not write any miss row"
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM ontology_pages WHERE kb_id = ?")
            .bind(f.kb)
            .fetch_one(pool)
            .await?,
        page_before,
        "cross-kb evidence must not write any page row"
    );

    // ── 6. 能力问题反馈进 competency_questions（proposed / agent）；missing_page 建草稿页 ──
    let rcq = f
        .call_tool_ok(
            &f.editor.write_token,
            "submit_ontology_feedback",
            json!({
                "kind":"missing_competency_question",
                "question":"How to calibrate centrifugal pump flow rate?",
                "expected_answer":"calibration procedure",
                "chunk_ids":[f.chunk.to_string()]
            }),
        )
        .await;
    assert_eq!(rcq["isError"], false, "{rcq}");
    let cq_status: String = sqlx::query_scalar(
        "SELECT status FROM competency_questions WHERE kb_id = ? AND question = ?",
    )
    .bind(f.kb)
    .bind("How to calibrate centrifugal pump flow rate?")
    .fetch_one(pool)
    .await?;
    assert_eq!(cq_status, "proposed");

    let rmp = f
        .call_tool_ok(
            &f.editor.write_token,
            "submit_ontology_feedback",
            json!({
                "kind":"missing_page",
                "title":"Pump Calibration Missing Topic",
                "slug":"pump-calibration-missing",
                "body":"Draft body from feedback",
                "chunk_ids":[f.chunk.to_string()]
            }),
        )
        .await;
    assert_eq!(rmp["isError"], false, "{rmp}");
    assert_eq!(rmp["structuredContent"]["status"], "draft");
    assert_eq!(
        n_rows(pool, "ontology_pages", "title", "Pump Calibration Missing Topic", f.kb).await,
        1
    );

    f.clean().await?;
    Ok(())
}

#[tokio::test]
async fn cut2_agent_draft_redlines_and_two_state_visibility() -> anyhow::Result<()> {
    let Some(f) = OntoFixture::new("t2").await? else {
        return Ok(());
    };
    let pool = &f.state.pool;

    // ── 1. ADR 0076 §2：PAT 草稿工具绝不能发布（status != draft 一律拒） ─────
    f.tool_err(
        &f.editor.write_token,
        "create_ontology_page_draft",
        json!({"title":"Force Publish","slug":"force-publish","status":"published","body":"x"}),
        &["draft"],
    )
    .await;
    assert_eq!(n_rows(pool, "ontology_pages", "slug", "force-publish", f.kb).await, 0);

    // ── 2. 创建 agent 草稿：状态 draft、created_via=agent、token_id 落库、links 落库、审计留痕 ──
    let created = f
        .call_tool_ok(
            &f.editor.write_token,
            "create_ontology_page_draft",
            json!({
                "slug":"centrifugal-pump-guide",
                "title":"Centrifugal Pump Guide",
                "summary":"Guide summary",
                "body":"Centrifugal pump installation guide for orchardquasar maintenance.",
                "status":"draft",
                "links":[{"target_kind":"entity_type","target_id": f.ty_id.to_string()}]
            }),
        )
        .await;
    assert_eq!(created["isError"], false, "{created}");
    let page_id: Uuid = created["structuredContent"]["page_id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let row = pages::get_live(pool, f.kb, page_id).await?.expect("page row");
    assert_eq!(row.status, "draft");
    assert_eq!(row.created_via, "agent");
    assert_eq!(row.created_by, Some(f.editor.user.id));
    assert_eq!(row.created_token_id, Some(f.editor.write_token_id));
    let links = pages::list_links(pool, f.kb, page_id).await?;
    assert_eq!(links.len(), 1);

    let audit_hits: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM audit_events WHERE kb_id = ? AND CAST(detail AS CHAR) LIKE ?",
    )
    .bind(f.kb)
    .bind(format!("%{}%", f.editor.write_token_id))
    .fetch_one(pool)
    .await?;
    assert!(audit_hits >= 1, "audit_events must record via_token id in detail");

    // 本人（同一 user）读自己的草稿可见；非 owner 不可见、检索不到
    let own_get = f
        .call_tool_ok(
            &f.editor.write_token,
            "get_ontology_page",
            json!({"page_id": page_id.to_string()}),
        )
        .await;
    assert_eq!(own_get["isError"], false, "{own_get}");
    assert_eq!(own_get["structuredContent"]["found"], true);

    for args in [
        json!({"page_id": page_id.to_string()}),
        json!({"slug": "centrifugal-pump-guide"}),
    ] {
        let other_get = f
            .call_tool_ok(&f.editor2.write_token, "get_ontology_page", args)
            .await;
        assert_eq!(other_get["isError"], false, "{other_get}");
        assert_eq!(other_get["structuredContent"]["found"], false, "draft must not leak: {other_get}");
    }
    let s_draft = f
        .call_tool_ok(
            &f.editor2.write_token,
            "search_ontology",
            json!({"query":"orchardquasar","types":["page"]}),
        )
        .await;
    assert_eq!(s_draft["structuredContent"]["returned"], 0, "draft must not appear in search");

    // 非 owner 不能编辑该 agent 草稿
    f.tool_err(
        &f.editor2.write_token,
        "create_ontology_page_draft",
        json!({"page_id": page_id.to_string(), "body":"hijacked"}),
        &["own"],
    )
    .await;
    assert!(pages::get_live(pool, f.kb, page_id).await?.unwrap().body.contains("orchardquasar"));

    // 人建的草稿（created_via != 'agent'）PAT 不能改
    let human_req: domains_routes::CreatePageReq = serde_json::from_value(json!({
        "title":"Human Draft Page",
        "slug":"human-draft-page",
        "body":"human draft body",
        "links":[]
    }))
    .unwrap();
    let human_created = domains_routes::create_page(
        State(f.state.clone()),
        f.admin.session(),
        Path(f.kb),
        Json(human_req),
    )
    .await
    .map_err(|_| anyhow::anyhow!("admin create_page failed"))?
    .0;
    let human_page_id: Uuid = human_created["page"]["id"].as_str().unwrap().parse().unwrap();
    f.tool_err(
        &f.editor.write_token,
        "create_ontology_page_draft",
        json!({"page_id": human_page_id.to_string(), "body":"agent overwrite attempt"}),
        &["agent"],
    )
    .await;

    // PAT 直接调网页发布接口同样 403（用 admin 的 PAT，scope=write 也拦）
    let pub_by_pat = domains_routes::publish_page(
        State(f.state.clone()),
        f.admin.pat_session("write", f.admin.write_token_id),
        Path((f.kb, page_id)),
    )
    .await;
    assert!(pub_by_pat.is_err(), "PAT must never publish via web route");

    // ── 3. 本人 agent 更新自己的草稿：created=true → false，状态仍 draft ──
    let updated = f
        .call_tool_ok(
            &f.editor.write_token,
            "create_ontology_page_draft",
            json!({"page_id": page_id.to_string(), "body":"Centrifugal pump installation guide for orchardquasar v2 maintenance."}),
        )
        .await;
    assert_eq!(updated["isError"], false, "{updated}");
    assert_eq!(updated["structuredContent"]["created"], false);
    assert_eq!(updated["structuredContent"]["status"], "draft");

    // ── 4. 人网页会话审批发布 → 所有人检索/get 可见、带 citation/sources ──────
    let published = domains_routes::publish_page(
        State(f.state.clone()),
        f.admin.session(),
        Path((f.kb, page_id)),
    )
    .await
    .map_err(|_| anyhow::anyhow!("admin publish_page failed"))?
    .0;
    assert_eq!(published["status"], "published");

    let other_get_pub = f
        .call_tool_ok(&f.editor2.write_token, "get_ontology_page", json!({"slug":"centrifugal-pump-guide"}))
        .await;
    assert_eq!(other_get_pub["isError"], false, "{other_get_pub}");
    assert_eq!(other_get_pub["structuredContent"]["found"], true);
    assert_eq!(other_get_pub["structuredContent"]["view"], "published");
    let content_text = other_get_pub["content"][0]["text"].as_str().unwrap_or("");
    assert!(content_text.contains("orchardquasar"), "{content_text}");
    assert!(other_get_pub["structuredContent"]["citation"].is_u64(), "published materialized page should carry citation");
    assert!(other_get_pub["structuredContent"]["sources"].as_array().map_or(false, |s| !s.is_empty()));

    let s_pub = f
        .call_tool_ok(
            &f.editor2.write_token,
            "search_ontology",
            json!({"query":"orchardquasar","types":["page"]}),
        )
        .await;
    assert_eq!(s_pub["structuredContent"]["returned"], 1, "{s_pub}");
    assert!(s_pub["structuredContent"]["items"][0]["citation"].is_u64());

    // PAT 尝试修改已发布页（即使它是自己创建的 agent 草稿被发布过）→ 拒绝、库内容不变
    f.tool_err(
        &f.editor.write_token,
        "create_ontology_page_draft",
        json!({"page_id": page_id.to_string(), "body":"agent tries to overwrite published"}),
        &["published", "draft"],
    )
    .await;
    assert!(pages::get_live(pool, f.kb, page_id).await?.unwrap().body.contains("orchardquasar"));

    // ── 5. 人编辑已发布页 → status 回 draft，旧发布版对所有人仍可见且不泄露新草稿 ──
    let upd_req: domains_routes::UpdatePageReq = serde_json::from_value(json!({
        "title":"Secret Draft Title XYZ",
        "body":"SECRET_UNPUBLISHED_DRAFT_XYZ body text"
    }))
    .unwrap();
    let upd_res = domains_routes::update_page(
        State(f.state.clone()),
        f.admin.session(),
        Path((f.kb, page_id)),
        Json(upd_req),
    )
    .await
    .map_err(|_| anyhow::anyhow!("admin update_page failed"))?
    .0;
    assert_eq!(upd_res["status"], "draft", "{upd_res}");

    // 非 owner get：仍读到已发布正文（view=published），不含草稿密文
    let mid_get = f
        .call_tool_ok(&f.editor2.write_token, "get_ontology_page", json!({"page_id": page_id.to_string()}))
        .await;
    assert_eq!(mid_get["structuredContent"]["found"], true, "{mid_get}");
    assert_eq!(mid_get["structuredContent"]["view"], "published");
    let mid_text = serde_json::to_string(&mid_get).unwrap();
    assert!(mid_text.contains("orchardquasar"), "old published text must survive: {mid_text}");
    assert!(!mid_text.contains("SECRET_UNPUBLISHED_DRAFT_XYZ"), "unpublished draft leaked: {mid_text}");
    assert!(!mid_text.contains("Secret Draft Title XYZ"), "unpublished draft title leaked: {mid_text}");

    // 非 owner search：搜旧发布关键词命中，搜草稿关键词/标题不命中
    let s_old = f
        .call_tool_ok(&f.editor2.write_token, "search_ontology", json!({"query":"orchardquasar","types":["page"]}))
        .await;
    assert_eq!(s_old["structuredContent"]["returned"], 1, "old published version must stay searchable");
    let s_secret = f
        .call_tool_ok(&f.editor2.write_token, "search_ontology", json!({"query":"SECRET_UNPUBLISHED_DRAFT_XYZ","types":["page"]}))
        .await;
    assert_eq!(s_secret["structuredContent"]["returned"], 0, "draft keyword must not be searchable");

    // 创建者本人 get 仍可读自己的草稿工作稿（view=draft）
    let owner_draft_get = f
        .call_tool_ok(&f.editor.write_token, "get_ontology_page", json!({"page_id": page_id.to_string()}))
        .await;
    assert_eq!(owner_draft_get["structuredContent"]["view"], "draft");

    // ── 6. 人显式下线（unpublish）→ 物化撤回 → 非 owner get 与检索都不可见 ───
    let unpub = domains_routes::unpublish_page(
        State(f.state.clone()),
        f.admin.session(),
        Path((f.kb, page_id)),
    )
    .await
    .map_err(|_| anyhow::anyhow!("admin unpublish_page failed"))?
    .0;
    assert_eq!(unpub["status"], "draft");

    let after_unpub_get = f
        .call_tool_ok(&f.editor2.write_token, "get_ontology_page", json!({"page_id": page_id.to_string()}))
        .await;
    assert_eq!(after_unpub_get["structuredContent"]["found"], false, "unpublished page must not be gettable by others: {after_unpub_get}");
    let after_unpub_s = f
        .call_tool_ok(&f.editor2.write_token, "search_ontology", json!({"query":"orchardquasar","types":["page"]}))
        .await;
    assert_eq!(after_unpub_s["structuredContent"]["returned"], 0, "unpublished page must vanish from ontology search");

    // ── 7. 重新发布后软删（delete_page）→ 所有人都彻底不可见 ─────────────────
    let _ = domains_routes::publish_page(
        State(f.state.clone()),
        f.admin.session(),
        Path((f.kb, page_id)),
    )
    .await
    .map_err(|_| anyhow::anyhow!("re-publish before soft delete failed"))?;
    let _ = domains_routes::delete_page(
        State(f.state.clone()),
        f.admin.session(),
        Path((f.kb, page_id)),
    )
    .await
    .map_err(|_| anyhow::anyhow!("admin delete_page failed"))?;
    assert!(pages::get_live(pool, f.kb, page_id).await?.is_none());

    for tok in [&f.editor.write_token, &f.editor2.write_token] {
        let g = f
            .call_tool_ok(tok, "get_ontology_page", json!({"page_id": page_id.to_string()}))
            .await;
        assert_eq!(g["structuredContent"]["found"], false, "soft-deleted page must not be found");
        let s = f
            .call_tool_ok(tok, "search_ontology", json!({"query":"orchardquasar","types":["page"]}))
            .await;
        assert_eq!(s["structuredContent"]["returned"], 0);
    }

    f.clean().await?;
    Ok(())
}

/// 0077 §5.4：`search_ontology` 元素项除定义外还要给示例、serves 问题与证据引用。
#[tokio::test]
async fn cut2_search_elements_carry_examples_serves_and_evidence() -> anyhow::Result<()> {
    let Some(f) = OntoFixture::new("t3").await? else {
        return Ok(());
    };
    let pool = &f.state.pool;

    // needs 点名 pump（类）与 flow_rate（属性）的能力问题
    let cq_id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO competency_questions(id,kb_id,question,origin,status,needs)
         VALUES(?,?,?,'person','accepted',?)",
    )
    .bind(cq_id)
    .bind(f.kb)
    .bind("Which pump feeds the reactor, and at what flow rate?")
    .bind(json!({"classes": ["pump"], "properties": ["flow_rate"]}))
    .execute(pool)
    .await?;

    // 采纳提案：pump 带例句与 serves
    sqlx::query(
        "INSERT INTO ontology_proposals(id,kb_id,section,`key`,payload,status,proposed_by,serves,signatures)
         VALUES(?,?,?,?,?,'adopted','agent',?,?)",
    )
    .bind(Uuid::now_v7())
    .bind(f.kb)
    .bind("entity_types")
    .bind("pump")
    .bind(json!({
        "label": "Centrifugal Pump Type",
        "description": "工业泵类",
        "examples": ["Pump P-101 feeds reactor R-1"]
    }))
    .bind(json!([cq_id.to_string()]))
    .bind(json!({"phrases": [], "kind_words": []}))
    .execute(pool)
    .await?;

    // 链到 pump 的已发布页面 = 元素证据引用来源
    let created = f
        .call_tool_ok(
            &f.editor.write_token,
            "create_ontology_page_draft",
            json!({
                "slug": "pump-evidence-page",
                "title": "Pump Evidence Page",
                "body": "Pump P-101 feeds reactor R-1; documented in the pump manual.",
                "links": [{"target_kind": "entity_type", "target_id": f.ty_id.to_string()}]
            }),
        )
        .await;
    assert_eq!(created["isError"], false, "{created}");
    let page_id: Uuid = created["structuredContent"]["page_id"]
        .as_str()
        .expect("page_id")
        .parse()?;
    let _ = domains_routes::publish_page(
        State(f.state.clone()),
        f.admin.session(),
        Path((f.kb, page_id)),
    )
    .await
    .map_err(|_| anyhow::anyhow!("admin publish_page failed"))?;

    let s = f
        .call_tool_ok(
            &f.editor.read_token,
            "search_ontology",
            json!({"query": "pump", "types": ["entity_type"]}),
        )
        .await;
    assert_eq!(s["isError"], false, "{s}");
    let items = s["structuredContent"]["items"].as_array().expect("items");
    let item = items
        .iter()
        .find(|i| i["key"] == "pump")
        .unwrap_or_else(|| panic!("pump element item missing: {s}"));
    assert_eq!(item["definition"], "工业泵类 ontology pump seed");
    assert_eq!(item["examples"][0], "Pump P-101 feeds reactor R-1");
    let serves = item["serves"].as_array().expect("serves array");
    assert!(
        serves.iter().any(|q| q["id"].as_str() == Some(cq_id.to_string().as_str())
            && q["question"]
                .as_str()
                .is_some_and(|t| t.contains("flow rate"))),
        "proposal serves must reach the element item: {serves:?}"
    );
    let evidence = item["evidence"].as_array().expect("evidence array");
    assert!(
        !evidence.is_empty(),
        "element item must carry evidence from the linked published page: {item}"
    );
    assert!(evidence[0]["citation"].is_u64(), "{evidence:?}");
    assert_eq!(evidence[0]["page_id"].as_str(), Some(page_id.to_string().as_str()));

    // 属性元素：serves 来自 needs.properties；没有采纳提案就没有 examples
    let s2 = f
        .call_tool_ok(
            &f.editor.read_token,
            "search_ontology",
            json!({"query": "flow_rate", "types": ["attribute_type"]}),
        )
        .await;
    let items2 = s2["structuredContent"]["items"].as_array().expect("items2");
    let attr = items2
        .iter()
        .find(|i| i["key"] == "flow_rate")
        .unwrap_or_else(|| panic!("flow_rate element item missing: {s2}"));
    assert!(
        attr["serves"]
            .as_array()
            .is_some_and(|a| a
                .iter()
                .any(|q| q["id"].as_str() == Some(cq_id.to_string().as_str()))),
        "needs.properties must surface as serves: {attr}"
    );
    assert!(
        attr["examples"].as_array().is_some_and(|a| a.is_empty()),
        "no adopted proposal → no examples: {attr}"
    );

    f.clean().await?;
    Ok(())
}

/// 0077 §5.4 / Cut 1.3：页面 HTTP 读路径与 MCP 同一份可见性——Viewer 与他人令牌看不到草稿，
/// 本域 curator 与 KB Editor 会话看得到工作稿，编辑回 draft 后对外仍是已发布版本。
#[tokio::test]
async fn cut1_http_page_reads_follow_role_and_token_visibility() -> anyhow::Result<()> {
    let Some(f) = OntoFixture::new("t4").await? else {
        return Ok(());
    };
    let pool = &f.state.pool;

    // viewer 是本域 curator（KB viewer），按 ADR 0076 §2 要看得到本域草稿才能发布
    let domain = domains::create_domain(
        pool,
        f.kb,
        "Pump Domain",
        Some("pump-domain"),
        None,
        None,
        f.admin.user.id,
    )
    .await?;
    domains::upsert_member(pool, f.kb, domain.id, f.viewer.user.id, "curator", f.admin.user.id)
        .await?;

    let mk_req = |title: &str, slug: &str, body: &str, domain_id: Option<Uuid>| {
        serde_json::from_value::<domains_routes::CreatePageReq>(json!({
            "title": title,
            "slug": slug,
            "body": body,
            "domain_id": domain_id,
            "links": []
        }))
        .expect("CreatePageReq")
    };
    let plain = domains_routes::create_page(
        State(f.state.clone()),
        f.editor.session(),
        Path(f.kb),
        Json(mk_req("Plain Draft", "plain-draft", "PLAIN_DRAFT_SECRET body", None)),
    )
    .await
    .map_err(|_| anyhow::anyhow!("editor create plain draft failed"))?
    .0;
    let plain_id: Uuid = plain["page"]["id"].as_str().expect("plain id").parse()?;
    let in_domain = domains_routes::create_page(
        State(f.state.clone()),
        f.editor.session(),
        Path(f.kb),
        Json(mk_req(
            "Domain Draft",
            "domain-draft",
            "DOMAIN_DRAFT_SECRET body",
            Some(domain.id),
        )),
    )
    .await
    .map_err(|_| anyhow::anyhow!("editor create domain draft failed"))?
    .0;
    let domain_page_id: Uuid = in_domain["page"]["id"].as_str().expect("domain id").parse()?;

    let q = || domains_routes::PageListQuery {
        domain_id: None,
        status: None,
        include_deleted: false,
    };

    // 1. viewer 会话：别人的无域草稿看不见；本域草稿作为 curator 看得见
    let v_list = domains_routes::list_pages(
        State(f.state.clone()),
        f.viewer.session(),
        Path(f.kb),
        Query(q()),
    )
    .await
    .map_err(|_| anyhow::anyhow!("viewer list_pages failed"))?
    .0;
    let v_ids: Vec<String> = v_list
        .as_array()
        .expect("array")
        .iter()
        .filter_map(|p| p["id"].as_str().map(str::to_string))
        .collect();
    assert!(
        !v_ids.contains(&plain_id.to_string()),
        "viewer must not see another user's undomained draft: {v_list}"
    );
    assert!(
        v_ids.contains(&domain_page_id.to_string()),
        "domain curator must see drafts in their own domain: {v_list}"
    );
    assert!(
        domains_routes::get_page(
            State(f.state.clone()),
            f.viewer.session(),
            Path((f.kb, plain_id))
        )
        .await
        .is_err(),
        "invisible draft must answer 404, not leak"
    );
    let v_dom = domains_routes::get_page(
        State(f.state.clone()),
        f.viewer.session(),
        Path((f.kb, domain_page_id)),
    )
    .await
    .map_err(|_| anyhow::anyhow!("curator get_page failed"))?
    .0;
    assert_eq!(v_dom["page"]["status"], "draft");

    // 2. 令牌：别人的草稿看不见；创建者本人看得到自己的草稿
    assert!(
        domains_routes::get_page(
            State(f.state.clone()),
            f.editor2.pat_session("write", f.editor2.write_token_id),
            Path((f.kb, plain_id))
        )
        .await
        .is_err(),
        "another user's PAT must not read someone else's draft"
    );
    let own = domains_routes::get_page(
        State(f.state.clone()),
        f.editor.pat_session("write", f.editor.write_token_id),
        Path((f.kb, plain_id)),
    )
    .await
    .map_err(|_| anyhow::anyhow!("creator PAT get_page failed"))?
    .0;
    assert_eq!(own["page"]["status"], "draft");

    // 3. KB Editor 会话 = 评审视角，看得到全部工作稿
    let e2_list = domains_routes::list_pages(
        State(f.state.clone()),
        f.editor2.session(),
        Path(f.kb),
        Query(q()),
    )
    .await
    .map_err(|_| anyhow::anyhow!("editor2 list_pages failed"))?
    .0;
    let e2_ids: Vec<String> = e2_list
        .as_array()
        .expect("array")
        .iter()
        .filter_map(|p| p["id"].as_str().map(str::to_string))
        .collect();
    assert!(e2_ids.contains(&plain_id.to_string()), "{e2_list}");
    assert!(e2_ids.contains(&domain_page_id.to_string()), "{e2_list}");

    // 4. 发布后 viewer 可读；编辑回 draft 后对外仍是已发布版本，不泄露未发布改动
    let _ = domains_routes::publish_page(
        State(f.state.clone()),
        f.admin.session(),
        Path((f.kb, plain_id)),
    )
    .await
    .map_err(|_| anyhow::anyhow!("admin publish_page failed"))?;
    let upd = serde_json::from_value::<domains_routes::UpdatePageReq>(json!({
        "title": "Edited Secret Title",
        "body": "EDITED_DRAFT_SECRET body"
    }))
    .expect("UpdatePageReq");
    let _ = domains_routes::update_page(
        State(f.state.clone()),
        f.admin.session(),
        Path((f.kb, plain_id)),
        Json(upd),
    )
    .await
    .map_err(|_| anyhow::anyhow!("admin update_page failed"))?;
    let v_after = domains_routes::get_page(
        State(f.state.clone()),
        f.viewer.session(),
        Path((f.kb, plain_id)),
    )
    .await
    .map_err(|_| anyhow::anyhow!("viewer get_page after edit failed"))?
    .0;
    assert_eq!(v_after["page"]["status"], "published");
    let dumped = serde_json::to_string(&v_after)?;
    assert!(
        dumped.contains("PLAIN_DRAFT_SECRET"),
        "published version must stay readable: {dumped}"
    );
    assert!(
        !dumped.contains("EDITED_DRAFT_SECRET") && !dumped.contains("Edited Secret Title"),
        "unpublished edit leaked over HTTP: {dumped}"
    );
    let v_list_after = domains_routes::list_pages(
        State(f.state.clone()),
        f.viewer.session(),
        Path(f.kb),
        Query(q()),
    )
    .await
    .map_err(|_| anyhow::anyhow!("viewer list_pages after edit failed"))?
    .0;
    assert!(
        !serde_json::to_string(&v_list_after)?.contains("EDITED_DRAFT_SECRET"),
        "list_pages leaked unpublished edit: {v_list_after}"
    );

    f.clean().await?;
    Ok(())
}