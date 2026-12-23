//! 业务域（0077 Cut 1.2）与 Ontology Pages 两态治理（Cut 1.3）HTTP 接口。
//!
//! 红线（ADR 0076）：
//! 1. 每个接口第一步都是 KB 角色守卫 + 令牌作用域守卫（`require_reader_kb` / `require_kb`），
//!    Domain 成员与 curator 附加权限只在通过 KB 准入之后叠加；
//! 2. 域 curator 附加权限仅两项：未归档本域页面审批（发布/下线/软删）与本域提案复核；
//! 3. 域归档后规则不再匹配、curator 失效，但历史归属（snippets.domain_id、对象归属、
//!    页面原 domain_id）全部保留；
//! 4. 令牌代人操作时审计 detail 经 `audit::via_token` 写入 `token_id`（ADR 0014）。

use axum::extract::{Path, Query, State};
use axum::Json;
use serde::Deserialize;
use serde_json::{Value, json};
use utopia_core::models::{KnowledgeBase, OntologyPageRow, Role};
use utopia_core::AppError;
use uuid::Uuid;

use crate::auth::SessionOrToken;
use crate::error::ApiResult;
use crate::state::AppState;
use crate::{pages_service, retrieval};
use utopia_store::{audit, domains, pages};
use utopia_core::models::DomainObjectAssignment;

use super::documents_routes::require_reader_kb;

// ─────────────────────────────────────────────────────────────────────────────
// 守卫辅助
// ─────────────────────────────────────────────────────────────────────────────

async fn domain_reader(
    state: &AppState,
    caller: &SessionOrToken,
    kb_id: Uuid,
) -> ApiResult<(KnowledgeBase, Role)> {
    let kb = require_reader_kb(state, caller, kb_id).await?;
    let role = utopia_store::access::kb_role(&state.pool, &caller.user, &kb)
        .await?
        .ok_or(AppError::Forbidden)?;
    Ok((kb, role))
}

async fn domain_writer(
    state: &AppState,
    caller: &SessionOrToken,
    kb_id: Uuid,
) -> ApiResult<(KnowledgeBase, Role)> {
    caller.require_write(Some(kb_id))?;
    domain_reader(state, caller, kb_id).await
}

struct DomainAccess {
    domain_role: Option<String>,
    archived: bool,
}

async fn domain_access(
    state: &AppState,
    kb_id: Uuid,
    domain_id: Option<Uuid>,
    user_id: Uuid,
) -> ApiResult<DomainAccess> {
    let Some(did) = domain_id else {
        return Ok(DomainAccess {
            domain_role: None,
            archived: false,
        });
    };
    let Some(d) = domains::get(&state.pool, kb_id, did).await? else {
        return Err(AppError::NotFound.into());
    };
    let role = domains::domain_role(&state.pool, kb_id, did, user_id).await?;
    Ok(DomainAccess {
        domain_role: role,
        archived: d.archived_at.is_some(),
    })
}

async fn audit_log(
    state: &AppState,
    kb_id: Uuid,
    caller: &SessionOrToken,
    action: &str,
    target_kind: &str,
    target_id: Option<Uuid>,
    detail: Value,
) {
    let _ = audit::record(
        &state.pool,
        Some(kb_id),
        caller.user.id,
        action,
        target_kind,
        target_id,
        audit::via_token(detail, caller.token_id()),
    )
    .await;
}

// ─────────────────────────────────────────────────────────────────────────────
// Domain CRUD / 归档
// ─────────────────────────────────────────────────────────────────────────────

#[derive(Deserialize)]
pub struct DomainListQuery {
    #[serde(default)]
    pub include_archived: bool,
}

pub async fn list_domains(
    State(state): State<AppState>,
    caller: SessionOrToken,
    Path(kb_id): Path<Uuid>,
    Query(q): Query<DomainListQuery>,
) -> ApiResult<Json<Value>> {
    domain_reader(&state, &caller, kb_id).await?;
    let items = domains::list(&state.pool, kb_id, q.include_archived).await?;
    Ok(Json(json!(items)))
}

#[derive(Deserialize)]
pub struct CreateDomainReq {
    pub name: String,
    #[serde(default)]
    pub slug: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub color: Option<String>,
}

