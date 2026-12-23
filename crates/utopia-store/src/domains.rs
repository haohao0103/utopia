//! 业务域（0077 Cut 1.2）：KB 内的检索分组、导航与审批分权容器。
//!
//! 红线（ADR 0076）：
//! - 域权限守卫永远排在 KB 角色守卫之后，不替代 KB / Workspace 的准入与角色模型；
//! - 域 curator 的附加权限只有两项：本域页面发布、本域提案复核；
//! - 域归档用 `archived_at` 软删除：归档后规则不参与匹配、curator 不生效，但既有原归属全部保留可查。

use std::collections::{BTreeMap, BTreeSet, HashMap};

use serde::Serialize;
use serde_json::{Value, json};
use sqlx::{MySqlPool, QueryBuilder};
use utopia_core::models::{
    DomainMemberView, DomainObjectAssignment, OntologyDomain, OntologyDomainMember,
    OntologyDomainRule, Role,
};
use utopia_core::{AppError, AppResult};
use uuid::Uuid;

pub const MATCH_KINDS: [&str; 5] = [
    "tag_key",
    "tag_value",
    "table_prefix",
    "schema_prefix",
    "ontology_key",
];

pub const TARGET_KINDS: [&str; 5] = [
    "table",
    "schema",
    "entity_type",
    "relation_type",
    "attribute_type",
];

pub const MEMBER_ROLES: [&str; 2] = ["viewer", "curator"];

pub const DOMAIN_COLUMNS: &str =
    "id, kb_id, name, slug, description, color, created_by, archived_at, created_at, updated_at";

pub const RULE_COLUMNS: &str =
    "id, domain_id, kb_id, match_kind, match_value, priority, created_at";

pub const OBJECT_COLUMNS: &str =
    "kb_id, target_kind, target_key, domain_id, tags, assigned_by, updated_by, created_at, updated_at";

#[derive(Debug, Default, Clone, Copy, Serialize)]
pub struct ReconcileSummary {
    pub snippets: usize,
    pub elements: usize,
    pub tables: usize,
    pub schemas: usize,
}

// ─────────────────────────────────────────────────────────────────────────────
// 纯函数：slug、标签解析、规则匹配、域权限谓词
// ─────────────────────────────────────────────────────────────────────────────

/// 归一化 slug：小写 ASCII 字母数字保留，其余连续非字母数字折叠成单个 `-`。
pub fn normalize_slug(raw: &str) -> String {
    let mut out = String::new();
    let mut last_dash = true;
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if !last_dash && out.len() < 200 {
            out.push('-');
            last_dash = true;
        }
        if out.len() >= 200 {
            break;
        }
    }
    out.trim_matches('-').to_string()
}

/// 显式 slug 归一化后为空报校验错；未显式传 slug 时从 name 推导，纯中文名兜底为 `domain-<8hex>`。
pub fn effective_slug(name: &str, requested: Option<&str>) -> AppResult<String> {
    if let Some(raw) = requested.map(str::trim).filter(|s| !s.is_empty()) {
        let slug = normalize_slug(raw);
        if slug.is_empty() {
            return Err(AppError::Validation(
                "slug must contain at least one ASCII letter or digit".into(),
            ));
        }
        return Ok(slug);
    }
    let derived = normalize_slug(name);
    if derived.is_empty() {
        let id = Uuid::now_v7().simple().to_string();
        Ok(format!("domain-{}", &id[..8]))
    } else {
        Ok(derived)
    }
}

/// 把标签值展开成 `(key, value)` 对。
///
/// - 字符串数组：无分隔符的 `"finance"` 展开为 `("finance", "finance")`；带 `:` 或 `=` 的
///   `"domain:finance"` 展开为 `("domain", "finance")`；
/// - 对象：`{"domain": "finance"}` → `("domain", "finance")`；值为数组时逐元素展开；
/// - 无分隔符标签让 `tag_value` 既能命中裸标签（`"finance"`），也能命中 `"k:v"` 的值部分（`"finance"`）。
pub fn tag_pairs(tags: &Value) -> Vec<(String, String)> {
    match tags {
        Value::Array(items) => items
            .iter()
            .filter_map(Value::as_str)
            .map(pair_from_tag_str)
            .collect(),
        Value::Object(map) => {
            let mut out = Vec::new();
            for (k, v) in map {
                match v {
                    Value::String(s) => out.push((k.clone(), s.trim().to_string())),
                    Value::Array(items) => {
                        for item in items.iter().filter_map(Value::as_str) {
                            out.push((k.clone(), item.trim().to_string()));
                        }
                    }
                    Value::Null => out.push((k.clone(), String::new())),
                    other => out.push((k.clone(), other.to_string())),
                }
            }
            out
        }
        _ => Vec::new(),
    }
}

fn pair_from_tag_str(s: &str) -> (String, String) {
    let s = s.trim();
    for sep in [':', '='] {
        if let Some(idx) = s.find(sep) {
            let k = s[..idx].trim();
            let v = s[idx + 1..].trim();
            if !k.is_empty() {
                return (k.to_string(), v.to_string());
            }
        }
    }
    (s.to_string(), s.to_string())
}

