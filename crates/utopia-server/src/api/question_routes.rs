//! 能力问题（0061 决定 1）与本体代理（决定 2、3）的接口。
//! 看 = viewer；改 = editor：问题是本体的验收标准，提案采纳直接改本体。

use axum::extract::{Path, State};
use axum::Json;
use serde::Deserialize;
use serde_json::json;
use utopia_core::models::Role;
use utopia_core::AppError;
use utopia_store::competency_questions as questions;
use uuid::Uuid;

use crate::auth::AuthUser;
use crate::error::ApiResult;
use crate::ontology_agent;
use crate::state::AppState;

pub async fn list(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Path(kb_id): Path<Uuid>,
) -> ApiResult<Json<Vec<questions::Question>>> {
    utopia_store::access::require_kb(&state.pool, &user, kb_id, Role::Viewer).await?;
    Ok(Json(questions::list(&state.pool, kb_id).await?))
}

#[derive(Deserialize)]
pub struct CreateQuestionReq {
    pub question: String,
    #[serde(default)]
    pub expected_answer: Option<String>,
    #[serde(default)]
    pub needs: Option<serde_json::Value>,
}

/// 人提的问题一落地就是 accepted：它就是人对这个库的要求
pub async fn create(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Path(kb_id): Path<Uuid>,
    Json(req): Json<CreateQuestionReq>,
) -> ApiResult<Json<serde_json::Value>> {
    utopia_store::access::require_kb(&state.pool, &user, kb_id, Role::Editor).await?;
    let text = req.question.trim();
    if text.is_empty() {
        return Err(AppError::invalid("question_required", "question is required").into());
    }
    let id = questions::create(
        &state.pool,
        kb_id,
        questions::NewQuestion {
            question: text,
            expected_answer: req
                .expected_answer
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty()),
            needs: req.needs.as_ref(),
            origin: "person",
            status: "accepted",
            created_by: Some(user.id),
        },
    )
    .await?;
    let _ = utopia_store::audit::record(
        &state.pool,
        Some(kb_id),
        user.id,
        "competency_question.created",
        "competency_question",
        Some(id),
        json!({ "question": text }),
    )
    .await;
    Ok(Json(json!({ "id": id })))
}

#[derive(Deserialize)]
pub struct UpdateQuestionReq {
    #[serde(default)]
    pub question: Option<String>,
    /// 空串 = 清掉
    #[serde(default)]
    pub expected_answer: Option<String>,
    #[serde(default)]
    pub needs: Option<serde_json::Value>,
    /// accepted | rejected | retired
    #[serde(default)]
    pub status: Option<String>,
}

pub async fn update(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Path((kb_id, qid)): Path<(Uuid, Uuid)>,
    Json(req): Json<UpdateQuestionReq>,
) -> ApiResult<Json<serde_json::Value>> {
    utopia_store::access::require_kb(&state.pool, &user, kb_id, Role::Editor).await?;
    if let Some(q) = req.question.as_deref() {
        if q.trim().is_empty() {
            return Err(AppError::invalid("question_required", "question is required").into());
        }
    }
    if req.question.is_some() || req.expected_answer.is_some() || req.needs.is_some() {
        questions::update(
            &state.pool,
            kb_id,
            qid,
            req.question.as_deref().map(str::trim),
            req.expected_answer.as_deref().map(str::trim),
            req.needs.as_ref(),
        )
        .await?;
    }
    if let Some(status) = req.status.as_deref() {
        questions::set_status(&state.pool, kb_id, qid, status).await?;
    }
    Ok(Json(json!({ "ok": true })))
}

pub async fn delete(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Path((kb_id, qid)): Path<(Uuid, Uuid)>,
) -> ApiResult<Json<serde_json::Value>> {
    utopia_store::access::require_kb(&state.pool, &user, kb_id, Role::Editor).await?;
    questions::delete(&state.pool, kb_id, qid).await?;
    Ok(Json(json!({ "ok": true })))
}

/// 让代理给这个库提问题：排一份任务。结果是 status = proposed 的问题，人接受了才算
pub async fn propose_questions(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Path(kb_id): Path<Uuid>,
) -> ApiResult<Json<serde_json::Value>> {
    utopia_store::access::require_kb(&state.pool, &user, kb_id, Role::Editor).await?;
    let queued = utopia_store::jobs::enqueue_unless_queued(
        &state.pool,
        "propose_questions",
        json!({ "kb_id": kb_id }),
    )
    .await?;
    Ok(Json(json!({ "queued": queued.is_some() })))
}

