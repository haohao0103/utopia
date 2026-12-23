//! Cut 1.2 Domain 业务域 + Cut 1.3 Ontology Pages 两态治理连库验收（0077）。
//!
//! 覆盖：规则自动归入（Snippets 同步 / 本体提案采纳 / 手动对象归属 / 全量重归）、
//! 归档软删除语义、域权限叠加不替代 KB 权限、ADR 0076 §2 三条 Agent 红线、
//! Pages 两态发布/编辑回退/下线/软删、域过滤检索复用既有索引、审计与 token_id 留痕。

use super::{domains_routes, ontology_routes, question_routes};
use axum::extract::{Path, State};
use axum::response::IntoResponse;
use axum::Json;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use utopia_core::models::{User};
use utopia_store::domains;
use uuid::Uuid;
use wiremock::{matchers::method, Mock, MockServer, Request, ResponseTemplate};

use crate::auth::SessionOrToken;

struct Actor {
    user: User,
    kb: Uuid,
    token_id: Uuid,
}

impl Actor {
    fn session(&self) -> SessionOrToken {
        SessionOrToken {
            user: self.user.clone(),
            pat: None,
        }
    }
    fn pat_write(&self) -> SessionOrToken {
        self.pat("write")
    }
    fn pat_read(&self) -> SessionOrToken {
        self.pat("read")
    }
    fn pat(&self, scope: &str) -> SessionOrToken {
        SessionOrToken {
            user: self.user.clone(),
            pat: Some(utopia_store::tokens::Authenticated {
                user_id: self.user.id,
                token_id: self.token_id,
                scope: scope.to_string(),
                kb_ids: Some(vec![self.kb]),
            }),
        }
    }
}

struct Fixture {
    state: crate::state::AppState,
    pool: sqlx::MySqlPool,
    org: Uuid,
    kb: Uuid,
    other_kb: Uuid,
    source: Uuid,
    admin: Actor,
    editor: Actor,
    curator: Actor,
    viewer: Actor,
    _server: MockServer,
    feed: Arc<Mutex<String>>,
    dir: PathBuf,
}

trait MustOk<T> {
    fn must_ok(self, what: &str) -> T;
}
impl<T, E: IntoResponse> MustOk<T> for Result<T, E> {
    fn must_ok(self, what: &str) -> T {
        match self {
            Ok(v) => v,
            Err(e) => panic!("{what}: unexpected error status {}", e.into_response().status()),
        }
    }
}
impl<T> MustOk<T> for Option<T> {
    fn must_ok(self, what: &str) -> T {
        self.unwrap_or_else(|| panic!("{what}: expected Some"))
    }
}

fn expect_status<T, E: IntoResponse>(r: Result<T, E>, want: u16, what: &str) {
    match r {
        Ok(_) => panic!("{what}: expected HTTP {want}, got Ok"),
        Err(e) => {
            let code = e.into_response().status().as_u16();
            assert_eq!(code, want, "{what}: unexpected status");
        }
    }
}

