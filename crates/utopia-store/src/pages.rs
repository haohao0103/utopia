//! Ontology Pages 两态治理存储层（0077 Cut 1.3）。
//!
//! - `ontology_pages` 保存当前工作稿内容与状态（draft / published）；
//! - 发布物化（进既有 documents / chunks / 检索索引）由 server 层在发布动作中执行，
//!   编辑已发布页面只更新本表的草稿字段并把 status 置回 draft，不动已发布物化文档，
//!   因此「再次发布前，旧发布版本对检索保持可见」；
//! - 显式下线 / 软删页面由 server 层同步撤回物化文档，检索立即不可见。

use std::collections::HashSet;

use sqlx::{MySqlPool, QueryBuilder};
use utopia_core::models::{OntologyPageLink, OntologyPageRow, PageLinkView};
use utopia_core::{AppError, AppResult};
use uuid::Uuid;

use crate::domains;

pub const PAGE_COLUMNS: &str =
    "id, kb_id, domain_id, title, slug, summary, body, status, created_by, created_via, \
     created_token_id, updated_by, published_by, published_at, deleted_at, created_at, updated_at";

pub const LINK_TARGET_KINDS: [&str; 5] = [
    "entity_type",
    "relation_type",
    "attribute_type",
    "competency_question",
    "snippet",
];

fn is_unique_violation(err: &sqlx::Error) -> bool {
    matches!(err, sqlx::Error::Database(db) if db.is_unique_violation())
}

/// 发布物化文档的稳定 external_key（挂在 per-KB 的 "Ontology pages" folder 来源下）。
pub fn materialized_external_key(page_id: Uuid) -> String {
    format!("ontology-page:{page_id}")
}

/// 发布版本写入检索的正文：标题 + 摘要 + 正文。
pub fn render_markdown(title: &str, summary: Option<&str>, body: &str) -> String {
    let mut out = format!("# {}\n\n", title.trim());
    if let Some(s) = summary.map(str::trim).filter(|s| !s.is_empty()) {
        out.push_str(s);
        out.push_str("\n\n");
    }
    out.push_str(body.trim());
    out.push('\n');
    out
}