#[derive(Deserialize)]
pub struct QuestionResultReq {
    pub answered: bool,
    /// 拿到的回答（截断存）
    #[serde(default)]
    pub answer: Option<String>,
    /// expected | shape：按期望答案判的，还是只查了它需要的形状
    #[serde(default)]
    pub judged_by: Option<String>,
    /// graph | text | both | none：回答从哪里来的（图谱工具拿到过事实，还是只读了正文）
    #[serde(default)]
    pub via: Option<String>,
    #[serde(default)]
    pub detail: Option<serde_json::Value>,
}

/// 一条问题问过了（决定 5）。问的是 competency bench，它按人在 chat 里问的方式问；
/// 服务端只记结果，不自己问——chat 还没有一个进程内的入口
pub async fn record_result(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Path((kb_id, qid)): Path<(Uuid, Uuid)>,
    Json(req): Json<QuestionResultReq>,
) -> ApiResult<Json<serde_json::Value>> {
    utopia_store::access::require_kb(&state.pool, &user, kb_id, Role::Editor).await?;
    let answer: Option<String> = req.answer.map(|a| a.chars().take(4000).collect());
    let via = req
        .via
        .as_deref()
        .filter(|v| matches!(*v, "graph" | "text" | "both" | "none"))
        .unwrap_or("none");
    let result = json!({
        "answered": req.answered,
        "answer": answer,
        "judged_by": req.judged_by.unwrap_or_else(|| "expected".into()),
        "via": via,
        "detail": req.detail,
    });
    if !questions::record_result(&state.pool, kb_id, qid, &result).await? {
        return Err(AppError::NotFound.into());
    }
    Ok(Json(json!({ "ok": true })))
}

/// 两个数（决定 5）：问题答对了几条；代理的提案人改过或拒掉的占几成。另带文档说了、
/// 本体还放不下的类别词与短语形状各有多少，工作台靠它说本体还缺什么
pub async fn report(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Path(kb_id): Path<Uuid>,
) -> ApiResult<Json<serde_json::Value>> {
    utopia_store::access::require_kb(&state.pool, &user, kb_id, Role::Viewer).await?;
    let q = questions::report(&state.pool, kb_id).await?;
    let p = utopia_store::ontology::agent_proposal_report(&state.pool, kb_id).await?;
    let uncovered = utopia_store::ontology::uncovered(&state.pool, kb_id).await?;
    // schema 感知覆盖（0076 cut 4）：认下的问题逐条点名还缺哪些类/属性键。
    // 缺的分两档：本体真没有（missing）与有开着的提案等采纳（pending）——
    // 后者正是评审工作台该先点的那几条
    let accepted = questions::accepted(&state.pool, kb_id).await?;
    let mut have: std::collections::HashSet<String> =
        utopia_store::graph::entity_types(&state.pool, kb_id)
            .await?
            .into_iter()
            .map(|t| t.key)
            .collect();
    have.extend(
        utopia_store::ontology::relation_type_views(&state.pool, kb_id)
            .await?
            .into_iter()
            .map(|r| r.key),
    );
    // 字面值属性也存在 relation_types（kind=attribute）：视图只列关系，键要另收，
    // 不然已有的属性会被报成「缺」
    have.extend(
        sqlx::query_scalar::<_, String>(
            "SELECT key FROM relation_types WHERE kb_id=$1 AND kind='attribute'",
        )
        .bind(kb_id)
        .fetch_all(&state.pool)
        .await?,
    );
    let open: std::collections::HashSet<String> =
        utopia_store::ontology::open_proposals(&state.pool, kb_id)
            .await?
            .into_iter()
            .filter(|p| p.proposed_by == "agent" || p.proposed_by == "exploration")
            .filter(|p| p.section != "map_to")
            .map(|p| p.key)
            .collect();
    let gaps = questions::question_gaps(&accepted, &have, &open);
    let decided = p.adopted + p.rejected;
    let changed = p.adopted_edited + p.rejected;
    Ok(Json(json!({
        "questions": q,
        "uncovered": uncovered,
        "gaps": gaps,
        "proposals": {
            "open": p.open,
            "adopted": p.adopted,
            "adopted_edited": p.adopted_edited,
            "rejected": p.rejected,
            "decided": decided,
            "changed": changed,
            "changed_share": if decided > 0 { Some(changed as f64 / decided as f64) } else { None },
        }
    })))
}