impl Fixture {
    async fn new() -> anyhow::Result<Option<Self>> {
        let Some(url) = utopia_store::test_db::url() else {
            return Ok(None);
        };
        let pool = utopia_store::test_db::pool(&url).await.map_err(|e| anyhow::anyhow!("fixture step 1: {e:?}"))?;
        // 清理历史失败运行残留的同名测试组织
        let _ = sqlx::query("DELETE FROM knowledge_bases WHERE workspace_id IN (SELECT id FROM workspaces WHERE name = 'domain-test')")
            .execute(&pool).await;
        let _ = sqlx::query("DELETE FROM organizations WHERE name = 'domain-test'")
            .execute(&pool).await;
        let (org, workspace, kb, other_kb, source) = (
            Uuid::now_v7(),
            Uuid::now_v7(),
            Uuid::now_v7(),
            Uuid::now_v7(),
            Uuid::now_v7(),
        );
        sqlx::query("INSERT INTO organizations(id,name) VALUES(?,'domain-test')")
            .bind(org)
            .execute(&pool)
            .await.map_err(|e| anyhow::anyhow!("fixture step 2: {e:?}"))?;
        sqlx::query("INSERT INTO workspaces(id,org_id,name) VALUES(?,?,'domain-test')")
            .bind(workspace)
            .bind(org)
            .execute(&pool)
            .await.map_err(|e| anyhow::anyhow!("fixture step 3: {e:?}"))?;
        sqlx::query("INSERT INTO knowledge_bases(id,workspace_id,name) VALUES(?,?,'domain-test'),(?,?,'domain-other')")
            .bind(kb)
            .bind(workspace)
            .bind(other_kb)
            .bind(workspace)
            .execute(&pool)
            .await.map_err(|e| anyhow::anyhow!("fixture step 4: {e:?}"))?;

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
        .bind(json!({"url": format!("{}/feed", server.uri()), "format": "csv"}))
        .execute(&pool)
        .await.map_err(|e| anyhow::anyhow!("fixture step 5: {e:?}"))?;

        async fn mk_actor(
            pool: &sqlx::MySqlPool,
            _state: &crate::state::AppState,
            org: Uuid,
            kb: Uuid,
            role: Option<&str>,
            label: &str,
        ) -> anyhow::Result<Actor> {
            let uid = Uuid::now_v7();
            let email = format!("{label}-{uid}@domain.test");
            sqlx::query(
                "INSERT INTO users(id,org_id,email,display_name,password_hash,is_admin) VALUES(?,?,?,?, 'unused', ?)",
            )
            .bind(uid)
            .bind(org)
            .bind(&email)
            .bind(label)
            .bind(false)
            .execute(pool)
            .await.map_err(|e| anyhow::anyhow!("fixture step 6: {e:?}"))?;
            if let Some(r) = role {
                sqlx::query("INSERT INTO kb_members(kb_id,user_id,role) VALUES(?,?,?)")
                    .bind(kb)
                    .bind(uid)
                    .bind(r)
                    .execute(pool)
                    .await.map_err(|e| anyhow::anyhow!("fixture step 7: {e:?}"))?;
            }
            let user = utopia_store::accounts::find_user_by_id(pool, uid)
                .await.map_err(|e| anyhow::anyhow!("fixture step 8: {e:?}"))?
                .must_ok("user row");
            let kbs = [kb];
            let (tv_w, raw_w) = utopia_store::tokens::issue(
                pool,
                uid,
                &format!("{label}-w"),
                "write",
                Some(&kbs),
                None,
            )
            .await.map_err(|e| anyhow::anyhow!("fixture step 9: {e:?}"))?;
            let (_, raw_r) = utopia_store::tokens::issue(
                pool,
                uid,
                &format!("{label}-r"),
                "read",
                Some(&kbs),
                None,
            )
            .await.map_err(|e| anyhow::anyhow!("fixture step 10: {e:?}"))?;
            // 真实认证链路校验一遍签发的令牌可用
            let auth_w = utopia_store::tokens::authenticate(pool, &raw_w).await.map_err(|e| anyhow::anyhow!("fixture step 11: {e:?}"))?;
            assert_eq!(auth_w.token_id, tv_w.id);
            assert!(utopia_store::tokens::authenticate(pool, &raw_r).await.map_err(|e| anyhow::anyhow!("fixture step 12: {e:?}"))?.token_id != tv_w.id);
            Ok(Actor {
                user,
                kb,
                token_id: tv_w.id,
            })
        }

        let dir = std::env::temp_dir().join(format!("utopia-domains-{kb}"));
        let cfg = utopia_core::config::AppConfig {
            data_dir: dir.to_string_lossy().into_owned(),
            ..Default::default()
        };
        let search = Arc::new(utopia_search::SearchIndex::open(&dir.join("search"))?);
        let state = crate::state::AppState::new(pool.clone(), &cfg, search, "test-only".into());

        // admin 为 KB Admin（矩阵角色 admin，非系统管理员）
        let admin = mk_actor(&pool, &state, org, kb, Some("admin"), "admin").await.map_err(|e| anyhow::anyhow!("fixture step 13: {e:?}"))?;
        let editor = mk_actor(&pool, &state, org, kb, Some("editor"), "editor").await.map_err(|e| anyhow::anyhow!("fixture step 15: {e:?}"))?;
        let curator = mk_actor(&pool, &state, org, kb, Some("viewer"), "curator").await.map_err(|e| anyhow::anyhow!("fixture step 16: {e:?}"))?;
        let viewer = mk_actor(&pool, &state, org, kb, Some("viewer"), "viewer").await.map_err(|e| anyhow::anyhow!("fixture step 17: {e:?}"))?;
        // 非本库成员：验证 KB 守卫先于 Domain 守卫
        let outsider_uid = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO users(id,org_id,email,display_name,password_hash) VALUES(?,?,?,'outsider','unused')",
        )
        .bind(outsider_uid)
        .bind(org)
        .bind(format!("outsider-{outsider_uid}@domain.test"))
        .execute(&pool)
        .await.map_err(|e| anyhow::anyhow!("fixture step 18: {e:?}"))?;

