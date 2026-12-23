//! Ontology Pages 发布 / 撤回服务（0077 Cut 1.3），HTTP 与 MCP 共用同一入口。
//!
//! - 发布：把**当前内容**物化为 per-KB "Ontology pages" folder 下的一篇 markdown 文档，
//!   走既有 `ingest_item` + `pipeline::process_document` 分块与 Tantivy 索引，
//!   再把 `ontology_pages.status` 置为 `published`。
//! - 编辑已发布页面：只改 `ontology_pages` 并把状态退回 `draft`，不动已物化文档，
//!   因此再次发布前旧发布版仍在检索中可见。
//! - 显式下线（unpublish）或删除（soft_delete）：撤回物化文档（`documents::delete`）
//!   并同步删除 Tantivy 索引条目，检索立即不再命中。

use chrono::Utc;
use sqlx::MySqlPool;
use utopia_core::models::OntologyPageRow;
use utopia_core::{AppError, AppResult};
use uuid::Uuid;

use crate::ingest_sources::{ingest_item, IngestAction};
use crate::pipeline::process_document;
use crate::state::AppState;

pub const PAGES_SOURCE_NAME: &str = "Ontology pages";

/// 页面对外可读的正文：标题 + 摘要 + 正文。
pub fn page_rendered(p: &OntologyPageRow) -> String {
    let mut s = format!("# {}\n\n", p.title);
    if let Some(sum) = p.summary.as_deref().filter(|s| !s.trim().is_empty()) {
        s.push_str(sum);
        s.push_str("\n\n");
    }
    s.push_str(&p.body);
    s
}

/// 页面读可见性的一份判定，HTTP 与 MCP 共用（0077 Cut 1.3 两态 + 草稿不外泄）：
/// - `full`（评审视角：KB Editor 及以上的网页会话）：工作稿原样；
/// - 其余调用方：已发布工作稿原样；创建者本人的草稿原样；别人的草稿——物化文档仍存活时
///   只给**已发布版本**（标题取物化正文首行、不带摘要、正文取物化正文），否则不可见。
pub struct PageView {
    pub page: OntologyPageRow,
    /// 对外可读的正文：工作稿渲染结果，或已发布物化正文。
    pub body_text: String,
}

pub async fn visible_page_view(
    pool: &MySqlPool,
    kb_id: Uuid,
    page: &OntologyPageRow,
    is_owner: bool,
    full: bool,
) -> Option<PageView> {
    if full || page.status == "published" || is_owner {
        return Some(PageView {
            page: page.clone(),
            body_text: page_rendered(page),
        });
    }
    let pub_text = utopia_store::pages::live_materialized_text(pool, kb_id, page.id).await?;
    let pub_title = pub_text
        .lines()
        .next()
        .and_then(|l| l.strip_prefix("# "))
        .unwrap_or(&page.title)
        .to_string();
    let mut out = page.clone();
    out.title = pub_title;
    out.summary = None;
    out.body = pub_text.clone();
    out.status = "published".into();
    Some(PageView {
        page: out,
        body_text: pub_text,
    })
}

pub async fn ensure_pages_source(state: &AppState, kb_id: Uuid) -> AppResult<Uuid> {
    let existing: Option<(Uuid,)> = sqlx::query_as(
        "SELECT id FROM sources WHERE kb_id = ? AND kind = 'folder' AND name = ?",
    )
    .bind(kb_id)
    .bind(PAGES_SOURCE_NAME)
    .fetch_optional(&state.pool)
    .await?;
    if let Some((id,)) = existing {
        return Ok(id);
    }
    match utopia_store::sources::create(
        &state.pool,
        kb_id,
        "folder",
        PAGES_SOURCE_NAME,
        &serde_json::json!({ "extract": false }),
        Some("ontology"),
        None,
        None,
    )
    .await
    {
        Ok(src) => Ok(src.id),
        Err(utopia_core::AppError::Conflict(_)) => {
            let (id,): (Uuid,) = sqlx::query_as(
                "SELECT id FROM sources WHERE kb_id = ? AND kind = 'folder' AND name = ?",
            )
            .bind(kb_id)
            .bind(PAGES_SOURCE_NAME)
            .fetch_one(&state.pool)
            .await?;
            Ok(id)
        }
        Err(e) => Err(e),
    }
}

