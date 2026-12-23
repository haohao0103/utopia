//! Snippets 元数据仓储（0077 Cut 1.1）。
//!
//! 每个 snippet 对应 1 条 documents（走既有分块 / embedding / 检索链路）与 1 条
//! `snippets` 元数据行。正文与身份仍在 documents 上，这里只保存归一化字段与域归属。
//! 删除沿用 documents.missing_since 墓碑，不做物理删除。

use sqlx::MySqlPool;
use utopia_core::AppResult;
use uuid::Uuid;

#[derive(Debug, Clone, serde::Serialize, sqlx::FromRow)]
pub struct Snippet {
    pub id: Uuid,
    pub kb_id: Uuid,
    pub source_id: Uuid,
    pub document_id: Uuid,
    pub external_key: String,
    pub kind: String,
    pub title: String,
    pub aliases: Option<serde_json::Value>,
    pub tags: Option<serde_json::Value>,
    pub definition: Option<String>,
    pub formula: Option<String>,
    pub unit: Option<String>,
    pub owner: Option<String>,
    pub domain_id: Option<Uuid>,
    /// feed 显式给出的域 key（0077 §5.1）；非空即显式归属，自动规则不再覆盖。
    pub domain_key: Option<String>,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub updated_at: chrono::DateTime<chrono::Utc>,
}

pub struct SnippetUpsert<'a> {
    pub kb_id: Uuid,
    pub source_id: Uuid,
    pub document_id: Uuid,
    pub external_key: &'a str,
    pub kind: &'a str,
    pub title: &'a str,
    pub aliases: Option<&'a serde_json::Value>,
    pub tags: Option<&'a serde_json::Value>,
    pub definition: Option<&'a str>,
    pub formula: Option<&'a str>,
    pub unit: Option<&'a str>,
    pub owner: Option<&'a str>,
    /// feed 显式给出的域 key（未解析到本库未归档域时仍保留，条目留给人工归属）。
    pub domain_key: Option<&'a str>,
    pub domain_id: Option<Uuid>,
}

/// 按 (source_id, external_key) 幂等写入：重跑同步不产生重复元数据行。
///
/// 域归属：feed 给出 `domain_key` 时显式归属生效（`domain_id` 由调用方解析好）；
/// feed 不再给出时清掉旧显式归属，交回自动规则；两侧都没有显式 key 时保留既有
/// `domain_id`（含归档域的原归属），不因一次同步把它抹掉。
pub async fn upsert(pool: &MySqlPool, item: &SnippetUpsert<'_>) -> AppResult<Uuid> {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO snippets
            (id, kb_id, source_id, document_id, external_key, kind, title,
             aliases, tags, definition, formula, unit, owner, domain_key, domain_id)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
         ON DUPLICATE KEY UPDATE
            kb_id = VALUES(kb_id),
            document_id = VALUES(document_id),
            kind = VALUES(kind),
            title = VALUES(title),
            aliases = VALUES(aliases),
            tags = VALUES(tags),
            definition = VALUES(definition),
            formula = VALUES(formula),
            unit = VALUES(unit),
            owner = VALUES(owner),
            domain_id = CASE
                WHEN VALUES(domain_key) IS NOT NULL THEN VALUES(domain_id)
                WHEN domain_key IS NOT NULL THEN NULL
                ELSE domain_id
            END,
            domain_key = VALUES(domain_key),
            updated_at = now(6)",
    )
    .bind(id)
    .bind(item.kb_id)
    .bind(item.source_id)
    .bind(item.document_id)
    .bind(item.external_key)
    .bind(item.kind)
    .bind(item.title)
    .bind(item.aliases)
    .bind(item.tags)
    .bind(item.definition)
    .bind(item.formula)
    .bind(item.unit)
    .bind(item.owner)
    .bind(item.domain_key)
    .bind(item.domain_id)
    .execute(pool)
    .await?;
    let stored: (Uuid,) =
        sqlx::query_as("SELECT id FROM snippets WHERE source_id = ? AND external_key = ?")
            .bind(item.source_id)
            .bind(item.external_key)
            .fetch_one(pool)
            .await?;
    Ok(stored.0)
}

pub async fn get(pool: &MySqlPool, id: Uuid) -> AppResult<Snippet> {
    sqlx::query_as("SELECT * FROM snippets WHERE id = ?")
        .bind(id)
        .fetch_optional(pool)
        .await?
        .ok_or(utopia_core::AppError::NotFound)
}

pub async fn list_for_kb(
    pool: &MySqlPool,
    kb_id: Uuid,
    domain_id: Option<Uuid>,
) -> AppResult<Vec<Snippet>> {
    let rows = if let Some(domain_id) = domain_id {
        sqlx::query_as(
            "SELECT * FROM snippets WHERE kb_id = ? AND domain_id = ? ORDER BY title, external_key",
        )
        .bind(kb_id)
        .bind(domain_id)
        .fetch_all(pool)
        .await?
    } else {
        sqlx::query_as("SELECT * FROM snippets WHERE kb_id = ? ORDER BY title, external_key")
            .bind(kb_id)
            .fetch_all(pool)
            .await?
    };
    Ok(rows)
}

pub async fn list_for_source(pool: &MySqlPool, source_id: Uuid) -> AppResult<Vec<Snippet>> {
    let rows = sqlx::query_as("SELECT * FROM snippets WHERE source_id = ? ORDER BY title, external_key")
        .bind(source_id)
        .fetch_all(pool)
        .await?;
    Ok(rows)
}

/// 来源下所有带 external_key 的文档（含墓碑与已删除），供预览与实际同步复用同一套对账判定。
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct SourceDocumentState {
    pub external_key: String,
    pub sha256: String,
    pub missing_since: Option<chrono::DateTime<chrono::Utc>>,
    pub deleted_at: Option<chrono::DateTime<chrono::Utc>>,
}

impl SourceDocumentState {
    pub fn is_live(&self) -> bool {
        self.missing_since.is_none() && self.deleted_at.is_none()
    }
}

pub async fn source_document_states(
    pool: &MySqlPool,
    source_id: Uuid,
) -> AppResult<Vec<SourceDocumentState>> {
    let rows = sqlx::query_as(
        "SELECT external_key, sha256, missing_since, deleted_at
           FROM documents
          WHERE source_id = ? AND external_key IS NOT NULL",
    )
    .bind(source_id)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}