async fn ensure_domain_assignable(
    pool: &MySqlPool,
    kb_id: Uuid,
    domain_id: Option<Uuid>,
) -> AppResult<()> {
    if let Some(did) = domain_id {
        let Some(d) = domains::get(pool, kb_id, did).await? else {
            return Err(AppError::Validation(
                "page domain does not belong to this knowledge base".into(),
            ));
        };
        if d.archived_at.is_some() {
            return Err(AppError::Validation(
                "cannot place a page into an archived domain".into(),
            ));
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub async fn create_page(
    pool: &MySqlPool,
    kb_id: Uuid,
    domain_id: Option<Uuid>,
    title: &str,
    slug: Option<&str>,
    summary: Option<&str>,
    body: &str,
    created_by: Uuid,
    created_via: &str,
    created_token_id: Option<Uuid>,
) -> AppResult<OntologyPageRow> {
    let title = title.trim();
    if title.is_empty() {
        return Err(AppError::Validation("page title cannot be empty".into()));
    }
    if !matches!(created_via, "person" | "agent") {
        return Err(AppError::Validation(
            "created_via must be 'person' or 'agent'".into(),
        ));
    }
    ensure_domain_assignable(pool, kb_id, domain_id).await?;
    let base_slug = domains::effective_slug(title, slug)?;
    let auto_slug = slug.map(str::trim).is_none_or(str::is_empty);
    let id = Uuid::now_v7();

    for attempt in 0..2 {
        let candidate = if attempt == 0 {
            base_slug.clone()
        } else {
            let suffix = Uuid::now_v7().simple().to_string();
            let tail = &suffix[..6];
            let keep = base_slug.len().saturating_sub(tail.len() + 1);
            format!("{}-{tail}", &base_slug[..keep])
        };
        let res = sqlx::query(
            "INSERT INTO ontology_pages
                (id, kb_id, domain_id, title, slug, summary, body, status,
                 created_by, created_via, created_token_id, updated_by)
             VALUES (?, ?, ?, ?, ?, ?, ?, 'draft', ?, ?, ?, ?)",
        )
        .bind(id)
        .bind(kb_id)
        .bind(domain_id)
        .bind(title)
        .bind(&candidate)
        .bind(summary)
        .bind(body)
        .bind(created_by)
        .bind(created_via)
        .bind(created_token_id)
        .bind(created_by)
        .execute(pool)
        .await;
        match res {
            Ok(_) => return get_live(pool, kb_id, id).await?.ok_or(AppError::NotFound.into()),
            Err(err) if is_unique_violation(&err) && auto_slug && attempt == 0 => continue,
            Err(err) if is_unique_violation(&err) => {
                return Err(AppError::Conflict(format!(
                    "page slug '{candidate}' already exists in this knowledge base"
                )));
            }
            Err(err) => return Err(err.into()),
        }
    }
    Err(AppError::Conflict("could not allocate unique page slug".into()))
}

pub async fn get(pool: &MySqlPool, kb_id: Uuid, id: Uuid) -> AppResult<Option<OntologyPageRow>> {
    Ok(sqlx::query_as(&format!(
        "SELECT {PAGE_COLUMNS} FROM ontology_pages WHERE id = ? AND kb_id = ?"
    ))
    .bind(id)
    .bind(kb_id)
    .fetch_optional(pool)
    .await?)
}

pub async fn get_live(
    pool: &MySqlPool,
    kb_id: Uuid,
    id: Uuid,
) -> AppResult<Option<OntologyPageRow>> {
    Ok(sqlx::query_as(&format!(
        "SELECT {PAGE_COLUMNS} FROM ontology_pages WHERE id = ? AND kb_id = ? AND deleted_at IS NULL"
    ))
    .bind(id)
    .bind(kb_id)
    .fetch_optional(pool)
    .await?)
}

pub async fn list_pages(
    pool: &MySqlPool,
    kb_id: Uuid,
    domain_id: Option<Uuid>,
    status: Option<&str>,
    include_deleted: bool,
) -> AppResult<Vec<OntologyPageRow>> {
    let mut qb = QueryBuilder::new(format!("SELECT {PAGE_COLUMNS} FROM ontology_pages WHERE kb_id = "));
    qb.push_bind(kb_id);
    if !include_deleted {
        qb.push(" AND deleted_at IS NULL");
    }
    if let Some(did) = domain_id {
        qb.push(" AND domain_id = ").push_bind(did);
    }
    if let Some(st) = status {
        if !matches!(st, "draft" | "published") {
            return Err(AppError::Validation(
                "page status filter must be 'draft' or 'published'".into(),
            ));
        }
        qb.push(" AND status = ").push_bind(st);
    }
    qb.push(" ORDER BY updated_at DESC, id DESC");
    Ok(qb.build_query_as::<OntologyPageRow>().fetch_all(pool).await?)
}

/// 更新草稿字段。已发布页面只要内容（title / summary / body）有变化，状态回到 draft，
/// 但 `published_at` / `published_by` 与已发布物化文档不动——旧发布版继续在检索里可见。
pub async fn update_page(
    pool: &MySqlPool,
    kb_id: Uuid,
    id: Uuid,
    title: Option<&str>,
    summary: Option<&str>,
    body: Option<&str>,
    domain_id: Option<Option<Uuid>>,
    updated_by: Uuid,
) -> AppResult<Option<OntologyPageRow>> {
    let Some(cur) = get_live(pool, kb_id, id).await? else {
        return Ok(None);
    };
    let next_title = match title.map(str::trim).filter(|s| !s.is_empty()) {
        Some(t) => t.to_string(),
        None => cur.title.clone(),
    };
    let next_summary = summary.map(str::to_string).or_else(|| cur.summary.clone());
    let next_body = body.unwrap_or(&cur.body).to_string();
    let next_domain = match domain_id {
        Some(d) => d,
        None => cur.domain_id,
    };
    if next_domain != cur.domain_id {
        ensure_domain_assignable(pool, kb_id, next_domain).await?;
    }
    let content_changed = next_title != cur.title
        || next_summary.as_deref() != cur.summary.as_deref()
        || next_body != cur.body;
    let next_status = if cur.status == "published" && content_changed {
        "draft"
    } else {
        cur.status.as_str()
    };
    sqlx::query(
        "UPDATE ontology_pages
         SET title = ?, summary = ?, body = ?, domain_id = ?, status = ?, updated_by = ?, updated_at = NOW(6)
         WHERE id = ? AND kb_id = ? AND deleted_at IS NULL",
    )
    .bind(&next_title)
    .bind(&next_summary)
    .bind(&next_body)
    .bind(next_domain)
    .bind(next_status)
    .bind(updated_by)
    .bind(id)
    .bind(kb_id)
    .execute(pool)
    .await?;
    get_live(pool, kb_id, id).await
}

pub async fn publish(
    pool: &MySqlPool,
    kb_id: Uuid,
    id: Uuid,
    actor: Uuid,
) -> AppResult<Option<OntologyPageRow>> {
    sqlx::query(
        "UPDATE ontology_pages
         SET status = 'published', published_by = ?, published_at = NOW(6), updated_by = ?, updated_at = NOW(6)
         WHERE id = ? AND kb_id = ? AND deleted_at IS NULL",
    )
    .bind(actor)
    .bind(actor)
    .bind(id)
    .bind(kb_id)
    .execute(pool)
    .await?;
    get_live(pool, kb_id, id).await
}

pub async fn unpublish(
    pool: &MySqlPool,
    kb_id: Uuid,
    id: Uuid,
    actor: Uuid,
) -> AppResult<Option<OntologyPageRow>> {
    sqlx::query(
        "UPDATE ontology_pages
         SET status = 'draft', updated_by = ?, updated_at = NOW(6)
         WHERE id = ? AND kb_id = ? AND deleted_at IS NULL",
    )
    .bind(actor)
    .bind(id)
    .bind(kb_id)
    .execute(pool)
    .await?;
    get_live(pool, kb_id, id).await
}

pub async fn soft_delete(
    pool: &MySqlPool,
    kb_id: Uuid,
    id: Uuid,
    actor: Uuid,
) -> AppResult<bool> {
    let res = sqlx::query(
        "UPDATE ontology_pages SET deleted_at = NOW(6), updated_by = ?, updated_at = NOW(6)
         WHERE id = ? AND kb_id = ? AND deleted_at IS NULL",
    )
    .bind(actor)
    .bind(id)
    .bind(kb_id)
    .execute(pool)
    .await?;
    Ok(res.rows_affected() > 0)
}

/// 校验关联目标存在且属于同一 KB；返回展示视图。
pub async fn resolve_link_target(
    pool: &MySqlPool,
    kb_id: Uuid,
    target_kind: &str,
    target_id: Uuid,
) -> AppResult<PageLinkView> {
    if !LINK_TARGET_KINDS.contains(&target_kind) {
        return Err(AppError::Validation(format!(
            "invalid link target_kind '{target_kind}'"
        )));
    }
    match target_kind {
        "entity_type" => {
            let row: Option<(String, String)> = sqlx::query_as(
                "SELECT `key`, label FROM entity_types WHERE kb_id = ? AND id = ?",
            )
            .bind(kb_id)
            .bind(target_id)
            .fetch_optional(pool)
            .await?;
            row.map(|(key, label)| PageLinkView {
                target_kind: target_kind.to_string(),
                target_id,
                key,
                label,
            })
            .ok_or(AppError::NotFound)
        }
        "relation_type" | "attribute_type" => {
            let want_attr = target_kind == "attribute_type";
            let row: Option<(String, String, String)> = sqlx::query_as(
                "SELECT `key`, label, kind FROM relation_types WHERE kb_id = ? AND id = ?",
            )
            .bind(kb_id)
            .bind(target_id)
            .fetch_optional(pool)
            .await?;
            match row {
                Some((key, label, kind)) if (kind == "attribute") == want_attr => {
                    Ok(PageLinkView {
                        target_kind: target_kind.to_string(),
                        target_id,
                        key,
                        label,
                    })
                }
                _ => Err(AppError::NotFound),
            }
        }
        "competency_question" => {
            let row: Option<(String, String)> = sqlx::query_as(
                "SELECT question, status FROM competency_questions WHERE kb_id = ? AND id = ?",
            )
            .bind(kb_id)
            .bind(target_id)
            .fetch_optional(pool)
            .await?;
            row.map(|(q, status)| PageLinkView {
                target_kind: target_kind.to_string(),
                target_id,
                key: q.clone(),
                label: format!("[{status}] {q}"),
            })
            .ok_or(AppError::NotFound)
        }
        "snippet" => {
            let row: Option<(String, String)> =
                sqlx::query_as("SELECT external_key, title FROM snippets WHERE kb_id = ? AND id = ?")
                    .bind(kb_id)
                    .bind(target_id)
                    .fetch_optional(pool)
                    .await?;
            row.map(|(key, title)| PageLinkView {
                target_kind: target_kind.to_string(),
                target_id,
                key,
                label: title,
            })
            .ok_or(AppError::NotFound)
        }
        _ => Err(AppError::NotFound),
    }
}

/// 校验关联目标类型合法且属于本库，避免写入跨库或悬空引用。
pub async fn validate_links(
    pool: &MySqlPool,
    kb_id: Uuid,
    links: &[(String, Uuid)],
) -> AppResult<()> {
    for (kind, id) in links {
        resolve_link_target(pool, kb_id, kind, *id).await?;
    }
    Ok(())
}

pub async fn replace_links(
    pool: &MySqlPool,
    kb_id: Uuid,
    page_id: Uuid,
    links: &[(String, Uuid)],
) -> AppResult<Vec<PageLinkView>> {
    if get_live(pool, kb_id, page_id).await?.is_none() {
        return Err(AppError::NotFound.into());
    }
    let mut seen = HashSet::new();
    let mut clean: Vec<(String, Uuid)> = Vec::new();
    for (kind, id) in links {
        if seen.insert((kind.clone(), *id)) {
            clean.push((kind.clone(), *id));
        }
    }
    validate_links(pool, kb_id, &clean).await?;
    let mut tx = pool.begin().await?;
    sqlx::query("DELETE FROM ontology_page_links WHERE page_id = ?")
        .bind(page_id)
        .execute(&mut *tx)
        .await?;
    for (kind, id) in &clean {
        sqlx::query(
            "INSERT INTO ontology_page_links (page_id, target_kind, target_id) VALUES (?, ?, ?)",
        )
        .bind(page_id)
        .bind(kind)
        .bind(id)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    list_links(pool, kb_id, page_id).await
}

pub async fn add_link(
    pool: &MySqlPool,
    kb_id: Uuid,
    page_id: Uuid,
    target_kind: &str,
    target_id: Uuid,
) -> AppResult<PageLinkView> {
    if get_live(pool, kb_id, page_id).await?.is_none() {
        return Err(AppError::NotFound.into());
    }
    let view = resolve_link_target(pool, kb_id, target_kind, target_id).await?;
    sqlx::query(
        "INSERT IGNORE INTO ontology_page_links (page_id, target_kind, target_id) VALUES (?, ?, ?)",
    )
    .bind(page_id)
    .bind(target_kind)
    .bind(target_id)
    .execute(pool)
    .await?;
    Ok(view)
}

pub async fn remove_link(
    pool: &MySqlPool,
    kb_id: Uuid,
    page_id: Uuid,
    target_kind: &str,
    target_id: Uuid,
) -> AppResult<bool> {
    if get_live(pool, kb_id, page_id).await?.is_none() {
        return Err(AppError::NotFound.into());
    }
    let res = sqlx::query(
        "DELETE FROM ontology_page_links WHERE page_id = ? AND target_kind = ? AND target_id = ?",
    )
    .bind(page_id)
    .bind(target_kind)
    .bind(target_id)
    .execute(pool)
    .await?;
    Ok(res.rows_affected() > 0)
}

pub async fn list_links(
    pool: &MySqlPool,
    kb_id: Uuid,
    page_id: Uuid,
) -> AppResult<Vec<PageLinkView>> {
    let rows: Vec<OntologyPageLink> = sqlx::query_as(
        "SELECT l.page_id, l.target_kind, l.target_id
         FROM ontology_page_links l
         JOIN ontology_pages p ON p.id = l.page_id AND p.kb_id = ?
         WHERE l.page_id = ? AND p.deleted_at IS NULL
         ORDER BY l.target_kind, l.target_id",
    )
    .bind(kb_id)
    .bind(page_id)
    .fetch_all(pool)
    .await?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        if let Ok(view) =
            resolve_link_target(pool, kb_id, &row.target_kind, row.target_id).await
        {
            out.push(view);
        }
    }
    Ok(out)
}

/// 该库下处于 published 状态且未删除的页面（供检索聚合、Domain 过滤使用）。
pub async fn list_published(
    pool: &MySqlPool,
    kb_id: Uuid,
    domain_id: Option<Uuid>,
) -> AppResult<Vec<OntologyPageRow>> {
    list_pages(pool, kb_id, domain_id, Some("published"), false).await
}

/// 链到某个目标（本体元素 / 能力问题 / snippet）的未删除页面，新的在前。
/// 检索聚合用它给元素找「写到这个元素的页面」，作为元素的证据引用来源。
pub async fn pages_linking_to(
    pool: &MySqlPool,
    kb_id: Uuid,
    target_kind: &str,
    target_id: Uuid,
) -> AppResult<Vec<OntologyPageRow>> {
    Ok(sqlx::query_as(&format!(
        "SELECT {} FROM ontology_pages p
         JOIN ontology_page_links l ON l.page_id = p.id
         WHERE p.kb_id = ? AND p.deleted_at IS NULL
           AND l.target_kind = ? AND l.target_id = ?
         ORDER BY p.created_at DESC",
        PAGE_COLUMNS
            .split(", ")
            .map(|c| format!("p.{c}"))
            .collect::<Vec<_>>()
            .join(", ")
    ))
    .bind(kb_id)
    .bind(target_kind)
    .bind(target_id)
    .fetch_all(pool)
    .await?)
}

/// 已发布物化正文：页面被编辑回 `draft`、但旧发布版仍在检索里时，它就是对外可读的那一版。
/// 没有存活物化文档（纯草稿 / 已下线撤回）时返回 `None`。
pub async fn live_materialized_text(
    pool: &MySqlPool,
    kb_id: Uuid,
    page_id: Uuid,
) -> Option<String> {
    let ext = materialized_external_key(page_id);
    let doc_id: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM documents WHERE kb_id = ? AND external_key = ? AND deleted_at IS NULL
         ORDER BY created_at DESC LIMIT 1",
    )
    .bind(kb_id)
    .bind(&ext)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten();
    let doc_id = doc_id?;
    let texts: Vec<String> = sqlx::query_scalar(
        "SELECT text FROM chunks WHERE kb_id = ? AND document_id = ? AND superseded_at IS NULL
         ORDER BY seq ASC",
    )
    .bind(kb_id)
    .bind(doc_id)
    .fetch_all(pool)
    .await
    .ok()?;
    if texts.is_empty() {
        None
    } else {
        Some(texts.join("\n\n"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_markdown_renders_title_summary_body() {
        let md = render_markdown("订单域总览", Some("订单口径"), "订单按支付时间归因。");
        assert!(md.starts_with("# 订单域总览\n\n订单口径\n\n"));
        assert!(md.ends_with("订单按支付时间归因。\n"));
    }

    #[test]
    fn external_key_is_stable_per_page() {
        let id = Uuid::now_v7();
        assert_eq!(
            materialized_external_key(id),
            format!("ontology-page:{id}")
        );
    }
}