#[derive(Deserialize, Default)]
pub struct ProposeReq {
    /// 测量用（bench/agent.mjs）：`full` = 每批送全词表。缺省是按批裁过的
    #[serde(default)]
    pub glossary: Option<String>,
}

/// 叫代理来看一眼：排一份任务，马上回。结果落在 `ontology_proposals`，界面从那里读
pub async fn propose(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Path(kb_id): Path<Uuid>,
    Json(req): Json<ProposeReq>,
) -> ApiResult<Json<serde_json::Value>> {
    utopia_store::access::require_kb(&state.pool, &user, kb_id, Role::Editor).await?;
    let payload = if req.glossary.as_deref() == Some("full") {
        json!({ "kb_id": kb_id, "glossary": "full" })
    } else {
        json!({ "kb_id": kb_id })
    };
    let queued =
        utopia_store::jobs::enqueue_unless_queued(&state.pool, "propose_ontology", payload).await?;
    Ok(Json(json!({ "queued": queued.is_some() })))
}

#[derive(Deserialize)]
pub struct AdoptReq {
    pub section: String,
    pub key: String,
    #[serde(default, flatten)]
    pub edits: ontology_agent::AdoptEdits,
}

/// 采纳一条提案（人改过的几格随请求来）：元素、回归用例、采纳的状态和后续任务一次提交。
/// 复用时，代理读过之后人另定了、和提案不一样的形状或类别词留着没写，列在 `skipped` 里
pub async fn adopt(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Path(kb_id): Path<Uuid>,
    Json(req): Json<AdoptReq>,
) -> ApiResult<Json<serde_json::Value>> {
    utopia_store::access::require_kb(&state.pool, &user, kb_id, Role::Editor).await?;
    let adopted =
        ontology_agent::adopt(&state, kb_id, &req.section, &req.key, req.edits, user.id).await?;
    Ok(Json(
        json!({ "id": adopted.id, "skipped": adopted.skipped }),
    ))
}

/// 批量采纳一组的条数上限：一次点击一组（0076 cut 4），不是无限批
const ADOPT_BATCH_MAX: usize = 50;

#[derive(Deserialize)]
pub struct AdoptBatchReq {
    /// [{section, key}]，按给的顺序逐条走同一个 adopt()——类在前关系在后，
    /// 关系的 lock_classes 才锁得到刚建的类。每条一个事务：一条失败不拖垮整组
    pub items: Vec<AdoptBatchItem>,
}

#[derive(Deserialize)]
pub struct AdoptBatchItem {
    pub section: String,
    pub key: String,
}

/// 批量采纳（0076 cut 4）：一组提案一次点击。逐条复用单条采纳的同一扇门
/// （0012），失败的带错误码列出来，成功的不回滚——评审 100 表的队列靠它
pub async fn adopt_batch(
    State(state): State<AppState>,
    AuthUser(user): AuthUser,
    Path(kb_id): Path<Uuid>,
    Json(req): Json<AdoptBatchReq>,
) -> ApiResult<Json<serde_json::Value>> {
    utopia_store::access::require_kb(&state.pool, &user, kb_id, Role::Editor).await?;
    if req.items.is_empty() || req.items.len() > ADOPT_BATCH_MAX {
        return Err(AppError::invalid(
            "batch_size",
            format!("between 1 and {ADOPT_BATCH_MAX} items per batch"),
        )
        .into());
    }
    let mut adopted = Vec::new();
    let mut failed = Vec::new();
    for item in &req.items {
        match ontology_agent::adopt(
            &state,
            kb_id,
            &item.section,
            &item.key,
            ontology_agent::AdoptEdits::default(),
            user.id,
        )
        .await
        {
            Ok(a) => adopted.push(json!({
                "section": item.section, "key": item.key, "id": a.id,
                "skipped": a.skipped,
            })),
            Err(e) => {
                // 稳定的 code 给界面查措辞（unknown_class / batch_size…），没有就 null
                let code = match &e {
                    AppError::Invalid { code, .. }
                    | AppError::CodedConflict { code, .. }
                    | AppError::CodedForbidden { code, .. } => Some(*code),
                    AppError::NotFound => Some("not_found"),
                    _ => None,
                };
                failed.push(json!({
                    "section": item.section, "key": item.key,
                    "code": code, "message": e.to_string(),
                }));
            }
        }
    }
    Ok(Json(json!({ "adopted": adopted, "failed": failed })))
}