/// 原始标签字符串集合（`tag_value` 额外允许按整条 `"k:v"` 匹配）。
pub fn raw_tag_strings(tags: &Value) -> Vec<String> {
    match tags {
        Value::Array(items) => items
            .iter()
            .filter_map(Value::as_str)
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect(),
        Value::Object(map) => tag_pairs(tags)
            .into_iter()
            .filter(|(k, v)| !(k.is_empty() && v.is_empty()))
            .map(|(k, v)| {
                let _ = map.get(&k);
                if v.is_empty() {
                    k
                } else {
                    format!("{k}:{v}")
                }
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// 归一为排序去重后的标签字符串数组（用于 `ontology_domain_objects.tags` 存储）。
pub fn canonical_tag_strings(tags: &Value) -> Vec<String> {
    let set: BTreeSet<String> = match tags {
        Value::Array(_) => raw_tag_strings(tags).into_iter().collect(),
        Value::Object(_) => tag_pairs(tags)
            .into_iter()
            .filter(|(k, _)| !k.is_empty())
            .map(|(k, v)| if v.is_empty() { k } else { format!("{k}:{v}") })
            .collect(),
        _ => BTreeSet::new(),
    };
    set.into_iter().collect()
}

fn tag_strings_value(tags: &BTreeSet<String>) -> Value {
    Value::Array(tags.iter().cloned().map(Value::String).collect())
}

#[derive(Debug, Clone, Default)]
pub struct MatchContext {
    pub tags: Value,
    pub schema: Option<String>,
    pub table: Option<String>,
    pub ontology_key: Option<String>,
}

impl MatchContext {
    pub fn from_tag_strings(tags: &[String]) -> Self {
        Self {
            tags: tag_strings_value(&tags.iter().cloned().collect()),
            ..Default::default()
        }
    }
}

/// 单条规则匹配：
/// - `tag_key`：命中标签键（`"domain:finance"` 的 `"domain"`，或对象键、裸标签名）；
/// - `tag_value`：命中标签值（裸 `"finance"` 或 `"domain:finance"` 的 `"finance"`，也兼容整条 `"domain:finance"`）；
/// - `table_prefix`：表名前缀（裸表名，`ctx.table`）；
/// - `schema_prefix`：schema / catalog 名前缀；
/// - `ontology_key`：本体元素 key 精确相等。
pub fn rule_matches(kind: &str, value: &str, ctx: &MatchContext) -> bool {
    let value = value.trim();
    if value.is_empty() {
        return false;
    }
    match kind {
        "tag_key" => {
            if ctx
                .tags
                .as_object()
                .is_some_and(|m| m.keys().any(|k| k == value))
            {
                return true;
            }
            tag_pairs(&ctx.tags).iter().any(|(k, _)| k == value)
        }
        "tag_value" => {
            tag_pairs(&ctx.tags).iter().any(|(_, v)| v == value)
                || raw_tag_strings(&ctx.tags).iter().any(|s| s == value)
        }
        "table_prefix" => ctx
            .table
            .as_deref()
            .is_some_and(|t| t.starts_with(value)),
        "schema_prefix" => ctx
            .schema
            .as_deref()
            .is_some_and(|s| s.starts_with(value)),
        "ontology_key" => ctx
            .ontology_key
            .as_deref()
            .is_some_and(|k| k == value),
        _ => false,
    }
}

/// 按优先级从高到低（`priority` 数值小者优先）选出第一个命中的域。
/// 传入的 `rules` 必须来自 [`active_rules`]（已过滤归档域并排序）。
pub fn match_domain(rules: &[OntologyDomainRule], ctx: &MatchContext) -> Option<Uuid> {
    rules
        .iter()
        .find(|r| rule_matches(&r.match_kind, &r.match_value, ctx))
        .map(|r| r.domain_id)
}

/// 域 curator 附加权限 1：本域页面发布（草稿 → published）。域未归档时生效；域归属为空时不授予 curator。
pub fn can_publish_page(kb_role: Role, domain_role: Option<&str>, domain_archived: bool) -> bool {
    kb_role >= Role::Admin || (!domain_archived && domain_role == Some("curator"))
}

/// 域 curator 附加权限 2：本域提案复核。KB Editor 及以上保留原有复核权，域 curator 只能在未归档本域复核。
pub fn can_review_proposal(kb_role: Role, domain_role: Option<&str>, domain_archived: bool) -> bool {
    kb_role >= Role::Editor || (!domain_archived && domain_role == Some("curator"))
}

/// 创建 / 编辑页面草稿：仅 KB Editor 及以上（域 curator 只额外获得审批权，不额外获得草稿编辑权）。
pub fn can_create_draft(kb_role: Role, _domain_role: Option<&str>, _domain_archived: bool) -> bool {
    kb_role >= Role::Editor
}

// ─────────────────────────────────────────────────────────────────────────────
// 域 CRUD 与归档
// ─────────────────────────────────────────────────────────────────────────────

fn is_unique_violation(err: &sqlx::Error) -> bool {
    matches!(err, sqlx::Error::Database(db) if db.is_unique_violation())
}

pub async fn create_domain(
    pool: &MySqlPool,
    kb_id: Uuid,
    name: &str,
    slug: Option<&str>,
    description: Option<&str>,
    color: Option<&str>,
    created_by: Uuid,
) -> AppResult<OntologyDomain> {
    let name = name.trim();
    if name.is_empty() {
        return Err(AppError::Validation("domain name cannot be empty".into()));
    }
    if name.chars().count() > 200 {
        return Err(AppError::Validation("domain name too long".into()));
    }
    let slug = effective_slug(name, slug)?;
    let id = Uuid::now_v7();
    let res = sqlx::query(
        "INSERT INTO ontology_domains (id, kb_id, name, slug, description, color, created_by)
         VALUES (?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(id)
    .bind(kb_id)
    .bind(name)
    .bind(&slug)
    .bind(description)
    .bind(color)
    .bind(created_by)
    .execute(pool)
    .await;
    if let Err(err) = res {
        if is_unique_violation(&err) {
            return Err(AppError::Conflict(format!(
                "domain slug '{slug}' already exists in this knowledge base"
            )));
        }
        return Err(err.into());
    }
    get(pool, kb_id, id).await?.ok_or(AppError::NotFound.into())
}

pub async fn get(pool: &MySqlPool, kb_id: Uuid, id: Uuid) -> AppResult<Option<OntologyDomain>> {
    Ok(sqlx::query_as(&format!(
        "SELECT {DOMAIN_COLUMNS} FROM ontology_domains WHERE id = ? AND kb_id = ?"
    ))
    .bind(id)
    .bind(kb_id)
    .fetch_optional(pool)
    .await?)
}

/// feed 显式域 key 解析（0077 §5.1）：先按归一化 slug 精确匹配，再按域名精确匹配。
/// 已归档的域不能作为新归属，解析不到返回 `None`。
pub async fn resolve_domain_by_key(
    pool: &MySqlPool,
    kb_id: Uuid,
    key: &str,
) -> AppResult<Option<OntologyDomain>> {
    let raw = key.trim();
    if raw.is_empty() {
        return Ok(None);
    }
    let slug = normalize_slug(raw);
    if !slug.is_empty() {
        let by_slug: Option<OntologyDomain> = sqlx::query_as(&format!(
            "SELECT {DOMAIN_COLUMNS} FROM ontology_domains WHERE kb_id = ? AND slug = ?"
        ))
        .bind(kb_id)
        .bind(&slug)
        .fetch_optional(pool)
        .await?;
        if let Some(domain) = by_slug {
            return Ok(domain.archived_at.is_none().then_some(domain));
        }
    }
    let by_name: Option<OntologyDomain> = sqlx::query_as(&format!(
        "SELECT {DOMAIN_COLUMNS} FROM ontology_domains WHERE kb_id = ? AND name = ?"
    ))
    .bind(kb_id)
    .bind(raw)
    .fetch_optional(pool)
    .await?;
    Ok(by_name.filter(|d| d.archived_at.is_none()))
}

pub async fn list(
    pool: &MySqlPool,
    kb_id: Uuid,
    include_archived: bool,
) -> AppResult<Vec<OntologyDomain>> {
    let filter = if include_archived {
        ""
    } else {
        " AND archived_at IS NULL"
    };
    Ok(sqlx::query_as(&format!(
        "SELECT {DOMAIN_COLUMNS} FROM ontology_domains WHERE kb_id = ?{filter}
         ORDER BY (archived_at IS NOT NULL) ASC, name ASC, slug ASC"
    ))
    .bind(kb_id)
    .fetch_all(pool)
    .await?)
}

pub async fn update_domain(
    pool: &MySqlPool,
    kb_id: Uuid,
    id: Uuid,
    name: Option<&str>,
    slug: Option<&str>,
    description: Option<&str>,
    color: Option<&str>,
) -> AppResult<Option<OntologyDomain>> {
    let Some(cur) = get(pool, kb_id, id).await? else {
        return Ok(None);
    };
    let next_name = match name.map(str::trim).filter(|s| !s.is_empty()) {
        Some(n) => n.to_string(),
        None => cur.name.clone(),
    };
    let next_slug = match slug {
        Some(s) => effective_slug(&next_name, Some(s))?,
        None => cur.slug.clone(),
    };
    let next_desc = description.map(str::to_string).or(cur.description.clone());
    let next_color = color.map(str::to_string).or(cur.color.clone());
    let res = sqlx::query(
        "UPDATE ontology_domains SET name = ?, slug = ?, description = ?, color = ?, updated_at = NOW(6)
         WHERE id = ? AND kb_id = ?",
    )
    .bind(&next_name)
    .bind(&next_slug)
    .bind(&next_desc)
    .bind(&next_color)
    .bind(id)
    .bind(kb_id)
    .execute(pool)
    .await;
    if let Err(err) = res {
        if is_unique_violation(&err) {
            return Err(AppError::Conflict(format!(
                "domain slug '{next_slug}' already exists in this knowledge base"
            )));
        }
        return Err(err.into());
    }
    get(pool, kb_id, id).await
}

pub async fn archive(pool: &MySqlPool, kb_id: Uuid, id: Uuid) -> AppResult<Option<OntologyDomain>> {
    sqlx::query(
        "UPDATE ontology_domains
         SET archived_at = COALESCE(archived_at, NOW(6)), updated_at = NOW(6)
         WHERE id = ? AND kb_id = ?",
    )
    .bind(id)
    .bind(kb_id)
    .execute(pool)
    .await?;
    get(pool, kb_id, id).await
}

pub async fn unarchive(pool: &MySqlPool, kb_id: Uuid, id: Uuid) -> AppResult<Option<OntologyDomain>> {
    sqlx::query(
        "UPDATE ontology_domains SET archived_at = NULL, updated_at = NOW(6)
         WHERE id = ? AND kb_id = ?",
    )
    .bind(id)
    .bind(kb_id)
    .execute(pool)
    .await?;
    get(pool, kb_id, id).await
}

async fn domain_archived_map(pool: &MySqlPool, kb_id: Uuid) -> AppResult<HashMap<Uuid, bool>> {
    let rows: Vec<(Uuid, Option<chrono::DateTime<chrono::Utc>>)> =
        sqlx::query_as("SELECT id, archived_at FROM ontology_domains WHERE kb_id = ?")
            .bind(kb_id)
            .fetch_all(pool)
            .await?;
    Ok(rows
        .into_iter()
        .map(|(id, at)| (id, at.is_some()))
        .collect())
}

fn is_archived_domain(archived: &HashMap<Uuid, bool>, domain_id: Option<Uuid>) -> bool {
    domain_id.is_some_and(|d| archived.get(&d).copied().unwrap_or(false))
}

// ─────────────────────────────────────────────────────────────────────────────
// 规则 CRUD 与 active_rules（归档域规则绝不出现）
// ─────────────────────────────────────────────────────────────────────────────

pub async fn add_rule(
    pool: &MySqlPool,
    kb_id: Uuid,
    domain_id: Uuid,
    match_kind: &str,
    match_value: &str,
    priority: i32,
) -> AppResult<OntologyDomainRule> {
    if !MATCH_KINDS.contains(&match_kind) {
        return Err(AppError::Validation(format!(
            "invalid match_kind '{match_kind}'; expected one of {}",
            MATCH_KINDS.join(", ")
        )));
    }
    let value = match_value.trim();
    if value.is_empty() || value.chars().count() > 200 {
        return Err(AppError::Validation(
            "match_value must be 1..=200 characters".into(),
        ));
    }
    let Some(domain) = get(pool, kb_id, domain_id).await? else {
        return Err(AppError::NotFound.into());
    };
    if domain.archived_at.is_some() {
        return Err(AppError::Validation(
            "cannot add rules to an archived domain".into(),
        ));
    }
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO ontology_domain_rules (id, domain_id, kb_id, match_kind, match_value, priority)
         VALUES (?, ?, ?, ?, ?, ?)",
    )
    .bind(id)
    .bind(domain_id)
    .bind(kb_id)
    .bind(match_kind)
    .bind(value)
    .bind(priority)
    .execute(pool)
    .await?;
    Ok(sqlx::query_as(&format!(
        "SELECT {RULE_COLUMNS} FROM ontology_domain_rules WHERE id = ?"
    ))
    .bind(id)
    .fetch_one(pool)
    .await?)
}

pub async fn list_rules(
    pool: &MySqlPool,
    kb_id: Uuid,
    domain_id: Option<Uuid>,
) -> AppResult<Vec<OntologyDomainRule>> {
    let rows = if let Some(did) = domain_id {
        sqlx::query_as(&format!(
            "SELECT {RULE_COLUMNS} FROM ontology_domain_rules WHERE kb_id = ? AND domain_id = ?
             ORDER BY priority ASC, created_at ASC, id ASC"
        ))
        .bind(kb_id)
        .bind(did)
        .fetch_all(pool)
        .await?
    } else {
        sqlx::query_as(&format!(
            "SELECT {RULE_COLUMNS} FROM ontology_domain_rules WHERE kb_id = ?
             ORDER BY priority ASC, created_at ASC, id ASC"
        ))
        .bind(kb_id)
        .fetch_all(pool)
        .await?
    };
    Ok(rows)
}

pub async fn delete_rule(
    pool: &MySqlPool,
    kb_id: Uuid,
    domain_id: Option<Uuid>,
    rule_id: Uuid,
) -> AppResult<bool> {
    let res = if let Some(did) = domain_id {
        sqlx::query(
            "DELETE FROM ontology_domain_rules WHERE id = ? AND kb_id = ? AND domain_id = ?",
        )
        .bind(rule_id)
        .bind(kb_id)
        .bind(did)
        .execute(pool)
        .await?
    } else {
        sqlx::query("DELETE FROM ontology_domain_rules WHERE id = ? AND kb_id = ?")
            .bind(rule_id)
            .bind(kb_id)
            .execute(pool)
            .await?
    };
    Ok(res.rows_affected() > 0)
}

/// 参与匹配的活跃规则：已排除归档域，按 `priority ASC, created_at ASC, id ASC` 排序（数值越小优先级越高）。
pub async fn active_rules(pool: &MySqlPool, kb_id: Uuid) -> AppResult<Vec<OntologyDomainRule>> {
    Ok(sqlx::query_as(&format!(
        "SELECT {} FROM ontology_domain_rules r
         JOIN ontology_domains d ON d.id = r.domain_id AND d.kb_id = r.kb_id
         WHERE r.kb_id = ? AND d.archived_at IS NULL
         ORDER BY r.priority ASC, r.created_at ASC, r.id ASC",
        RULE_COLUMNS
            .split(", ")
            .map(|c| format!("r.{c}"))
            .collect::<Vec<_>>()
            .join(", ")
    ))
    .bind(kb_id)
    .fetch_all(pool)
    .await?)
}

// ─────────────────────────────────────────────────────────────────────────────
// 域成员（curator / viewer）
// ─────────────────────────────────────────────────────────────────────────────

pub async fn upsert_member(
    pool: &MySqlPool,
    kb_id: Uuid,
    domain_id: Uuid,
    user_id: Uuid,
    role: &str,
    added_by: Uuid,
) -> AppResult<OntologyDomainMember> {
    if !MEMBER_ROLES.contains(&role) {
        return Err(AppError::Validation(
            "domain member role must be 'viewer' or 'curator'".into(),
        ));
    }
    if get(pool, kb_id, domain_id).await?.is_none() {
        return Err(AppError::NotFound.into());
    }
    sqlx::query(
        "INSERT INTO ontology_domain_members (domain_id, kb_id, user_id, role, added_by)
         VALUES (?, ?, ?, ?, ?)
         ON DUPLICATE KEY UPDATE role = VALUES(role), added_by = VALUES(added_by)",
    )
    .bind(domain_id)
    .bind(kb_id)
    .bind(user_id)
    .bind(role)
    .bind(added_by)
    .execute(pool)
    .await?;
    Ok(sqlx::query_as(
        "SELECT domain_id, kb_id, user_id, role, added_by, added_at
         FROM ontology_domain_members WHERE domain_id = ? AND user_id = ?",
    )
    .bind(domain_id)
    .bind(user_id)
    .fetch_one(pool)
    .await?)
}

pub async fn remove_member(
    pool: &MySqlPool,
    kb_id: Uuid,
    domain_id: Uuid,
    user_id: Uuid,
) -> AppResult<bool> {
    let res = sqlx::query(
        "DELETE FROM ontology_domain_members WHERE domain_id = ? AND kb_id = ? AND user_id = ?",
    )
    .bind(domain_id)
    .bind(kb_id)
    .bind(user_id)
    .execute(pool)
    .await?;
    Ok(res.rows_affected() > 0)
}

pub async fn list_members(
    pool: &MySqlPool,
    kb_id: Uuid,
    domain_id: Uuid,
) -> AppResult<Vec<DomainMemberView>> {
    Ok(sqlx::query_as(
        "SELECT m.user_id, u.email, u.display_name, m.role, m.added_at
         FROM ontology_domain_members m
         JOIN users u ON u.id = m.user_id
         WHERE m.kb_id = ? AND m.domain_id = ?
         ORDER BY m.role ASC, u.email ASC",
    )
    .bind(kb_id)
    .bind(domain_id)
    .fetch_all(pool)
    .await?)
}

pub async fn domain_role(
    pool: &MySqlPool,
    kb_id: Uuid,
    domain_id: Uuid,
    user_id: Uuid,
) -> AppResult<Option<String>> {
    let row: Option<(String,)> = sqlx::query_as(
        "SELECT role FROM ontology_domain_members
         WHERE kb_id = ? AND domain_id = ? AND user_id = ?",
    )
    .bind(kb_id)
    .bind(domain_id)
    .bind(user_id)
    .fetch_optional(pool)
    .await?;
    Ok(row.map(|r| r.0))
}

// ─────────────────────────────────────────────────────────────────────────────
// 对象归属（表 / 模式 / 本体元素）与标签
// ─────────────────────────────────────────────────────────────────────────────

pub async fn get_object(
    pool: &MySqlPool,
    kb_id: Uuid,
    target_kind: &str,
    target_key: &str,
) -> AppResult<Option<DomainObjectAssignment>> {
    Ok(sqlx::query_as(&format!(
        "SELECT {OBJECT_COLUMNS} FROM ontology_domain_objects
         WHERE kb_id = ? AND target_kind = ? AND target_key = ?"
    ))
    .bind(kb_id)
    .bind(target_kind)
    .bind(target_key)
    .fetch_optional(pool)
    .await?)
}

async fn upsert_object_inner(
    pool: &MySqlPool,
    kb_id: Uuid,
    target_kind: &str,
    target_key: &str,
    domain_id: Option<Uuid>,
    tags: Option<&Value>,
    assigned_by: &str,
    updated_by: Option<Uuid>,
) -> AppResult<DomainObjectAssignment> {
    if !TARGET_KINDS.contains(&target_kind) {
        return Err(AppError::Validation(format!(
            "invalid target_kind '{target_kind}'"
        )));
    }
    let key = target_key.trim();
    if key.is_empty() || key.chars().count() > 500 {
        return Err(AppError::Validation(
            "target_key must be 1..=500 characters".into(),
        ));
    }
    if let Some(did) = domain_id {
        let Some(d) = get(pool, kb_id, did).await? else {
            return Err(AppError::Validation(
                "target domain does not belong to this knowledge base".into(),
            ));
        };
        if d.archived_at.is_some() {
            return Err(AppError::Validation(
                "cannot assign new objects to an archived domain".into(),
            ));
        }
    }
    let tags_json: Option<Value> = match tags {
        Some(t) if !t.is_null() => {
            let canonical = canonical_tag_strings(t);
            if canonical.is_empty() {
                Some(json!([]))
            } else {
                Some(json!(canonical))
            }
        }
        _ => None,
    };
    sqlx::query(
        "INSERT INTO ontology_domain_objects
            (kb_id, target_kind, target_key, domain_id, tags, assigned_by, updated_by)
         VALUES (?, ?, ?, ?, ?, ?, ?)
         ON DUPLICATE KEY UPDATE
            domain_id = VALUES(domain_id),
            tags = COALESCE(VALUES(tags), tags),
            assigned_by = VALUES(assigned_by),
            updated_by = VALUES(updated_by),
            updated_at = NOW(6)",
    )
    .bind(kb_id)
    .bind(target_kind)
    .bind(key)
    .bind(domain_id)
    .bind(tags_json)
    .bind(assigned_by)
    .bind(updated_by)
    .execute(pool)
    .await?;
    get_object(pool, kb_id, target_kind, key)
        .await?
        .ok_or(AppError::NotFound.into())
}

pub async fn upsert_object_assignment(
    pool: &MySqlPool,
    kb_id: Uuid,
    target_kind: &str,
    target_key: &str,
    domain_id: Option<Uuid>,
    tags: Option<&Value>,
    updated_by: Uuid,
) -> AppResult<DomainObjectAssignment> {
    upsert_object_inner(
        pool,
        kb_id,
        target_kind,
        target_key,
        domain_id,
        tags,
        "person",
        Some(updated_by),
    )
    .await
}

pub async fn list_objects(
    pool: &MySqlPool,
    kb_id: Uuid,
    domain_id: Option<Uuid>,
    target_kind: Option<&str>,
) -> AppResult<Vec<DomainObjectAssignment>> {
    let mut qb = QueryBuilder::new(format!("SELECT {OBJECT_COLUMNS} FROM ontology_domain_objects WHERE kb_id = "));
    qb.push_bind(kb_id);
    if let Some(did) = domain_id {
        qb.push(" AND domain_id = ").push_bind(did);
    }
    if let Some(tk) = target_kind {
        if !TARGET_KINDS.contains(&tk) {
            return Err(AppError::Validation(format!(
                "invalid target_kind '{tk}'"
            )));
        }
        qb.push(" AND target_kind = ").push_bind(tk);
    }
    qb.push(" ORDER BY target_kind ASC, target_key ASC");
    Ok(qb
        .build_query_as::<DomainObjectAssignment>()
        .fetch_all(pool)
        .await?)
}

/// 按 (target_kind, target_key) 批量查对象归属（检索 / 图谱过滤用）。
pub async fn domain_map_for_targets(
    pool: &MySqlPool,
    kb_id: Uuid,
    target_kind: &str,
    target_keys: &[String],
) -> AppResult<HashMap<String, Uuid>> {
    if target_keys.is_empty() {
        return Ok(HashMap::new());
    }
    let mut qb = QueryBuilder::new(
        "SELECT target_key, domain_id FROM ontology_domain_objects WHERE kb_id = ",
    );
    qb.push_bind(kb_id);
    qb.push(" AND target_kind = ").push_bind(target_kind);
    qb.push(" AND target_key IN (");
    let mut sep = qb.separated(", ");
    for k in target_keys {
        sep.push_bind(k);
    }
    qb.push(") AND domain_id IS NOT NULL");
    let rows: Vec<(String, Option<Uuid>)> = qb.build_query_as().fetch_all(pool).await?;
    Ok(rows
        .into_iter()
        .filter_map(|(k, d)| d.map(|d| (k, d)))
        .collect())
}

/// 在传入的库上为 Snippets 之外的检索目标（table / schema / entity_type / relation_type / attribute_type）
/// 解析候选域集合：`query` 先走 `tag_key` / `tag_value` / `ontology_key` 精确命中，再叠加显式归属。
pub async fn matching_domain_ids_for_query(
    pool: &MySqlPool,
    kb_id: Uuid,
    query: &str,
) -> AppResult<Vec<Uuid>> {
    let rules = active_rules(pool, kb_id).await?;
    let mut out = Vec::new();
    for r in &rules {
        if matches!(r.match_kind.as_str(), "tag_key" | "tag_value" | "ontology_key")
            && (r.match_value == query
                || query.split_whitespace().any(|w| w == r.match_value))
        {
            if !out.contains(&r.domain_id) {
                out.push(r.domain_id);
            }
        }
    }
    Ok(out)
}

// ─────────────────────────────────────────────────────────────────────────────
// 全量重归：Snippets + 本体元素 + 表 + 模式（归档域原归属一律保留）
// ─────────────────────────────────────────────────────────────────────────────

pub async fn reconcile_kb(pool: &MySqlPool, kb_id: Uuid) -> AppResult<ReconcileSummary> {
    reconcile_snippets_inner(pool, kb_id, None).await?;
    reconcile_elements_inner(pool, kb_id).await?;
    reconcile_tables_schemas(pool, kb_id).await
}

/// 来源元数据（catalog / tags）写入或同步后的收尾钩子：按规则把表与模式归入未归档域
/// （0077 §5.3）；归档域的原归属保留，不抢回。
pub async fn reconcile_tables_schemas(
    pool: &MySqlPool,
    kb_id: Uuid,
) -> AppResult<ReconcileSummary> {
    reconcile_tables_schemas_inner(pool, kb_id).await
}

/// 同步链路收尾钩子：只重归该来源下的活 Snippets；归档域的原归属保留，不抢回。
/// feed 显式给出 `domain_key` 的条目是显式归属，规则不覆盖（0077 §5.1）。
pub async fn reconcile_source_snippets(
    pool: &MySqlPool,
    kb_id: Uuid,
    source_id: Uuid,
) -> AppResult<usize> {
    let rules = active_rules(pool, kb_id).await?;
    if rules.is_empty() {
        return Ok(0);
    }
    let archived = domain_archived_map(pool, kb_id).await?;
    let rows: Vec<(Uuid, Option<Uuid>, Option<String>, Option<Value>, Option<String>, Option<Value>)> =
        sqlx::query_as(
            "SELECT s.id, s.domain_id, s.domain_key, s.tags, s.owner, src.config
             FROM snippets s
             JOIN sources src ON src.id = s.source_id AND src.kb_id = s.kb_id
             JOIN documents d ON d.id = s.document_id AND d.kb_id = s.kb_id
             WHERE s.kb_id = ? AND s.source_id = ?
               AND d.deleted_at IS NULL AND d.missing_since IS NULL",
        )
        .bind(kb_id)
        .bind(source_id)
        .fetch_all(pool)
        .await?;

    let mut n = 0;
    for (id, cur_domain, domain_key, tags, owner, config) in rows {
        if domain_key.is_some() {
            continue;
        }
        if is_archived_domain(&archived, cur_domain) {
            continue;
        }
        let mut tag_set: BTreeSet<String> = canonical_tag_strings(
            &tags.clone().unwrap_or(Value::Null),
        )
        .into_iter()
        .collect();
        let cfg = config.unwrap_or(Value::Null);
        if let Some(cfg_tags) = cfg.get("tags") {
            for t in canonical_tag_strings(cfg_tags) {
                tag_set.insert(t);
            }
        }
        let mut ctx = MatchContext {
            tags: tag_strings_value(&tag_set),
            schema: None,
            table: None,
            ontology_key: None,
        };
        if let Some(cat) = cfg.get("catalog").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
            tag_set.insert(format!("catalog:{cat}"));
            ctx.schema = Some(cat.to_string());
        }
        if let Some(sc) = cfg.get("schema").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
            ctx.schema = Some(sc.to_string());
        }
        if let Some(o) = owner.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            tag_set.insert(format!("owner:{o}"));
        }
        ctx.tags = tag_strings_value(&tag_set);
        if let Some(did) = match_domain(&rules, &ctx) {
            if Some(did) == cur_domain {
                continue;
            }
            sqlx::query("UPDATE snippets SET domain_id = ? WHERE id = ? AND kb_id = ?")
                .bind(did)
                .bind(id)
                .bind(kb_id)
                .execute(pool)
                .await?;
            n += 1;
        }
    }
    Ok(n)
}

async fn reconcile_snippets_inner(
    pool: &MySqlPool,
    kb_id: Uuid,
    _all: Option<Uuid>,
) -> AppResult<usize> {
    let source_ids: Vec<(Uuid,)> =
        sqlx::query_as("SELECT DISTINCT source_id FROM snippets WHERE kb_id = ?")
            .bind(kb_id)
            .fetch_all(pool)
            .await?;
    let mut total = 0;
    for (sid,) in source_ids {
        total += reconcile_source_snippets(pool, kb_id, sid).await?;
    }
    Ok(total)
}

async fn reconcile_elements_inner(pool: &MySqlPool, kb_id: Uuid) -> AppResult<usize> {
    let rules = active_rules(pool, kb_id).await?;
    if rules.is_empty() {
        return Ok(0);
    }
    let archived = domain_archived_map(pool, kb_id).await?;
    let mut objects: HashMap<(String, String), DomainObjectAssignment> = HashMap::new();
    for row in list_objects(pool, kb_id, None, None).await? {
        if matches!(
            row.target_kind.as_str(),
            "entity_type" | "relation_type" | "attribute_type"
        ) {
            objects.insert((row.target_kind.clone(), row.target_key.clone()), row);
        }
    }
    let mut keys: BTreeSet<(String, String)> = objects.keys().cloned().collect();
    let et_keys: Vec<(String,)> =
        sqlx::query_as("SELECT `key` FROM entity_types WHERE kb_id = ?")
            .bind(kb_id)
            .fetch_all(pool)
            .await?;
    for (k,) in et_keys {
        keys.insert(("entity_type".to_string(), k));
    }
    let rt_keys: Vec<(String, String)> =
        sqlx::query_as("SELECT `key`, kind FROM relation_types WHERE kb_id = ?")
            .bind(kb_id)
            .fetch_all(pool)
            .await?;
    for (k, kind) in rt_keys {
        let tk = if kind == "attribute" {
            "attribute_type"
        } else {
            "relation_type"
        };
        keys.insert((tk.to_string(), k));
    }

    let mut changed = 0;
    for (target_kind, key) in keys {
        let cur = objects.get(&(target_kind.clone(), key.clone()));
        let cur_domain = cur.and_then(|c| c.domain_id);
        if is_archived_domain(&archived, cur_domain) {
            continue;
        }
        let tags_val = cur
            .as_ref()
            .and_then(|c| c.tags.clone())
            .unwrap_or(Value::Null);
        let ctx = MatchContext {
            tags: tag_strings_value(
                &canonical_tag_strings(&tags_val).into_iter().collect(),
            ),
            schema: None,
            table: None,
            ontology_key: Some(key.clone()),
        };
        if let Some(did) = match_domain(&rules, &ctx) {
            if Some(did) == cur_domain {
                continue;
            }
            let keep_tags = cur.as_ref().and_then(|c| c.tags.as_ref());
            upsert_object_inner(
                pool,
                kb_id,
                &target_kind,
                &key,
                Some(did),
                keep_tags,
                "rule",
                None,
            )
            .await?;
            changed += 1;
        }
    }
    Ok(changed)
}

async fn reconcile_tables_schemas_inner(
    pool: &MySqlPool,
    kb_id: Uuid,
) -> AppResult<ReconcileSummary> {
    let rules = active_rules(pool, kb_id).await?;
    let archived = domain_archived_map(pool, kb_id).await?;
    let objects = list_objects(pool, kb_id, None, None).await?;

    #[derive(Default, Clone)]
    struct Meta {
        schema: Option<String>,
        table: Option<String>,
        tags: BTreeSet<String>,
    }

    fn merge_source_meta(meta: &mut Meta, config: &Value, extra_tags: &Value) {
        for t in canonical_tag_strings(extra_tags) {
            meta.tags.insert(t);
        }
        if let Some(t) = config.get("tags") {
            for x in canonical_tag_strings(t) {
                meta.tags.insert(x);
            }
        }
        if let Some(cat) = config
            .get("catalog")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            meta.tags.insert(format!("catalog:{cat}"));
            if meta.schema.is_none() {
                meta.schema = Some(cat.to_string());
            }
        }
        if let Some(sc) = config
            .get("schema")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            meta.schema = Some(sc.to_string());
        }
    }

    let mut sources_by_name: HashMap<String, Value> = HashMap::new();
    let src_rows: Vec<(String, Option<Value>)> =
        sqlx::query_as("SELECT name, config FROM sources WHERE kb_id = ?")
            .bind(kb_id)
            .fetch_all(pool)
            .await?;
    let mut schemas_from_sources: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    for (name, cfg) in src_rows {
        let cfg_v = cfg.unwrap_or(Value::Null);
        let schema_name = cfg_v
            .get("schema")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                cfg_v
                    .get("catalog")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            })
            .map(str::to_string);
        if let Some(s) = schema_name {
            schemas_from_sources
                .entry(s)
                .or_default()
                .push(cfg_v.clone());
        }
        sources_by_name.insert(name, cfg_v);
    }

    let mut tables: BTreeMap<String, Meta> = BTreeMap::new();
    let mut schemas: BTreeMap<String, Meta> = BTreeMap::new();
    for (sname, cfgs) in &schemas_from_sources {
        let entry = schemas.entry(sname.clone()).or_default();
        entry.schema = Some(sname.clone());
        for cfg in cfgs {
            merge_source_meta(entry, cfg, &Value::Null);
        }
    }

    // 1) 已有对象行（含人工标签）：表与模式候选都纳入，归档域归属保留
    for obj in &objects {
        match obj.target_kind.as_str() {
            "table" => {
                let (sc, tb) = split_table_ref(&obj.target_key);
                let entry = tables.entry(obj.target_key.clone()).or_default();
                entry.table = Some(tb);
                if sc.is_some() {
                    entry.schema = sc.clone();
                }
                if let Some(t) = &obj.tags {
                    for x in canonical_tag_strings(t) {
                        entry.tags.insert(x);
                    }
                }
            }
            "schema" => {
                let entry = schemas.entry(obj.target_key.clone()).or_default();
                entry.schema = Some(obj.target_key.clone());
                if let Some(t) = &obj.tags {
                    for x in canonical_tag_strings(t) {
                        entry.tags.insert(x);
                    }
                }
            }
            _ => {}
        }
    }

    // 2) 挂载数据源生成的 schema 文档：`## schema.table` 二级标题是表，正文 tags 是来源标签
    let doc_rows: Vec<(Option<Value>, Option<Value>, String)> = sqlx::query_as(
        "SELECT DISTINCT d.tags, src.config, c.text
         FROM chunks c
         JOIN documents d ON d.id = c.document_id AND d.kb_id = c.kb_id
         JOIN sources src ON src.id = d.source_id AND src.kb_id = d.kb_id
         WHERE c.kb_id = ? AND c.superseded_at IS NULL
           AND src.kind = 'folder' AND src.name = 'Data schemas'
           AND d.external_key LIKE 'datasource:%:schema'
           AND d.deleted_at IS NULL",
    )
    .bind(kb_id)
    .fetch_all(pool)
    .await?;
    for (doc_tags, cfg, text) in doc_rows {
        let cfg_v = cfg.unwrap_or(Value::Null);
        let dt = doc_tags.unwrap_or(Value::Null);
        for line in text.lines() {
            let Some(h) = line.trim().strip_prefix("## ") else {
                continue;
            };
            let name = h.trim();
            if name.is_empty() || name.starts_with('#') {
                continue;
            }
            let (sc, tb) = split_table_ref(name);
            let key = match &sc {
                Some(s) => format!("{s}.{tb}"),
                None => tb.clone(),
            };
            let entry = tables.entry(key).or_default();
            entry.table = Some(tb);
            if entry.schema.is_none() {
                entry.schema = sc.clone();
            }
            merge_source_meta(entry, &cfg_v, &dt);
            if let Some(s) = sc {
                let s_entry = schemas.entry(s.clone()).or_default();
                s_entry.schema = Some(s);
                merge_source_meta(s_entry, &cfg_v, &dt);
            }
        }
    }

    // 3) concept_mappings.table_name 提供表名清单（含库表来源的 config.tags）
    let maps: Vec<(String, String)> = sqlx::query_as(
        "SELECT table_name, COALESCE(source, '') FROM concept_mappings WHERE kb_id = ? AND table_name IS NOT NULL",
    )
    .bind(kb_id)
    .fetch_all(pool)
    .await?;
    for (tname, src_name) in maps {
        let tname = tname.trim();
        if tname.is_empty() {
            continue;
        }
        let (sc, tb) = split_table_ref(tname);
        let key = match &sc {
            Some(s) => format!("{s}.{tb}"),
            None => tb.clone(),
        };
        let entry = tables.entry(key).or_default();
        entry.table = Some(tb);
        if entry.schema.is_none() {
            entry.schema = sc.clone();
        }
        if let Some(cfg) = sources_by_name.get(&src_name) {
            merge_source_meta(entry, cfg, &Value::Null);
            if let Some(s) = sc {
                let s_entry = schemas.entry(s.clone()).or_default();
                s_entry.schema = Some(s);
                merge_source_meta(s_entry, cfg, &Value::Null);
            }
        }
    }

    let mut summary = ReconcileSummary::default();
    for (sname, meta) in &schemas {
        let cur = get_object(pool, kb_id, "schema", sname).await?;
        if is_archived_domain(&archived, cur.as_ref().and_then(|c| c.domain_id)) {
            continue;
        }
        let cur_domain = cur.as_ref().and_then(|c| c.domain_id);
        let ctx = MatchContext {
            tags: tag_strings_value(&meta.tags),
            schema: Some(sname.clone()),
            table: None,
            ontology_key: None,
        };
        if let Some(did) = match_domain(&rules, &ctx) {
            if Some(did) == cur_domain {
                continue;
            }
            let tag_val = tag_strings_value(&meta.tags);
            upsert_object_inner(
                pool,
                kb_id,
                "schema",
                sname,
                Some(did),
                Some(&tag_val),
                "rule",
                None,
            )
            .await?;
            summary.schemas += 1;
        }
    }

    for (tkey, meta) in &tables {
        let cur = get_object(pool, kb_id, "table", tkey).await?;
        if is_archived_domain(&archived, cur.as_ref().and_then(|c| c.domain_id)) {
            continue;
        }
        let cur_domain = cur.as_ref().and_then(|c| c.domain_id);
        let ctx = MatchContext {
            tags: tag_strings_value(&meta.tags),
            schema: meta.schema.clone(),
            table: meta.table.clone(),
            ontology_key: None,
        };
        if let Some(did) = match_domain(&rules, &ctx) {
            if Some(did) == cur_domain {
                continue;
            }
            let tag_val = tag_strings_value(&meta.tags);
            upsert_object_inner(
                pool,
                kb_id,
                "table",
                tkey,
                Some(did),
                Some(&tag_val),
                "rule",
                None,
            )
            .await?;
            summary.tables += 1;
        }
    }

    summary.snippets = reconcile_snippets_inner(pool, kb_id, None).await?;
    summary.elements = reconcile_elements_inner(pool, kb_id).await?;
    Ok(summary)
}