pub async fn create_domain(
    State(state): State<AppState>,
    caller: SessionOrToken,
    Path(kb_id): Path<Uuid>,
    Json(req): Json<CreateDomainReq>,
) -> ApiResult<Json<Value>> {
    let _ = domain_writer(&state, &caller, kb_id).await?;
    utopia_store::access::require_kb(&state.pool, &caller.user, kb_id, Role::Admin).await?;
    let d = domains::create_domain(
        &state.pool,
        kb_id,
        &req.name,
        req.slug.as_deref(),
        req.description.as_deref(),
        req.color.as_deref(),
        caller.user.id,
    )
    .await?;
    audit_log(
        &state,
        kb_id,
        &caller,
        "domain.created",
        "ontology_domain",
        Some(d.id),
        json!({ "name": d.name, "slug": d.slug }),
    )
    .await;
    Ok(Json(json!(d)))
}

pub async fn get_domain(
    State(state): State<AppState>,
    caller: SessionOrToken,
    Path((kb_id, domain_id)): Path<(Uuid, Uuid)>,
) -> ApiResult<Json<Value>> {
    let (_, kb_role) = domain_reader(&state, &caller, kb_id).await?;
    let Some(d) = domains::get(&state.pool, kb_id, domain_id).await? else {
        return Err(AppError::NotFound.into());
    };
    let rules = domains::list_rules(&state.pool, kb_id, Some(domain_id)).await?;
    let members = domains::list_members(&state.pool, kb_id, domain_id).await?;
    let my_domain_role = domains::domain_role(&state.pool, kb_id, domain_id, caller.user.id).await?;
    let can_publish = domains::can_publish_page(kb_role, my_domain_role.as_deref(), d.archived_at.is_some());
    Ok(Json(json!({
        "domain": d,
        "rules": rules,
        "members": members,
        "my_role": my_domain_role,
        "can_publish_pages": can_publish,
    })))
}

#[derive(Deserialize)]
pub struct UpdateDomainReq {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub slug: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub color: Option<String>,
}

pub async fn update_domain(
    State(state): State<AppState>,
    caller: SessionOrToken,
    Path((kb_id, domain_id)): Path<(Uuid, Uuid)>,
    Json(req): Json<UpdateDomainReq>,
) -> ApiResult<Json<Value>> {
    let _ = domain_writer(&state, &caller, kb_id).await?;
    utopia_store::access::require_kb(&state.pool, &caller.user, kb_id, Role::Admin).await?;
    let d = domains::update_domain(
        &state.pool,
        kb_id,
        domain_id,
        req.name.as_deref(),
        req.slug.as_deref(),
        req.description.as_deref(),
        req.color.as_deref(),
    )
    .await?
    .ok_or(AppError::NotFound)?;
    audit_log(
        &state,
        kb_id,
        &caller,
        "domain.updated",
        "ontology_domain",
        Some(d.id),
        json!({ "name": d.name, "slug": d.slug }),
    )
    .await;
    Ok(Json(json!(d)))
}

pub async fn archive_domain(
    State(state): State<AppState>,
    caller: SessionOrToken,
    Path((kb_id, domain_id)): Path<(Uuid, Uuid)>,
) -> ApiResult<Json<Value>> {
    let _ = domain_writer(&state, &caller, kb_id).await?;
    utopia_store::access::require_kb(&state.pool, &caller.user, kb_id, Role::Admin).await?;
    let d = domains::archive(&state.pool, kb_id, domain_id)
        .await?
        .ok_or(AppError::NotFound)?;
    audit_log(
        &state,
        kb_id,
        &caller,
        "domain.archived",
        "ontology_domain",
        Some(d.id),
        json!({ "slug": d.slug }),
    )
    .await;
    Ok(Json(json!(d)))
}

pub async fn unarchive_domain(
    State(state): State<AppState>,
    caller: SessionOrToken,
    Path((kb_id, domain_id)): Path<(Uuid, Uuid)>,
) -> ApiResult<Json<Value>> {
    let _ = domain_writer(&state, &caller, kb_id).await?;
    utopia_store::access::require_kb(&state.pool, &caller.user, kb_id, Role::Admin).await?;
    let d = domains::unarchive(&state.pool, kb_id, domain_id)
        .await?
        .ok_or(AppError::NotFound)?;
    audit_log(
        &state,
        kb_id,
        &caller,
        "domain.unarchived",
        "ontology_domain",
        Some(d.id),
        json!({ "slug": d.slug }),
    )
    .await;
    Ok(Json(json!(d)))
}

// ─────────────────────────────────────────────────────────────────────────────
// 规则 / 成员 / 对象归属 / 重归
// ─────────────────────────────────────────────────────────────────────────────