        Ok(Some(Self {
            state,
            pool,
            org,
            kb,
            other_kb,
            source,
            admin,
            editor,
            curator,
            viewer,
            _server: server,
            feed,
            dir,
        }))
    }

    fn set_feed(&self, body: &str) {
        *self.feed.lock().unwrap() = body.to_string();
    }

    async fn snippet_domain(&self, external_key: &str) -> anyhow::Result<Option<Uuid>> {
        let v: Option<Uuid> = sqlx::query_scalar(
            "SELECT domain_id FROM snippets WHERE source_id = ? AND external_key = ?",
        )
        .bind(self.source)
        .bind(external_key)
        .fetch_one(&self.pool)
        .await?;
        Ok(v)
    }

    async fn search_ids(&self, domain_id: Uuid, q: &str, caller: SessionOrToken) -> Vec<Value> {
        let res = domains_routes::search_in_domain(
            State(self.state.clone()),
            caller,
            Path((self.kb, domain_id)),
            Json(domains_routes::DomainSearchReq {
                query: q.to_string(),
                top_k: 10,
            }),
        )
        .await;
        let v = res.unwrap_or_else(|e| panic!("search failed: {:?}", e.into_response().status()));
        serde_json::from_value(v.0).unwrap()
    }

    async fn cleanup(self) -> anyhow::Result<()> {
        let _ = sqlx::query("DELETE FROM jobs WHERE kb_id = ?")
            .bind(self.kb)
            .execute(&self.pool)
            .await;
        sqlx::query("DELETE FROM knowledge_bases WHERE id IN (?, ?)")
            .bind(self.kb)
            .bind(self.other_kb)
            .execute(&self.pool)
            .await?;
        sqlx::query("DELETE FROM organizations WHERE id = ?")
            .bind(self.org)
            .execute(&self.pool)
            .await?;
        let _ = std::fs::remove_dir_all(&self.dir);
        Ok(())
    }
}