/// `schema.table` 拆分为 `(Option<schema>, table)`，去掉反引号/双引号。
pub fn split_table_ref(raw: &str) -> (Option<String>, String) {
    let clean: String = raw
        .trim()
        .chars()
        .filter(|c| *c != '`' && *c != '"')
        .collect();
    if let Some(idx) = clean.rfind('.') {
        let sc = clean[..idx].trim();
        let tb = clean[idx + 1..].trim();
        if !sc.is_empty() && !tb.is_empty() {
            return (Some(sc.to_string()), tb.to_string());
        }
    }
    (None, clean)
}

/// 新建 / 采纳本体元素后调用：仅按规则为它匹配一个未归档域并写入对象归属；不匹配则留空。
pub async fn assign_element_by_key(
    pool: &MySqlPool,
    kb_id: Uuid,
    key: &str,
) -> AppResult<Option<Uuid>> {
    let target_kind: Option<String> = {
        let found: Option<(String,)> =
            sqlx::query_as("SELECT `key` FROM entity_types WHERE kb_id = ? AND `key` = ?")
                .bind(kb_id)
                .bind(key)
                .fetch_optional(pool)
                .await?;
        if found.is_some() {
            Some("entity_type".to_string())
        } else {
            let rel: Option<(String,)> =
                sqlx::query_as("SELECT kind FROM relation_types WHERE kb_id = ? AND `key` = ?")
                    .bind(kb_id)
                    .bind(key)
                    .fetch_optional(pool)
                    .await?;
            rel.map(|(k,)| {
                if k == "attribute" {
                    "attribute_type".to_string()
                } else {
                    "relation_type".to_string()
                }
            })
        }
    };
    let Some(tk) = target_kind else {
        return Ok(None);
    };
    let cur = get_object(pool, kb_id, &tk, key).await?;
    if let Some(c) = &cur {
        if let Some(did) = c.domain_id {
            let archived = domain_archived_map(pool, kb_id).await?;
            if archived.get(&did).copied().unwrap_or(false) {
                return Ok(Some(did));
            }
        }
    }
    let rules = active_rules(pool, kb_id).await?;
    if rules.is_empty() {
        return Ok(None);
    }
    let tags_val = cur
        .as_ref()
        .and_then(|c| c.tags.clone())
        .unwrap_or(Value::Null);
    let ctx = MatchContext {
        tags: tag_strings_value(
            &canonical_tag_strings(&tags_val).into_iter().collect(),
        ),
        schema: None,
        table: None,
        ontology_key: Some(key.to_string()),
    };
    let Some(did) = match_domain(&rules, &ctx) else {
        return Ok(cur.as_ref().and_then(|c| c.domain_id));
    };
    upsert_object_inner(
        pool,
        kb_id,
        &tk,
        key,
        Some(did),
        Some(&tags_val),
        "rule",
        None,
    )
    .await?;
    Ok(Some(did))
}