pub async fn list_rules(
    State(state): State<AppState>,
    caller: SessionOrToken,
    Path((kb_id, domain_id)): Path<(Uuid, Uuid)>,
) -> ApiResult<Json<Value>> {
    domain_reader(&state, &caller, kb_id).await?;
    if domains::get(&state.pool, kb_id, domain_id).await?.is_none() {
        return Err(AppError::NotFound.into());
    }
    let rules = domains::list_rules(&state.pool, kb_id, Some(domain_id)).await?;
    Ok(Json(json!(rules)))
}

#[derive(Deserialize)]
pub struct AddRuleReq {
    pub match_kind: String,
    pub match_value: String,
    #[serde(default = "default_priority")]
    pub priority: i32,
}

fn default_priority() -> i32 {
    100
}

pub async fn add_rule(
    State(state): State<AppState>,
    caller: SessionOrToken,
    Path((kb_id, domain_id)): Path<(Uuid, Uuid)>,
    Json(req): Json<AddRuleReq>,
) -> ApiResult<Json<Value>> {
    let _ = domain_writer(&state, &caller, kb_id).await?;
    utopia_store::access::require_kb(&state.pool, &caller.user, kb_id, Role::Editor).await?;
    let rule = domains::add_rule(
        &state.pool,
        kb_id,
        domain_id,
        &req.match_kind,
        &req.match_value,
        req.priority,
    )
    .await?;
    audit_log(
        &state,
        kb_id,
        &caller,
        "domain.rule_added",
        "ontology_domain_rule",
        Some(rule.id),
        json!({ "domain_id": domain_id, "match_kind": rule.match_kind, "match_value": rule.match_value }),
    )
    .await;
    Ok(Json(json!(rule)))
}

pub async fn delete_rule(
    State(state): State<AppState>,
    caller: SessionOrToken,
    Path((kb_id, domain_id, rule_id)): Path<(Uuid, Uuid, Uuid)>,
) -> ApiResult<Json<Value>> {
    let _ = domain_writer(&state, &caller, kb_id).await?;
    utopia_store::access::require_kb(&state.pool, &caller.user, kb_id, Role::Editor).await?;
    let ok = domains::delete_rule(&state.pool, kb_id, Some(domain_id), rule_id).await?;
    if !ok {
        return Err(AppError::NotFound.into());
    }
    audit_log(
        &state,
        kb_id,
        &caller,
        "domain.rule_removed",
        "ontology_domain_rule",
        Some(rule_id),
        json!({ "domain_id": domain_id }),
    )
    .await;
    Ok(Json(json!({ "ok": true })))
}

pub async fn list_members(
    State(state): State<AppState>,
    caller: SessionOrToken,
    Path((kb_id, domain_id)): Path<(Uuid, Uuid)>,
) -> ApiResult<Json<Value>> {
    domain_reader(&state, &caller, kb_id).await?;
    if domains::get(&state.pool, kb_id, domain_id).await?.is_none() {
        return Err(AppError::NotFound.into());
    }
    let members = domains::list_members(&state.pool, kb_id, domain_id).await?;
    Ok(Json(json!(members)))
}

#[derive(Deserialize)]
pub struct SetMemberReq {
    pub role: String,
}

pub async fn set_member(
    State(state): State<AppState>,
    caller: SessionOrToken,
    Path((kb_id, domain_id, user_id)): Path<(Uuid, Uuid, Uuid)>,
    Json(req): Json<SetMemberReq>,
) -> ApiResult<Json<Value>> {
    let _ = domain_writer(&state, &caller, kb_id).await?;
    utopia_store::access::require_kb(&state.pool, &caller.user, kb_id, Role::Admin).await?;
    if domains::get(&state.pool, kb_id, domain_id).await?.is_none() {
        return Err(AppError::NotFound.into());
    }
    let user_exists: Option<(Uuid,)> =
        sqlx::query_as("SELECT id FROM users WHERE id = ? AND deactivated_at IS NULL")
            .bind(user_id)
            .fetch_optional(&state.pool)
            .await?;
    if user_exists.is_none() {
        return Err(AppError::NotFound.into());
    }
    let m = domains::upsert_member(&state.pool, kb_id, domain_id, user_id, &req.role, caller.user.id)
        .await?;
    audit_log(
        &state,
        kb_id,
        &caller,
        "domain.member_set",
        "ontology_domain",
        Some(domain_id),
        json!({ "user_id": user_id, "role": m.role }),
    )
    .await;
    Ok(Json(json!(m)))
}