#[tokio::test]
async fn cut_1_2_domain_rules_assignment_archive_and_permissions() -> anyhow::Result<()> {
    let Some(fx) = Fixture::new().await? else {
        eprintln!("skip: UTOPIA_DATABASE_URL not set");
        return Ok(());
    };

    // 1. KB Viewer 不能建域；非本库成员即使被指定域角色也无准入
    let res = domains_routes::create_domain(
        State(fx.state.clone()),
        fx.viewer.session(),
        Path(fx.kb),
        Json(domains_routes::CreateDomainReq {
            name: "Finance".into(),
            slug: Some("finance".into()),
            description: None,
            color: None,
        }),
    )
    .await;
    expect_status(res, 403, "kb viewer cannot create domain");

    let d1 = domains_routes::create_domain(
        State(fx.state.clone()),
        fx.admin.session(),
        Path(fx.kb),
        Json(domains_routes::CreateDomainReq {
            name: "Finance".into(),
            slug: Some("finance".into()),
            description: None,
            color: None,
        }),
    )
    .await
    .must_ok("admin creates domain")
    .0;
    let d1_id: Uuid = serde_json::from_value(d1["id"].clone()).unwrap();

    let d2 = domains_routes::create_domain(
        State(fx.state.clone()),
        fx.admin.session(),
        Path(fx.kb),
        Json(domains_routes::CreateDomainReq {
            name: "Growth".into(),
            slug: Some("growth".into()),
            description: None,
            color: None,
        }),
    )
    .await
    .must_ok("admin creates domain2")
    .0;
    let d2_id: Uuid = serde_json::from_value(d2["id"].clone()).unwrap();

    // 2. 规则 CRUD + 成员角色校验
    let res = domains_routes::add_rule(
        State(fx.state.clone()),
        fx.viewer.session(),
        Path((fx.kb, d1_id)),
        Json(domains_routes::AddRuleReq {
            match_kind: "tag_value".into(),
            match_value: "orchardtag".into(),
            priority: 10,
        }),
    )
    .await;
    expect_status(res, 403, "kb viewer cannot add rule");

    let _ = domains_routes::add_rule(
        State(fx.state.clone()),
        fx.editor.session(),
        Path((fx.kb, d1_id)),
        Json(domains_routes::AddRuleReq {
            match_kind: "tag_value".into(),
            match_value: "orchardtag".into(),
            priority: 10,
        }),
    )
    .await
    .must_ok("editor adds rule");

    let _ = domains_routes::add_rule(
        State(fx.state.clone()),
        fx.admin.session(),
        Path((fx.kb, d1_id)),
        Json(domains_routes::AddRuleReq {
            match_kind: "ontology_key".into(),
            match_value: "orchard_invoice".into(),
            priority: 20,
        }),
    )
    .await
    .must_ok("admin adds ontology_key rule");

    let res = domains_routes::set_member(
        State(fx.state.clone()),
        fx.admin.session(),
        Path((fx.kb, d1_id, fx.curator.user.id)),
        Json(domains_routes::SetMemberReq {
            role: "bogus_role".into(),
        }),
    )
    .await;
    assert!(res.is_err(), "invalid member role rejected");

    let _ = domains_routes::set_member(
        State(fx.state.clone()),
        fx.admin.session(),
        Path((fx.kb, d1_id, fx.curator.user.id)),
        Json(domains_routes::SetMemberReq {
            role: "curator".into(),
        }),
    )
    .await
    .must_ok("set curator");

    // 3. Snippets 同步后自动归入
    fx.set_feed(
        "term,definition,aliases,tags\nOrchardClose,Orchard close is month end close,关账,orchardtag\nOtherTerm,Unrelated definition word,其他,general\n",
    );
    let stats = crate::ingest_sources::sync_source_with_ack(&fx.state, fx.source, false).await?;
    assert_eq!(stats.created, 2);
    assert_eq!(fx.snippet_domain("OrchardClose").await?, Some(d1_id), "tag rule auto assigns snippet");
    assert_eq!(fx.snippet_domain("OtherTerm").await?, None, "unmatched snippet stays unassigned");

    // 4. 本体提案采纳后自动按 ontology_key 归入未归档域
    utopia_store::ontology::save_agent_proposals(
        &fx.pool,
        fx.kb,
        &[utopia_store::ontology::AgentProposal {
            section: "entity_types".into(),
            key: "orchard_invoice".into(),
            payload: json!({"label":"Orchard Invoice","description":"invoice entity"}),
            serves: vec![],
            signatures: json!([]),
        }],
    )
    .await?;

    // PAT（Agent）不能采纳提案
    let adopt_res = question_routes::adopt(
        State(fx.state.clone()),
        fx.editor.pat_write(),
        Path(fx.kb),
        Json(question_routes::AdoptReq {
            section: "entity_types".into(),
            key: "orchard_invoice".into(),
            edits: Default::default(),
        }),
    )
    .await;
    expect_status(adopt_res, 403, "write PAT cannot adopt proposal");

    let _ = question_routes::adopt(
        State(fx.state.clone()),
        fx.editor.session(),
        Path(fx.kb),
        Json(question_routes::AdoptReq {
            section: "entity_types".into(),
            key: "orchard_invoice".into(),
            edits: Default::default(),
        }),
    )
    .await
    .must_ok("editor adopts proposal");

    let objs = domains::list_objects(&fx.pool, fx.kb, Some(d1_id), Some("entity_type")).await?;
    assert!(
        objs.iter().any(|o| o.target_key == "orchard_invoice"),
        "adopted entity type auto assigned to domain: {objs:?}"
    );

    // 5. 手动对象归属 + 跨域隔离 + 归档后不再参与匹配且权限失效
    let res = domains_routes::upsert_object_assignment(
        State(fx.state.clone()),
        fx.editor.session(),
        Path(fx.kb),
        Json(domains_routes::UpsertObjectReq {
            target_kind: "entity_type".into(),
            target_key: "orchard_invoice".into(),
            domain_id: Some(d2_id),
            tags: None,
        }),
    )
    .await;
    assert!(res.is_ok(), "move object assignment to d2");

    // 归档 D1：curator 的本域附加权限立刻失效
    let _ = domains_routes::archive_domain(
        State(fx.state.clone()),
        fx.admin.session(),
        Path((fx.kb, d1_id)),
    )
    .await
    .must_ok("archive d1");

    assert_eq!(
        domains::domain_role(&fx.pool, fx.kb, d1_id, fx.curator.user.id).await?,
        Some("curator".to_string()),
        "member row preserved on archive"
    );
    assert!(
        !domains::can_publish_page(
            utopia_core::models::Role::Viewer,
            Some("curator"),
            true
        ),
        "archived domain curator loses publish right"
    );

    fx.set_feed(
        "term,definition,aliases,tags\nOrchardClose,Orchard close is month end close,关账,orchardtag\nOtherTerm,Unrelated definition word,其他,general\nNewTagged,Another tagged item,newtag,orchardtag\n",
    );
    crate::ingest_sources::sync_source_with_ack(&fx.state, fx.source, false).await?;
    let _ = domains_routes::reconcile(
        State(fx.state.clone()),
        fx.admin.session(),
        Path(fx.kb),
    )
    .await
    .must_ok("reconcile with archived domain");
    assert_eq!(
        fx.snippet_domain("NewTagged").await?,
        None,
        "archived domain rules do not match new snippets"
    );

    // 取消归档恢复
    let _ = domains_routes::unarchive_domain(
        State(fx.state.clone()),
        fx.admin.session(),
        Path((fx.kb, d1_id)),
    )
    .await
    .must_ok("unarchive d1");
    let _ = domains_routes::reconcile(
        State(fx.state.clone()),
        fx.admin.session(),
        Path(fx.kb),
    )
    .await
    .must_ok("reconcile after unarchive");
    assert_eq!(
        fx.snippet_domain("NewTagged").await?,
        Some(d1_id),
        "unarchived domain matches again"
    );

    // 6. 审计留痕
    let audit_n: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM audit_events WHERE target_id = ? AND action IN ('domain.created','domain.archived','domain.unarchived')",
    )
    .bind(d1_id)
    .fetch_one(&fx.pool)
    .await?;
    assert!(audit_n >= 3, "domain lifecycle audited: {audit_n}");

    fx.cleanup().await?;
    Ok(())
}