/// 批量版 [`assign_element_by_key`]：OWL 导入、场景包装入一次建几十上百个元素时用。
/// 规则、归档映射与既有归属各只读一次，不逐条查库；语义与单条版一致——
/// 已有归属且该域已归档时保留不动，规则命中才写。
///
/// `targets` 是 `(target_kind, key)`：`entity_type` / `relation_type` / `attribute_type`。
pub async fn assign_elements(
    pool: &MySqlPool,
    kb_id: Uuid,
    targets: &[(String, String)],
) -> AppResult<usize> {
    if targets.is_empty() {
        return Ok(0);
    }
    let rules = active_rules(pool, kb_id).await?;
    if rules.is_empty() {
        return Ok(0);
    }
    let archived = domain_archived_map(pool, kb_id).await?;
    let mut objects: HashMap<(String, String), DomainObjectAssignment> = HashMap::new();
    for row in list_objects(pool, kb_id, None, None).await? {
        objects.insert((row.target_kind.clone(), row.target_key.clone()), row);
    }
    let mut changed = 0;
    for (target_kind, key) in targets {
        let cur = objects.get(&(target_kind.clone(), key.clone()));
        let cur_domain = cur.and_then(|c| c.domain_id);
        if is_archived_domain(&archived, cur_domain) {
            continue;
        }
        let tags_val = cur
            .and_then(|c| c.tags.clone())
            .unwrap_or(Value::Null);
        let ctx = MatchContext {
            tags: tag_strings_value(
                &canonical_tag_strings(&tags_val).into_iter().collect(),
            ),
            schema: None,
            table: None,
            ontology_key: Some(key.clone()),
        };
        let Some(did) = match_domain(&rules, &ctx) else {
            continue;
        };
        if Some(did) == cur_domain {
            continue;
        }
        upsert_object_inner(
            pool,
            kb_id,
            target_kind,
            key,
            Some(did),
            cur.and_then(|c| c.tags.as_ref()),
            "rule",
            None,
        )
        .await?;
        changed += 1;
    }
    Ok(changed)
}