pub async fn remove_member(
    State(state): State<AppState>,
    caller: SessionOrToken,
    Path((kb_id, domain_id, user_id)): Path<(Uuid, Uuid, Uuid)>,
) -> ApiResult<Json<Value>> {
    let _ = domain_writer(&state, &caller, kb_id).await?;
    utopia_store::access::require_kb(&state.pool, &caller.user, kb_id, Role::Admin).await?;
    let ok = domains::remove_member(&state.pool, kb_id, domain_id, user_id).await?;
    if !ok {
        return Err(AppError::NotFound.into());
    }
    audit_log(
        &state,
        kb_id,
        &caller,
        "domain.member_removed",
        "ontology_domain",
        Some(domain_id),
        json!({ "user_id": user_id }),
    )
    .await;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
pub struct ObjectListQuery {
    #[serde(default)]
    pub target_kind: Option<String>,
}

pub async fn list_domain_objects(
    State(state): State<AppState>,
    caller: SessionOrToken,
    Path((kb_id, domain_id)): Path<(Uuid, Uuid)>,
    Query(q): Query<ObjectListQuery>,
) -> ApiResult<Json<Vec<DomainObjectAssignment>>> {
    domain_reader(&state, &caller, kb_id).await?;
    if domains::get(&state.pool, kb_id, domain_id).await?.is_none() {
        return Err(AppError::NotFound.into());
    }
    Ok(Json(
        domains::list_objects(&state.pool, kb_id, Some(domain_id), q.target_kind.as_deref()).await?,
    ))
}

#[derive(Deserialize)]
pub struct UpsertObjectReq {
    pub target_kind: String,
    pub target_key: String,
    pub domain_id: Option<Uuid>,
    #[serde(default)]
    pub tags: Option<Value>,
}

pub async fn upsert_object_assignment(
    State(state): State<AppState>,
    caller: SessionOrToken,
    Path(kb_id): Path<Uuid>,
    Json(req): Json<UpsertObjectReq>,
) -> ApiResult<Json<Value>> {
    let _ = domain_writer(&state, &caller, kb_id).await?;
    utopia_store::access::require_kb(&state.pool, &caller.user, kb_id, Role::Editor).await?;
    let row = domains::upsert_object_assignment(
        &state.pool,
        kb_id,
        &req.target_kind,
        &req.target_key,
        req.domain_id,
        req.tags.as_ref(),
        caller.user.id,
    )
    .await?;
    audit_log(
        &state,
        kb_id,
        &caller,
        "domain.object_assigned",
        "ontology_domain_object",
        None,
        json!({
            "target_kind": row.target_kind,
            "target_key": row.target_key,
            "domain_id": row.domain_id,
        }),
    )
    .await;
    Ok(Json(json!(row)))
}

pub async fn reconcile(
    State(state): State<AppState>,
    caller: SessionOrToken,
    Path(kb_id): Path<Uuid>,
) -> ApiResult<Json<Value>> {
    let _ = domain_writer(&state, &caller, kb_id).await?;
    utopia_store::access::require_kb(&state.pool, &caller.user, kb_id, Role::Editor).await?;
    let summary = domains::reconcile_kb(&state.pool, kb_id).await?;
    audit_log(
        &state,
        kb_id,
        &caller,
        "domain.reconciled",
        "knowledge_base",
        Some(kb_id),
        serde_json::to_value(summary).unwrap_or_default(),
    )
    .await;
    Ok(Json(json!({
        "snippets": summary.snippets,
        "elements": summary.elements,
        "tables": summary.tables,
        "schemas": summary.schemas,
    })))
}

// ─────────────────────────────────────────────────────────────────────────────
// 域过滤检索（复用既有混合检索，不建独立索引）
// ─────────────────────────────────────────────────────────────────────────────

#[derive(Deserialize)]
pub struct DomainSearchReq {
    pub query: String,
    #[serde(default = "default_top_k")]
    pub top_k: usize,
}

fn default_top_k() -> usize {
    10
}

pub async fn search_in_domain(
    State(state): State<AppState>,
    caller: SessionOrToken,
    Path((kb_id, domain_id)): Path<(Uuid, Uuid)>,
    Json(req): Json<DomainSearchReq>,
) -> ApiResult<Json<Value>> {
    let (kb, _) = domain_reader(&state, &caller, kb_id).await?;
    if domains::get(&state.pool, kb_id, domain_id).await?.is_none() {
        return Err(AppError::NotFound.into());
    }
    let top_k = req.top_k.clamp(1, 50);
    let hits = retrieval::hybrid_in_domain(
        &state,
        kb_id,
        kb.workspace_id,
        req.query.trim(),
        domain_id,
        top_k,
        None,
    )
    .await?;
    Ok(Json(json!(hits)))
}

// ─────────────────────────────────────────────────────────────────────────────
// Ontology Pages（Cut 1.3）
// ─────────────────────────────────────────────────────────────────────────────

#[derive(Deserialize)]
pub struct PageListQuery {
    #[serde(default)]
    pub domain_id: Option<Uuid>,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub include_deleted: bool,
}

/// 评审视角（看得到工作稿）：网页会话的 KB Editor 及以上，或该页所属未归档域的 curator
/// ——域 curator 要发布就得先看得见草稿。PAT（Agent 身份）与 Viewer 只看得到已发布版与自己的草稿。
async fn page_full_view(
    state: &AppState,
    caller: &SessionOrToken,
    kb_id: Uuid,
    page: &OntologyPageRow,
    kb_role: Role,
) -> bool {
    if caller.pat.is_some() {
        return false;
    }
    if kb_role >= Role::Editor {
        return true;
    }
    let Some(did) = page.domain_id else {
        return false;
    };
    let Ok(Some(d)) = domains::get(&state.pool, kb_id, did).await else {
        return false;
    };
    if d.archived_at.is_some() {
        return false;
    }
    matches!(
        domains::domain_role(&state.pool, kb_id, did, caller.user.id).await,
        Ok(Some(r)) if r == "curator"
    )
}

pub async fn list_pages(
    State(state): State<AppState>,
    caller: SessionOrToken,
    Path(kb_id): Path<Uuid>,
    Query(q): Query<PageListQuery>,
) -> ApiResult<Json<Value>> {
    let (_, role) = domain_reader(&state, &caller, kb_id).await?;
    // 读可见性：评审视角看得到全部工作稿；Viewer 与 Agent 令牌只看得到已发布版与自己的草稿
    // ——过滤参数不能用来越权看草稿，已软删的页面也只有评审视角能看
    let reviewer = caller.pat.is_none() && role >= Role::Editor;
    let rows = pages::list_pages(
        &state.pool,
        kb_id,
        q.domain_id,
        q.status.as_deref(),
        q.include_deleted && reviewer,
    )
    .await?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let is_owner = row.created_by == Some(caller.user.id);
        let full = page_full_view(&state, &caller, kb_id, &row, role).await;
        if let Some(view) =
            pages_service::visible_page_view(&state.pool, kb_id, &row, is_owner, full).await
        {
            out.push(view.page);
        }
    }
    Ok(Json(json!(out)))
}