#[tokio::test]
async fn cut_1_3_pages_two_state_agent_redlines_and_domain_search() -> anyhow::Result<()> {
    let Some(fx) = Fixture::new().await? else {
        eprintln!("skip: UTOPIA_DATABASE_URL not set");
        return Ok(());
    };

    let mk_domain = |name: &str, slug: &str| {
        let state = fx.state.clone();
        let caller = fx.admin.session();
        let kb = fx.kb;
        let name = name.to_string();
        let slug = slug.to_string();
        async move {
            domains_routes::create_domain(
                State(state),
                caller,
                Path(kb),
                Json(domains_routes::CreateDomainReq {
                    name,
                    slug: Some(slug),
                    description: None,
                    color: None,
                }),
            )
            .await
            .must_ok("ok")
            .0["id"]
                .clone()
        }
    };
    let d1_id: Uuid = serde_json::from_value(mk_domain("Finance", "fin").await).unwrap();
    let d2_id: Uuid = serde_json::from_value(mk_domain("Growth", "gro").await).unwrap();

    let _ = domains_routes::set_member(
        State(fx.state.clone()),
        fx.admin.session(),
        Path((fx.kb, d1_id, fx.curator.user.id)),
        Json(domains_routes::SetMemberReq {
            role: "curator".into(),
        }),
    )
    .await
    .must_ok("set curator");

    // 本体链接目标
    let et_id = Uuid::now_v7();
    sqlx::query("INSERT INTO entity_types(id,kb_id,`key`,label) VALUES(?,?,?,?)")
        .bind(et_id)
        .bind(fx.kb)
        .bind("orchard_node")
        .bind("Orchard Node")
        .execute(&fx.pool)
        .await?;
    // 其他库的 entity_type（跨库链接应拒绝）
    let other_et = Uuid::now_v7();
    sqlx::query("INSERT INTO entity_types(id,kb_id,`key`,label) VALUES(?,?,?,?)")
        .bind(other_et)
        .bind(fx.other_kb)
        .bind("other_node")
        .bind("Other Node")
        .execute(&fx.pool)
        .await?;

    // 1. 草稿权限：KB Viewer（非 curator）403；curator（KB Viewer）也不能建草稿；KB Editor 可建
    let res = domains_routes::create_page(
        State(fx.state.clone()),
        fx.viewer.session(),
        Path(fx.kb),
        Json(domains_routes::CreatePageReq {
            title: "Viewer Draft".into(),
            slug: Some("viewer-draft".into()),
            summary: None,
            body: "viewer body".into(),
            domain_id: Some(d1_id),
            links: vec![],
        }),
    )
    .await;
    expect_status(res, 403, "kb viewer cannot create draft");

    let res = domains_routes::create_page(
        State(fx.state.clone()),
        fx.curator.session(),
        Path(fx.kb),
        Json(domains_routes::CreatePageReq {
            title: "Curator Draft".into(),
            slug: Some("curator-draft".into()),
            summary: None,
            body: "curator body".into(),
            domain_id: Some(d1_id),
            links: vec![],
        }),
    )
    .await;
    expect_status(res, 403, "domain curator without kb editor cannot create draft");

    let p_human = domains_routes::create_page(
        State(fx.state.clone()),
        fx.editor.session(),
        Path(fx.kb),
        Json(domains_routes::CreatePageReq {
            title: "Orchard Finance Playbook".into(),
            slug: Some("orchard-finance-playbook".into()),
            summary: Some("Finance summary".into()),
            body: "orchardquasar finance reconciliation handbook".into(),
            domain_id: Some(d1_id),
            links: vec![domains_routes::PageLinkInput {
                target_kind: "entity_type".into(),
                target_id: et_id,
            }],
        }),
    )
    .await
    .must_ok("editor creates human draft")
    .0;
    let p_human_id: Uuid = serde_json::from_value(p_human["page"]["id"].clone()).unwrap();
    assert_eq!(p_human["page"]["status"], "draft");
    assert_eq!(p_human["page"]["created_via"], "person");
    assert_eq!(p_human["links"].as_array().must_ok("ok").len(), 1);

    // 跨库链接：页面主体也不落库（原子性）
    let res = domains_routes::create_page(
        State(fx.state.clone()),
        fx.editor.session(),
        Path(fx.kb),
        Json(domains_routes::CreatePageReq {
            title: "Bad Link Page".into(),
            slug: Some("bad-link-page".into()),
            summary: None,
            body: "bad link body".into(),
            domain_id: Some(d1_id),
            links: vec![domains_routes::PageLinkInput {
                target_kind: "entity_type".into(),
                target_id: other_et,
            }],
        }),
    )
    .await;
    assert!(res.is_err(), "cross-kb link rejected");
    let bad_exists: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM ontology_pages WHERE slug = 'bad-link-page'")
        .fetch_one(&fx.pool)
        .await?;
    assert_eq!(bad_exists, 0, "invalid links leave no orphan page row");

    // 2. Agent（PAT）草稿边界与审批红线
    let p_agent = domains_routes::create_page(
        State(fx.state.clone()),
        fx.editor.pat_write(),
        Path(fx.kb),
        Json(domains_routes::CreatePageReq {
            title: "Agent Draft".into(),
            slug: Some("agent-draft".into()),
            summary: None,
            body: "agent draft body".into(),
            domain_id: Some(d1_id),
            links: vec![],
        }),
    )
    .await
    .must_ok("write PAT creates agent draft")
    .0;
    let p_agent_id: Uuid = serde_json::from_value(p_agent["page"]["id"].clone()).unwrap();
    assert_eq!(p_agent["page"]["created_via"], "agent");

    // PAT 可以改自己的 agent 草稿
    let _ = domains_routes::update_page(
        State(fx.state.clone()),
        fx.editor.pat_write(),
        Path((fx.kb, p_agent_id)),
        Json(domains_routes::UpdatePageReq {
            title: None,
            summary: None,
            body: Some("agent updated body".into()),
            domain_id: None,
        }),
    )
    .await
    .must_ok("PAT edits own agent draft");

    // PAT 不能改人创建的草稿
    let res = domains_routes::update_page(
        State(fx.state.clone()),
        fx.editor.pat_write(),
        Path((fx.kb, p_human_id)),
        Json(domains_routes::UpdatePageReq {
            title: None,
            summary: None,
            body: Some("tampered".into()),
            domain_id: None,
        }),
    )
    .await;
    expect_status(res, 403, "PAT cannot edit person draft");

    // read scope PAT 连自己的草稿也不能改（scope 是上限）
    let res = domains_routes::update_page(
        State(fx.state.clone()),
        fx.editor.pat_read(),
        Path((fx.kb, p_agent_id)),
        Json(domains_routes::UpdatePageReq {
            title: None,
            summary: None,
            body: Some("nope".into()),
            domain_id: None,
        }),
    )
    .await;
    expect_status(res, 403, "read PAT cannot write draft");

    // 发布草稿：KB Editor 但不是本域 curator / admin -> 403 + 留痕
    let res = domains_routes::publish_page(
        State(fx.state.clone()),
        fx.editor.session(),
        Path((fx.kb, p_human_id)),
    )
    .await;
    expect_status(res, 403, "kb editor non-curator cannot publish domain page");

    // PAT 即使绑定的是 Owner/curator 也不能发布
    let res = domains_routes::publish_page(
        State(fx.state.clone()),
        fx.admin.pat_write(),
        Path((fx.kb, p_human_id)),
    )
    .await;
    expect_status(res, 403, "PAT cannot publish even for admin");

    // 非本域 curator（d2 的 curator 或 d1 curator 发 d2 页）：先建 d2 草稿，让 d1 curator 发布 -> 403
    let p_d2 = domains_routes::create_page(
        State(fx.state.clone()),
        fx.admin.session(),
        Path(fx.kb),
        Json(domains_routes::CreatePageReq {
            title: "Growth Page".into(),
            slug: Some("growth-page".into()),
            summary: None,
            body: "growthquasar growth handbook".into(),
            domain_id: Some(d2_id),
            links: vec![],
        }),
    )
    .await
    .must_ok("ok")
    .0;
    let p_d2_id: Uuid = serde_json::from_value(p_d2["page"]["id"].clone()).unwrap();
    let res = domains_routes::publish_page(
        State(fx.state.clone()),
        fx.curator.session(),
        Path((fx.kb, p_d2_id)),
    )
    .await;
    expect_status(res, 403, "d1 curator cannot publish d2 page");

    // 本域 curator（KB Viewer）发布本域草稿 -> 200，物化文档 ready
    let published = domains_routes::publish_page(
        State(fx.state.clone()),
        fx.curator.session(),
        Path((fx.kb, p_human_id)),
    )
    .await
    .must_ok("domain curator publishes page in own domain")
    .0;
    assert_eq!(published["status"], "published");
    assert!(published["published_at"].is_string());

    // 确认来源 extract=false
    let pages_source_cfg: Value = sqlx::query_scalar(
        "SELECT s.config FROM sources s JOIN documents d ON d.source_id = s.id WHERE d.kb_id = ? AND d.external_key = ?",
    )
    .bind(fx.kb)
    .bind(utopia_store::pages::materialized_external_key(p_human_id))
    .fetch_one(&fx.pool)
    .await?;
    assert_eq!(pages_source_cfg["extract"], false, "pages source must disable extract");

    // 域过滤检索：d1 搜得到，d2 搜不到
    assert!(
        !fx.search_ids(d1_id, "orchardquasar", fx.viewer.session()).await.is_empty(),
        "published page visible in own domain search"
    );
    assert!(
        fx.search_ids(d2_id, "orchardquasar", fx.viewer.session()).await.is_empty(),
        "page not visible in other domain search"
    );

    // PAT 不能编辑已发布页面（即使是自己创建的 agent 页面，先发布 agent 页再试）
    let _ = domains_routes::publish_page(
        State(fx.state.clone()),
        fx.admin.session(),
        Path((fx.kb, p_agent_id)),
    )
    .await
    .must_ok("admin publishes agent page");
    let res = domains_routes::update_page(
        State(fx.state.clone()),
        fx.editor.pat_write(),
        Path((fx.kb, p_agent_id)),
        Json(domains_routes::UpdatePageReq {
            title: None,
            summary: None,
            body: Some("edit published".into()),
            domain_id: None,
        }),
    )
    .await;
    expect_status(res, 403, "PAT cannot edit published page");

    // 3. 已发布页面编辑退回 draft，旧发布版物化文档在域检索中仍可见
    let updated = domains_routes::update_page(
        State(fx.state.clone()),
        fx.editor.session(),
        Path((fx.kb, p_human_id)),
        Json(domains_routes::UpdatePageReq {
            title: None,
            summary: None,
            body: Some("brandnewbody draft edits not yet published".into()),
            domain_id: None,
        }),
    )
    .await
    .must_ok("editor edits published page")
    .0;
    assert_eq!(updated["status"], "draft", "edited published page returns to draft");
    assert!(
        !fx.search_ids(d1_id, "orchardquasar", fx.viewer.session()).await.is_empty(),
        "old materialized doc remains searchable while page back to draft"
    );
    assert!(
        fx.search_ids(d1_id, "brandnewbody", fx.viewer.session()).await.is_empty(),
        "unpublished draft body not searchable"
    );

    // 4. 显式下线：撤回物化文档，检索不可见
    let _ = domains_routes::unpublish_page(
        State(fx.state.clone()),
        fx.curator.session(),
        Path((fx.kb, p_human_id)),
    )
    .await
    .must_ok("curator unpublishes");
    assert!(
        fx.search_ids(d1_id, "orchardquasar", fx.viewer.session()).await.is_empty(),
        "unpublished page removed from domain search"
    );

    // 5. 重新发布再软删：软删后检索不可见、get_page 404、越权软删留痕
    let p_d2_forbidden = domains_routes::delete_page(
        State(fx.state.clone()),
        fx.curator.session(),
        Path((fx.kb, p_d2_id)),
    )
    .await;
    expect_status(p_d2_forbidden, 403, "non-curator cannot soft delete page");

    let _ = domains_routes::publish_page(
        State(fx.state.clone()),
        fx.admin.session(),
        Path((fx.kb, p_human_id)),
    )
    .await
    .must_ok("re-publish page");
    assert!(
        !fx.search_ids(d1_id, "brandnewbody", fx.viewer.session()).await.is_empty(),
        "republished new body searchable"
    );
    let _ = domains_routes::delete_page(
        State(fx.state.clone()),
        fx.admin.session(),
        Path((fx.kb, p_human_id)),
    )
    .await
    .must_ok("admin soft deletes page");
    assert!(
        fx.search_ids(d1_id, "brandnewbody", fx.viewer.session()).await.is_empty(),
        "soft deleted page removed from domain search"
    );
    let get_deleted = domains_routes::get_page(
        State(fx.state.clone()),
        fx.viewer.session(),
        Path((fx.kb, p_human_id)),
    )
    .await;
    expect_status(get_deleted, 404, "soft deleted page returns 404");

    // 6. 提案复核权限：本域 curator（KB Viewer）可复核本域提案；非本域 curator 不可；PAT 不可
    utopia_store::ontology::save_agent_proposals(
        &fx.pool,
        fx.kb,
        &[utopia_store::ontology::AgentProposal {
            section: "entity_types".into(),
            key: "curator_review_key".into(),
            payload: json!({"label":"Curator Review","ontology_key":"curator_review_key"}),
            serves: vec![],
            signatures: json!([]),
        }],
    )
    .await?;
    let _ = domains_routes::add_rule(
        State(fx.state.clone()),
        fx.admin.session(),
        Path((fx.kb, d1_id)),
        Json(domains_routes::AddRuleReq {
            match_kind: "ontology_key".into(),
            match_value: "curator_review_key".into(),
            priority: 5,
        }),
    )
    .await
    .must_ok("add proposal ontology_key rule");

    // d1 curator 复核归入 d1 的提案 -> 允许（走 require_proposal_reviewer 返回 Some(d1_id)）
    let reviewer = super::domains_routes::require_proposal_reviewer(
        &fx.state,
        &fx.curator.session(),
        fx.kb,
        "entity_types",
        "curator_review_key",
    )
    .await;
    assert_eq!(
        reviewer.ok().flatten(),
        Some(d1_id),
        "curator reviews proposal in own domain"
    );

    // PAT 不可复核
    let res = super::domains_routes::require_proposal_reviewer(
        &fx.state,
        &fx.admin.pat_write(),
        fx.kb,
        "entity_types",
        "curator_review_key",
    )
    .await;
    assert!(res.is_err(), "PAT cannot review proposal");

    // 非本域 curator（普通 viewer 无域角色）复核 -> 拒绝
    let res = super::domains_routes::require_proposal_reviewer(
        &fx.state,
        &fx.viewer.session(),
        fx.kb,
        "entity_types",
        "curator_review_key",
    )
    .await;
    expect_status(res, 403, "plain viewer cannot review proposal");

    // viewer 拒绝提案接口 -> 403；editor 拒绝 -> ok
    let res = ontology_routes::decide_proposal(
        State(fx.state.clone()),
        fx.viewer.session(),
        Path(fx.kb),
        Json(ontology_routes::DecideProposalReq {
            section: "entity_types".into(),
            key: "curator_review_key".into(),
            status: "rejected".into(),
            reason: Some("no".into()),
        }),
    )
    .await;
    expect_status(res, 403, "viewer cannot reject proposal");

    let _ = ontology_routes::decide_proposal(
        State(fx.state.clone()),
        fx.curator.session(),
        Path(fx.kb),
        Json(ontology_routes::DecideProposalReq {
            section: "entity_types".into(),
            key: "curator_review_key".into(),
            status: "rejected".into(),
            reason: Some("curator rejected".into()),
        }),
    )
    .await
    .must_ok("curator rejects proposal in own domain");

    // 7. 审计 token_id 注入 & 越权留痕
    let pub_forbidden: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM audit_events WHERE target_id = ? AND action = 'domain_page.publish_forbidden'",
    )
    .bind(p_human_id)
    .fetch_one(&fx.pool)
    .await?;
    assert!(pub_forbidden >= 2, "forbidden publish attempts audited: {pub_forbidden}");

    // PAT 创建页面的审计行带 token_id
    let pat_audit_detail: Option<Value> = sqlx::query_scalar(
        "SELECT detail FROM audit_events WHERE action = 'domain_page.created' AND target_id = ? ORDER BY created_at DESC LIMIT 1",
    )
    .bind(p_agent_id)
    .fetch_optional(&fx.pool)
    .await?
    .flatten();
    let detail = pat_audit_detail.must_ok("audit detail exists");
    assert_eq!(
        detail["token_id"].as_str().map(str::to_string),
        Some(fx.editor.token_id.to_string()),
        "PAT audit row records token_id: {detail}"
    );

    // 非本库成员访问 domain 列表 -> 403/404（KB 守卫拦截）
    let outsider_uid: Uuid = sqlx::query_scalar("SELECT id FROM users WHERE org_id = ? AND email LIKE 'outsider-%'")
        .bind(fx.org)
        .fetch_one(&fx.pool)
        .await?;
    let outsider_user = utopia_store::accounts::find_user_by_id(&fx.pool, outsider_uid)
        .await?
        .must_ok("ok");
    let outsider_session = SessionOrToken {
        user: outsider_user,
        pat: None,
    };
    let res = domains_routes::list_domains(
        State(fx.state.clone()),
        outsider_session,
        Path(fx.kb),
        axum::extract::Query(domains_routes::DomainListQuery {
            include_archived: false,
        }),
    )
    .await;
    assert!(res.is_err(), "non-member cannot list domains even if domain open");

    fx.cleanup().await?;
    Ok(())
}