/// 推断一条 open 提案归属的域（用于 curator「仅本域提案」复核判定）。
/// 优先按提案关联的本体元素已有归属判定；元素尚未落库时按规则匹配 ontology_key / 标签。
pub async fn proposal_domain(
    pool: &MySqlPool,
    kb_id: Uuid,
    section: &str,
    key: &str,
    payload: &Value,
) -> AppResult<Option<Uuid>> {
    let mut candidates: Vec<String> = Vec::new();
    let push = |c: &mut Vec<String>, v: Option<&str>| {
        if let Some(v) = v.map(str::trim).filter(|s| !s.is_empty()) {
            if !c.iter().any(|x| x == v) {
                c.push(v.to_string());
            }
        }
    };
    push(&mut candidates, Some(key));
    for field in ["key", "target_key", "class_key", "relation_key", "predicate", "domain_key"] {
        push(
            &mut candidates,
            payload.get(field).and_then(Value::as_str),
        );
    }
    for field in ["domain", "domains", "range"] {
        if let Some(arr) = payload.get(field).and_then(Value::as_array) {
            for item in arr {
                push(&mut candidates, item.as_str());
            }
        } else {
            push(&mut candidates, payload.get(field).and_then(Value::as_str));
        }
    }
    let _ = section;

    let archived = domain_archived_map(pool, kb_id).await?;
    let mut fallback_archived: Option<Uuid> = None;
    for cand in &candidates {
        for tk in ["entity_type", "relation_type", "attribute_type"] {
            if let Some(obj) = get_object(pool, kb_id, tk, cand).await? {
                if let Some(did) = obj.domain_id {
                    if !archived.get(&did).copied().unwrap_or(false) {
                        return Ok(Some(did));
                    }
                    fallback_archived.get_or_insert(did);
                }
            }
        }
    }

    let rules = active_rules(pool, kb_id).await?;
    if rules.is_empty() {
        return Ok(fallback_archived);
    }
    let tags_val = payload.get("tags").cloned().unwrap_or(Value::Null);
    for cand in &candidates {
        let ctx = MatchContext {
            tags: tags_val.clone(),
            schema: None,
            table: None,
            ontology_key: Some(cand.clone()),
        };
        if let Some(did) = match_domain(&rules, &ctx) {
            return Ok(Some(did));
        }
    }
    Ok(fallback_archived)
}