#[derive(Deserialize)]
pub struct PageLinkInput {
    pub target_kind: String,
    pub target_id: Uuid,
}

#[derive(Deserialize)]
pub struct CreatePageReq {
    pub title: String,
    #[serde(default)]
    pub slug: Option<String>,
    #[serde(default)]
    pub summary: Option<String>,
    #[serde(default)]
    pub body: String,
    #[serde(default)]
    pub domain_id: Option<Uuid>,
    #[serde(default)]
    pub links: Vec<PageLinkInput>,
}

/// 草稿创建/编辑守卫：KB Viewer 准入之后，需 KB Editor 及以上。
async fn require_draft_editor(
    state: &AppState,
    caller: &SessionOrToken,
    kb_id: Uuid,
    domain_id: Option<Uuid>,
) -> ApiResult<(Role, DomainAccess)> {
    let (_, kb_role) = domain_writer(state, caller, kb_id).await?;
    let access = domain_access(state, kb_id, domain_id, caller.user.id).await?;
    if !domains::can_create_draft(kb_role, access.domain_role.as_deref(), access.archived) {
        return Err(AppError::Forbidden.into());
    }
    Ok((kb_role, access))
}

/// 针对已存在页面的草稿守卫（0077 §5.2 / ADR 0076 §2）：
/// 先过 KB Editor 与令牌 scope 守卫；Agent（PAT） additionally 只能改自己创建的草稿，
/// 不能碰已发布页面或人/他人创建的草稿。
async fn require_page_draft_editor(
    state: &AppState,
    caller: &SessionOrToken,
    kb_id: Uuid,
    page: &OntologyPageRow,
) -> ApiResult<()> {
    require_draft_editor(state, caller, kb_id, page.domain_id).await?;
    if caller.pat.is_some()
        && (page.status != "draft"
            || page.created_via != "agent"
            || page.created_by != Some(caller.user.id))
    {
        return Err(AppError::Forbidden.into());
    }
    Ok(())
}