async fn materialized_document_id(
    state: &AppState,
    kb_id: Uuid,
    page_id: Uuid,
) -> AppResult<Option<Uuid>> {
    let Some(source_id) = ({
        let found: Option<(Uuid,)> = sqlx::query_as(
            "SELECT id FROM sources WHERE kb_id = ? AND kind = 'folder' AND name = ?",
        )
        .bind(kb_id)
        .bind(PAGES_SOURCE_NAME)
        .fetch_optional(&state.pool)
        .await?;
        found.map(|(id,)| id)
    }) else {
        return Ok(None);
    };
    let ext = utopia_store::pages::materialized_external_key(page_id);
    let doc = utopia_store::documents::find_by_external_key(&state.pool, source_id, &ext).await?;
    Ok(doc.map(|d| d.id))
}

/// 把指定内容发布进检索（调用前先做权限判定）。返回更新后的页面行。
pub async fn publish_page(
    state: &AppState,
    kb_id: Uuid,
    page: &OntologyPageRow,
    actor: Uuid,
) -> AppResult<OntologyPageRow> {
    let source_id = ensure_pages_source(state, kb_id).await?;
    let external_key = utopia_store::pages::materialized_external_key(page.id);
    let filename = format!("{}.md", page.slug);
    let body = utopia_store::pages::render_markdown(
        &page.title,
        page.summary.as_deref(),
        &page.body,
    );
    if body.trim().is_empty() {
        return Err(AppError::Validation("cannot publish an empty page".into()));
    }

    let action = ingest_item(
        state,
        kb_id,
        source_id,
        &external_key,
        &filename,
        "text/markdown",
        body.as_bytes(),
        Some(Utc::now()),
    )
    .await
    .map_err(|e| AppError::Other(e))?;

    let doc = utopia_store::documents::find_by_external_key(&state.pool, source_id, &external_key)
        .await?
        .ok_or_else(|| AppError::Other(anyhow::anyhow!("page document missing after ingest")))?;

    // ingest_item 在内容未变时不动库；若文档曾处于 ready 之外或内容刚替换，跑一遍处理确保分块与索引就位。
    let needs_processing = !matches!(action, IngestAction::Unchanged) || doc.status != "ready";
    if needs_processing {
        process_document(state, doc.id)
            .await
            .map_err(AppError::Other)?;
    }

    let status: String = sqlx::query_scalar("SELECT status FROM documents WHERE id = ?")
        .bind(doc.id)
        .fetch_one(&state.pool)
        .await?;
    if status != "ready" {
        return Err(AppError::Other(anyhow::anyhow!(
            "published page failed to become ready (status={status})"
        )));
    }

    utopia_store::pages::publish(&state.pool, kb_id, page.id, actor)
        .await?
        .ok_or(AppError::NotFound)
}

/// 撤回已发布的物化文档（unpublish 或 soft_delete 时调用）。未发布过的页面直接幂等返回。
pub async fn withdraw_page(
    state: &AppState,
    kb_id: Uuid,
    page_id: Uuid,
    actor: Uuid,
) -> AppResult<()> {
    if let Some(doc_id) = materialized_document_id(state, kb_id, page_id).await? {
        let _ = utopia_store::documents::delete(&state.pool, kb_id, doc_id, Some(actor)).await;
        let search = state.search.clone();
        let did = doc_id.to_string();
        tokio::task::spawn_blocking(move || search.delete_document(&did))
            .await
            .map_err(|e| AppError::Other(e.into()))?
            .map_err(AppError::Other)?;
        state.emit_document(kb_id, doc_id);
    }
    Ok(())
}