/// 某业务域下可被检索引用的文档 ID 集合：
/// - 该域下的活 snippets 对应文档；
/// - 该域下处于 published 状态且未删除页面**已发布物化**的文档（编辑回 draft 期间仍指向旧发布版）。
pub async fn document_ids_for_domain(
    pool: &MySqlPool,
    kb_id: Uuid,
    domain_id: Uuid,
) -> AppResult<Vec<Uuid>> {
    let snippet_docs: Vec<(Uuid,)> = sqlx::query_as(
        "SELECT DISTINCT s.document_id
         FROM snippets s
         JOIN documents d ON d.id = s.document_id AND d.kb_id = s.kb_id
         WHERE s.kb_id = ? AND s.domain_id = ?
           AND d.deleted_at IS NULL AND d.missing_since IS NULL",
    )
    .bind(kb_id)
    .bind(domain_id)
    .fetch_all(pool)
    .await?;
    let mut ids: Vec<Uuid> = snippet_docs.into_iter().map(|(id,)| id).collect();

    let page_ids: Vec<(Uuid,)> = sqlx::query_as(
        "SELECT id FROM ontology_pages
         WHERE kb_id = ? AND domain_id = ? AND published_at IS NOT NULL AND deleted_at IS NULL",
    )
    .bind(kb_id)
    .bind(domain_id)
    .fetch_all(pool)
    .await?;
    if !page_ids.is_empty() {
        let keys: Vec<String> = page_ids
            .into_iter()
            .map(|(id,)| crate::pages::materialized_external_key(id))
            .collect();
        let mut qb = QueryBuilder::new(
            "SELECT id FROM documents WHERE kb_id = ",
        );
        qb.push_bind(kb_id)
            .push(" AND deleted_at IS NULL AND external_key IN (");
        let mut sep = qb.separated(", ");
        for k in &keys {
            sep.push_bind(k);
        }
        qb.push(")");
        let page_docs: Vec<(Uuid,)> = qb.build_query_as().fetch_all(pool).await?;
        ids.extend(page_docs.into_iter().map(|(id,)| id));
    }
    ids.sort();
    ids.dedup();
    Ok(ids)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(kind: &str, val: &str, priority: i32, domain: Uuid) -> OntologyDomainRule {
        OntologyDomainRule {
            id: Uuid::now_v7(),
            domain_id: domain,
            kb_id: Uuid::now_v7(),
            match_kind: kind.to_string(),
            match_value: val.to_string(),
            priority,
            created_at: chrono::Utc::now(),
        }
    }

    #[test]
    fn slug_normalization_handles_case_and_non_ascii() {
        assert_eq!(normalize_slug("Finance & Risk"), "finance-risk");
        assert_eq!(normalize_slug("  Data__Platform  "), "data-platform");
        assert_eq!(effective_slug("Finance", None).unwrap(), "finance");
        assert_eq!(
            effective_slug("数据平台", None).unwrap().len(),
            "domain-12345678".len()
        );
        assert!(effective_slug("x", Some("!!!")).is_err());
        assert_eq!(effective_slug("x", Some("My Domain")).unwrap(), "my-domain");
    }

    #[test]
    fn tag_key_and_tag_value_match_colon_and_plain_tags() {
        let tags = json!(["domain:finance", "pii"]);
        let ctx = MatchContext::from_tag_strings(
            &["domain:finance".to_string(), "pii".to_string()],
        );
        assert!(rule_matches("tag_key", "domain", &ctx));
        assert!(rule_matches("tag_value", "finance", &ctx));
        assert!(rule_matches("tag_value", "domain:finance", &ctx));
        assert!(rule_matches("tag_key", "pii", &ctx));
        assert!(rule_matches("tag_value", "pii", &ctx));
        assert!(!rule_matches("tag_key", "finance", &ctx));
        assert!(!rule_matches("tag_value", "domain", &ctx));
        assert!(tags.is_array());
    }

    #[test]
    fn prefix_and_ontology_key_rules_are_distinct() {
        let ctx = MatchContext {
            schema: Some("warehouse_mart".into()),
            table: Some("fact_orders_daily".into()),
            ontology_key: Some("FinanceOrder".into()),
            ..Default::default()
        };
        assert!(rule_matches("table_prefix", "fact_", &ctx));
        assert!(!rule_matches("table_prefix", "warehouse", &ctx));
        assert!(rule_matches("schema_prefix", "warehouse", &ctx));
        assert!(rule_matches("ontology_key", "FinanceOrder", &ctx));
        assert!(!rule_matches("ontology_key", "Finance", &ctx));
    }

    #[test]
    fn priority_picks_lowest_number_first() {
        let d_hi = Uuid::now_v7();
        let d_lo = Uuid::now_v7();
        let mut rules = vec![
            rule("tag_key", "domain", 100, d_lo),
            rule("tag_value", "finance", 10, d_hi),
        ];
        rules.sort_by_key(|r| r.priority);
        let ctx = MatchContext::from_tag_strings(&["domain:finance".to_string()]);
        assert_eq!(match_domain(&rules, &ctx), Some(d_hi));
        let non_matching = [rule("tag_value", "retail", 1, d_lo)];
        assert_eq!(match_domain(&non_matching, &ctx), None);
    }

    #[test]
    fn curator_permissions_never_bypass_kb_role_and_archive() {
        // 域归档后 curator 失效
        assert!(!can_publish_page(Role::Viewer, Some("curator"), true));
        assert!(!can_review_proposal(Role::Viewer, Some("curator"), true));
        // 未归档 curator 仅有两项附加审批权，草稿编辑仍需 KB Editor；普通域 viewer / 非成员没有审批权
        assert!(can_create_draft(Role::Editor, None, false));
        assert!(!can_create_draft(Role::Viewer, Some("curator"), false));
        assert!(can_publish_page(Role::Viewer, Some("curator"), false));
        assert!(can_review_proposal(Role::Viewer, Some("curator"), false));
        assert!(!can_publish_page(Role::Viewer, Some("viewer"), false));
        assert!(!can_review_proposal(Role::Viewer, Some("viewer"), false));
        assert!(!can_publish_page(Role::Editor, Some("viewer"), false));
        assert!(!can_publish_page(Role::Editor, None, false));
        // KB 原生角色权限不被降级
        assert!(can_publish_page(Role::Admin, None, true));
        assert!(can_review_proposal(Role::Editor, None, true));
        assert!(!can_review_proposal(Role::Viewer, None, false));
    }

    #[test]
    fn split_table_ref_strips_quotes_and_handles_dotted_names() {
        assert_eq!(
            split_table_ref("`wh`.`fact_orders`"),
            (Some("wh".to_string()), "fact_orders".to_string())
        );
        assert_eq!(split_table_ref("plain_table"), (None, "plain_table".to_string()));
    }
}