pub async fn create_page(
    State(state): State<AppState>,
    caller: SessionOrToken,
    Path(kb_id): Path<Uuid>,
    Json(req): Json<CreatePageReq>,
) -> ApiResult<Json<Value>> {
    let _ = require_draft_editor(&state, &caller, kb_id, req.domain_id).await?;
    let pairs: Vec<(String, Uuid)> = req
        .links
        .into_iter()
        .map(|l| (l.target_kind, l.target_id))
        .collect();
    pages::validate_links(&state.pool, kb_id, &pairs).await?;
    let via = if caller.pat.is_some() { "agent" } else { "person" };
    let page = pages::create_page(
        &state.pool,
        kb_id,
        req.domain_id,
        &req.title,
        req.slug.as_deref(),
        req.summary.as_deref(),
        &req.body,
        caller.user.id,
        via,
        caller.token_id(),
    )
    .await?;
    let links = if pairs.is_empty() {
        Vec::new()
    } else {
        pages::replace_links(&state.pool, kb_id, page.id, &pairs).await?
    };
    audit_log(
        &state,
        kb_id,
        &caller,
        "domain_page.created",
        "ontology_page",
        Some(page.id),
        json!({ "title": page.title, "slug": page.slug, "domain_id": page.domain_id, "via": via }),
    )
    .await;
    Ok(Json(json!({ "page": page, "links": links })))
}

pub async fn get_page(
    State(state): State<AppState>,
    caller: SessionOrToken,
    Path((kb_id, page_id)): Path<(Uuid, Uuid)>,
) -> ApiResult<Json<Value>> {
    let (_, role) = domain_reader(&state, &caller, kb_id).await?;
    let page = pages::get_live(&state.pool, kb_id, page_id)
        .await?
        .ok_or(AppError::NotFound)?;
    // 看不见的草稿一律按「不存在」答，不泄露它存在过
    let full = page_full_view(&state, &caller, kb_id, &page, role).await;
    let is_owner = page.created_by == Some(caller.user.id);
    let view = pages_service::visible_page_view(&state.pool, kb_id, &page, is_owner, full)
        .await
        .ok_or(AppError::NotFound)?;
    let links = pages::list_links(&state.pool, kb_id, page_id).await?;
    Ok(Json(json!({ "page": view.page, "links": links })))
}

#[derive(Deserialize)]
pub struct UpdatePageReq {
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub summary: Option<String>,
    #[serde(default)]
    pub body: Option<String>,
    /// 不传 = 不变；传 null = 移出域；传 uuid = 换到指定域
    #[serde(default, deserialize_with = "double_option")]
    pub domain_id: Option<Option<Uuid>>,
}

fn double_option<'de, D, T>(d: D) -> Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::Deserialize<'de>,
{
    Ok(Some(Option::deserialize(d)?))
}

pub async fn update_page(
    State(state): State<AppState>,
    caller: SessionOrToken,
    Path((kb_id, page_id)): Path<(Uuid, Uuid)>,
    Json(req): Json<UpdatePageReq>,
) -> ApiResult<Json<Value>> {
    let existing = pages::get_live(&state.pool, kb_id, page_id)
        .await?
        .ok_or(AppError::NotFound)?;
    // 换域时，对目标域也要有 curator / Editor 权限，避免 curator 把页面挪出或塞进别人域
    let target_domain = req.domain_id.flatten().or(existing.domain_id);
    require_page_draft_editor(&state, &caller, kb_id, &existing).await?;
    if target_domain != existing.domain_id {
        let _ = require_draft_editor(&state, &caller, kb_id, target_domain).await?;
    }
    let page = pages::update_page(
        &state.pool,
        kb_id,
        page_id,
        req.title.as_deref(),
        req.summary.as_deref(),
        req.body.as_deref(),
        req.domain_id,
        caller.user.id,
    )
    .await?
    .ok_or(AppError::NotFound)?;
    audit_log(
        &state,
        kb_id,
        &caller,
        "domain_page.updated",
        "ontology_page",
        Some(page.id),
        json!({ "status": page.status, "domain_id": page.domain_id }),
    )
    .await;
    Ok(Json(json!(page)))
}

pub async fn put_page_links(
    State(state): State<AppState>,
    caller: SessionOrToken,
    Path((kb_id, page_id)): Path<(Uuid, Uuid)>,
    Json(req): Json<Vec<PageLinkInput>>,
) -> ApiResult<Json<Value>> {
    let existing = pages::get_live(&state.pool, kb_id, page_id)
        .await?
        .ok_or(AppError::NotFound)?;
    require_page_draft_editor(&state, &caller, kb_id, &existing).await?;
    let pairs: Vec<(String, Uuid)> = req
        .into_iter()
        .map(|l| (l.target_kind, l.target_id))
        .collect();
    let links = pages::replace_links(&state.pool, kb_id, page_id, &pairs).await?;
    audit_log(
        &state,
        kb_id,
        &caller,
        "domain_page.links_updated",
        "ontology_page",
        Some(page_id),
        json!({ "count": links.len() }),
    )
    .await;
    Ok(Json(json!(links)))
}

pub async fn add_page_link(
    State(state): State<AppState>,
    caller: SessionOrToken,
    Path((kb_id, page_id)): Path<(Uuid, Uuid)>,
    Json(req): Json<PageLinkInput>,
) -> ApiResult<Json<Value>> {
    let existing = pages::get_live(&state.pool, kb_id, page_id)
        .await?
        .ok_or(AppError::NotFound)?;
    require_page_draft_editor(&state, &caller, kb_id, &existing).await?;
    let link = pages::add_link(
        &state.pool,
        kb_id,
        page_id,
        &req.target_kind,
        req.target_id,
    )
    .await?;
    audit_log(
        &state,
        kb_id,
        &caller,
        "domain_page.links_updated",
        "ontology_page",
        Some(page_id),
        json!({ "target_kind": req.target_kind, "target_id": req.target_id, "op": "add" }),
    )
    .await;
    Ok(Json(json!(link)))
}

pub async fn delete_page_link(
    State(state): State<AppState>,
    caller: SessionOrToken,
    Path((kb_id, page_id, target_kind, target_id)): Path<(Uuid, Uuid, String, Uuid)>,
) -> ApiResult<Json<Value>> {
    let existing = pages::get_live(&state.pool, kb_id, page_id)
        .await?
        .ok_or(AppError::NotFound)?;
    require_page_draft_editor(&state, &caller, kb_id, &existing).await?;
    let ok = pages::remove_link(&state.pool, kb_id, page_id, &target_kind, target_id).await?;
    if !ok {
        return Err(AppError::NotFound.into());
    }
    audit_log(
        &state,
        kb_id,
        &caller,
        "domain_page.links_updated",
        "ontology_page",
        Some(page_id),
        json!({ "target_kind": target_kind, "target_id": target_id, "op": "remove" }),
    )
    .await;
    Ok(Json(json!({ "ok": true })))
}

async fn require_page_publisher(
    state: &AppState,
    caller: &SessionOrToken,
    kb_id: Uuid,
    page: &OntologyPageRow,
) -> ApiResult<DomainAccess> {
    let (_, kb_role) = domain_writer(state, caller, kb_id).await?;
    // ADR 0076 §2：发布/下线/软删是人的动作，PAT（Agent 身份）即使 scope=write 也不可审批。
    if caller.pat.is_some() {
        return Err(AppError::Forbidden.into());
    }
    let access = domain_access(state, kb_id, page.domain_id, caller.user.id).await?;
    if !domains::can_publish_page(kb_role, access.domain_role.as_deref(), access.archived) {
        return Err(AppError::Forbidden.into());
    }
    Ok(access)
}

pub async fn publish_page(
    State(state): State<AppState>,
    caller: SessionOrToken,
    Path((kb_id, page_id)): Path<(Uuid, Uuid)>,
) -> ApiResult<Json<Value>> {
    let page = pages::get_live(&state.pool, kb_id, page_id)
        .await?
        .ok_or(AppError::NotFound)?;
    if let Err(e) = require_page_publisher(&state, &caller, kb_id, &page).await {
        audit_log(
            &state,
            kb_id,
            &caller,
            "domain_page.publish_forbidden",
            "ontology_page",
            Some(page.id),
            json!({ "domain_id": page.domain_id, "status": page.status, "reason": "requires domain curator or kb admin/owner" }),
        )
        .await;
        return Err(e);
    }
    let updated = pages_service::publish_page(&state, kb_id, &page, caller.user.id).await?;
    audit_log(
        &state,
        kb_id,
        &caller,
        "domain_page.published",
        "ontology_page",
        Some(updated.id),
        json!({ "domain_id": updated.domain_id, "slug": updated.slug }),
    )
    .await;
    Ok(Json(json!(updated)))
}

pub async fn unpublish_page(
    State(state): State<AppState>,
    caller: SessionOrToken,
    Path((kb_id, page_id)): Path<(Uuid, Uuid)>,
) -> ApiResult<Json<Value>> {
    let page = pages::get_live(&state.pool, kb_id, page_id)
        .await?
        .ok_or(AppError::NotFound)?;
    if let Err(e) = require_page_publisher(&state, &caller, kb_id, &page).await {
        audit_log(
            &state,
            kb_id,
            &caller,
            "domain_page.unpublish_forbidden",
            "ontology_page",
            Some(page.id),
            json!({ "domain_id": page.domain_id, "status": page.status, "reason": "requires domain curator or kb admin/owner" }),
        )
        .await;
        return Err(e);
    }
    pages_service::withdraw_page(&state, kb_id, page.id, caller.user.id).await?;
    let updated = pages::unpublish(&state.pool, kb_id, page_id, caller.user.id)
        .await?
        .ok_or(AppError::NotFound)?;
    audit_log(
        &state,
        kb_id,
        &caller,
        "domain_page.unpublished",
        "ontology_page",
        Some(updated.id),
        json!({ "domain_id": updated.domain_id }),
    )
    .await;
    Ok(Json(json!(updated)))
}

pub async fn delete_page(
    State(state): State<AppState>,
    caller: SessionOrToken,
    Path((kb_id, page_id)): Path<(Uuid, Uuid)>,
) -> ApiResult<Json<Value>> {
    let page = pages::get_live(&state.pool, kb_id, page_id)
        .await?
        .ok_or(AppError::NotFound)?;
    if let Err(e) = require_page_publisher(&state, &caller, kb_id, &page).await {
        audit_log(
            &state,
            kb_id,
            &caller,
            "domain_page.delete_forbidden",
            "ontology_page",
            Some(page.id),
            json!({ "domain_id": page.domain_id, "status": page.status, "reason": "requires domain curator or kb admin/owner" }),
        )
        .await;
        return Err(e);
    }
    pages_service::withdraw_page(&state, kb_id, page.id, caller.user.id).await?;
    pages::soft_delete(&state.pool, kb_id, page_id, caller.user.id).await?;
    audit_log(
        &state,
        kb_id,
        &caller,
        "domain_page.deleted",
        "ontology_page",
        Some(page.id),
        json!({ "domain_id": page.domain_id }),
    )
    .await;
    Ok(Json(json!({ "ok": true })))
}

// ─────────────────────────────────────────────────────────────────────────────
// 提案复核守卫（供 decide_proposal / adopt 复用）
// ─────────────────────────────────────────────────────────────────────────────

/// 返回 `Some(domain_id)` 表示本次复核走的是「未归档本域 curator 附加权限」；
/// 返回 `None` 表示走的是常规 KB Editor 及以上权限。
/// KB 角色守卫始终先执行；域权限判定失败一律 403（不暴露提案内容）。
pub(crate) async fn require_proposal_reviewer(
    state: &AppState,
    caller: &SessionOrToken,
    kb_id: Uuid,
    section: &str,
    key: &str,
) -> ApiResult<Option<Uuid>> {
    let (_, kb_role) = domain_reader(state, caller, kb_id).await?;
    caller.require_write(Some(kb_id))?;
    // ADR 0076 §2：采纳/拒绝提案是人的动作，令牌不能代人审批（0014 决定 6 默认写操作仅会话）。
    if caller.pat.is_some() {
        return Err(AppError::Forbidden.into());
    }
    if kb_role >= Role::Editor {
        return Ok(None);
    }
    let proposal = utopia_store::ontology::open_proposal(&state.pool, kb_id, section, key)
        .await?
        .ok_or(AppError::NotFound)?;
    let Some(did) = domains::proposal_domain(
        &state.pool,
        kb_id,
        &proposal.section,
        &proposal.key,
        &proposal.payload,
    )
    .await?
    else {
        return Err(AppError::Forbidden.into());
    };
    let access = domain_access(state, kb_id, Some(did), caller.user.id).await?;
    if !domains::can_review_proposal(kb_role, access.domain_role.as_deref(), access.archived) {
        return Err(AppError::Forbidden.into());
    }
    Ok(Some(did))
}