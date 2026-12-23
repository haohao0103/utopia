//! Cut 2：5 个本体 MCP / Chat 工具（0077 §2）。
//!
//! - 3 个只读工具（`search_ontology` / `get_ontology_page` / `list_competency_questions`）：
//!   域与页面两态可见性边界与网页端一致；引用编号复用本轮 `ToolSink`，`structuredContent.sources`
//!   同时把来源清单交给没有界面来源栏的 MCP 调用方。
//! - 2 个写工具（`submit_ontology_feedback` / `create_ontology_page_draft`）：
//!   复用既有治理队列（`ontology_misses` / `ontology_proposals` / `competency_questions` / `ontology_pages`），
//!   绝不直接改已发布本体。双重授权（`ctx.can_write`）在函数入口先验一遍，MCP 白名单再验一遍。
//! - 反馈证据校验：chunk_ids / document_ids / snippet_ids / page_ids 必须全部属于当前 `kb_id`，
//!   跨库引用整单拒绝、不落任何行。

use serde_json::{json, Map, Value};
use sqlx::{MySql, MySqlPool, QueryBuilder};
use std::collections::HashMap;
use utopia_store::{audit, competency_questions, domains, pages};
use uuid::Uuid;

use crate::pages_service;

use super::tools::{cite, Step, ToolCtx, ToolResult, ToolSink};

const VALID_FEEDBACK_KINDS: [&str; 12] = [
    "missing_entity_type",
    "missing_relation_type",
    "missing_attribute_type",
    "proposal_entity_type",
    "proposal_relation_type",
    "proposal_attribute_type",
    "proposal_map_to",
    "proposal",
    "wrong_definition",
    "missing_competency_question",
    "wrong_competency_question",
    "missing_page",
];

const SEARCH_KINDS: [&str; 6] = [
    "entity_type",
    "relation_type",
    "attribute_type",
    "page",
    "competency_question",
    "snippet",
];

fn tool_step(tool: &str, detail: &str) -> Step {
    Step::new("ontology", tool, detail)
}

fn fail(tool: &str, msg: impl Into<String>, param: Option<&str>) -> ToolResult {
    let msg = msg.into();
    let step = match param {
        Some(p) => tool_step(tool, &msg).invalid(p),
        None => tool_step(tool, &msg).status("failed"),
    };
    ToolResult::new(msg.clone(), step.json())
        .error()
        .structured(json!({"error": msg}))
}

fn opt_str<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn parse_uuid_opt(args: &Value, key: &str) -> Result<Option<Uuid>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => {
            let s = v
                .as_str()
                .ok_or_else(|| format!("{key} must be a uuid string"))?;
            Uuid::parse_str(s.trim())
                .map(Some)
                .map_err(|_| format!("{key} is not a valid uuid"))
        }
    }
}

fn parse_uuid_vec(v: &Value) -> Result<Vec<Uuid>, String> {
    let Some(arr) = v.as_array() else {
        return Err("evidence id lists must be arrays of uuid strings".into());
    };
    let mut out: Vec<Uuid> = Vec::with_capacity(arr.len());
    for item in arr {
        let s = item
            .as_str()
            .ok_or_else(|| "evidence ids must be uuid strings".to_string())?;
        let id = Uuid::parse_str(s.trim()).map_err(|_| format!("invalid evidence uuid: {s}"))?;
        if !out.contains(&id) {
            out.push(id);
        }
    }
    Ok(out)
}

fn parse_links(args: &Value) -> Result<Option<Vec<(String, Uuid)>>, String> {
    let Some(raw) = args.get("links") else {
        return Ok(None);
    };
    if raw.is_null() {
        return Ok(None);
    }
    let arr = raw
        .as_array()
        .ok_or_else(|| "links must be an array of {target_kind, target_id}".to_string())?;
    let mut out: Vec<(String, Uuid)> = Vec::new();
    for item in arr {
        let kind = item
            .get("target_kind")
            .and_then(Value::as_str)
            .ok_or_else(|| "each link needs target_kind".to_string())?
            .trim()
            .to_string();
        let id_str = item
            .get("target_id")
            .or_else(|| item.get("id"))
            .and_then(Value::as_str)
            .ok_or_else(|| "each link needs target_id (uuid)".to_string())?;
        let id = Uuid::parse_str(id_str.trim()).map_err(|_| format!("bad link target_id: {id_str}"))?;
        if !out.iter().any(|(k, i)| *k == kind && *i == id) {
            out.push((kind, id));
        }
    }
    Ok(Some(out))
}

/// 证据集合：既支持 `evidence: {chunk_ids, ...}` 嵌套对象，也兼容顶层四个字段。
#[derive(Default, Clone)]
struct Evidence {
    chunk_ids: Vec<Uuid>,
    document_ids: Vec<Uuid>,
    snippet_ids: Vec<Uuid>,
    page_ids: Vec<Uuid>,
}

impl Evidence {
    fn from_args(args: &Value) -> Result<Self, String> {
        let mut out = Evidence::default();
        let sources: Vec<&Value> = [Some(args), args.get("evidence")]
            .into_iter()
            .flatten()
            .collect();
        for src in sources {
            if src.is_null() {
                continue;
            }
            for (field, dest) in [
                ("chunk_ids", &mut out.chunk_ids),
                ("document_ids", &mut out.document_ids),
                ("snippet_ids", &mut out.snippet_ids),
                ("page_ids", &mut out.page_ids),
            ] {
                if let Some(v) = src.get(field).filter(|v| !v.is_null()) {
                    for id in parse_uuid_vec(v)? {
                        if !dest.contains(&id) {
                            dest.push(id);
                        }
                    }
                }
            }
        }
        Ok(out)
    }

    fn is_empty(&self) -> bool {
        self.chunk_ids.is_empty()
            && self.document_ids.is_empty()
            && self.snippet_ids.is_empty()
            && self.page_ids.is_empty()
    }

    fn to_json(&self) -> Value {
        json!({
            "chunk_ids": self.chunk_ids,
            "document_ids": self.document_ids,
            "snippet_ids": self.snippet_ids,
            "page_ids": self.page_ids,
        })
    }

    /// 所有非空证据 ID 必须全部落在本库内；数量不等即存在跨库或不存在引用。
    async fn validate(&self, pool: &MySqlPool, kb_id: Uuid) -> Result<(), String> {
        if self.is_empty() {
            return Err(
                "evidence_required: provide at least one of evidence.chunk_ids, evidence.document_ids, evidence.snippet_ids, evidence.page_ids"
                    .into(),
            );
        }
        for (table, ids) in [
            ("chunks", &self.chunk_ids),
            ("documents", &self.document_ids),
            ("snippets", &self.snippet_ids),
            ("ontology_pages", &self.page_ids),
        ] {
            if ids.is_empty() {
                continue;
            }
            let mut qb = QueryBuilder::<MySql>::new(format!("SELECT COUNT(DISTINCT id) FROM {table} WHERE kb_id = "));
            qb.push_bind(kb_id);
            qb.push(" AND id IN (");
            {
                let mut sep = qb.separated(", ");
                for id in ids {
                    sep.push_bind(*id);
                }
            }
            qb.push(")");
            let found: i64 = qb
                .build_query_scalar()
                .fetch_one(pool)
                .await
                .map_err(|e| format!("evidence check failed: {e}"))?;
            if found != ids.len() as i64 {
                return Err(format!(
                    "evidence_outside_kb: one or more ids in {table} do not belong to this knowledge base"
                ));
            }
        }
        Ok(())
    }
}

fn excerpt_of(text: &str, max_chars: usize) -> String {
    let mut out: String = text.chars().take(max_chars).collect();
    if text.chars().count() > max_chars {
        out.push('…');
    }
    out
}

/// 给一段已发布内容找一个引用 chunk 登记进 sink，返回 `(citation_n, chunk_id, document_id)`。
async fn cite_external_key(
    pool: &MySqlPool,
    kb_id: Uuid,
    external_key: &str,
    label: &str,
    kind: &str,
    sink: &mut ToolSink,
) -> (Option<usize>, Option<Uuid>, Option<Uuid>) {
    let found: Option<(Uuid, Option<Uuid>, Option<String>)> = sqlx::query_as(
        "SELECT d.id, c.id, c.text
         FROM documents d
         LEFT JOIN chunks c ON c.document_id = d.id AND c.superseded_at IS NULL
         WHERE d.kb_id = ? AND d.external_key = ? AND d.deleted_at IS NULL
         ORDER BY c.seq ASC
         LIMIT 1",
    )
    .bind(kb_id)
    .bind(external_key)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten();
    let Some((doc_id, Some(chunk_id), text_opt)) = found else {
        return (None, None, found.map(|f| f.0));
    };
    let excerpt = excerpt_of(text_opt.as_deref().unwrap_or(""), 200);
    let filename = label.to_string();
    let n = cite(sink, chunk_id.to_string(), |num| {
        json!({
            "n": num,
            "chunk_id": chunk_id,
            "document_id": doc_id,
            "filename": filename,
            "kind": kind,
            "excerpt": excerpt,
        })
    });
    (Some(n), Some(chunk_id), Some(doc_id))
}

async fn cite_document(
    pool: &MySqlPool,
    kb_id: Uuid,
    document_id: Uuid,
    label: &str,
    kind: &str,
    sink: &mut ToolSink,
) -> (Option<usize>, Option<Uuid>) {
    let found: Option<(Uuid, String)> = sqlx::query_as(
        "SELECT id, text FROM chunks WHERE kb_id = ? AND document_id = ? AND superseded_at IS NULL ORDER BY seq ASC LIMIT 1",
    )
    .bind(kb_id)
    .bind(document_id)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten();
    let Some((chunk_id, text)) = found else {
        return (None, None);
    };
    let excerpt = excerpt_of(&text, 200);
    let filename = label.to_string();
    let n = cite(sink, chunk_id.to_string(), |num| {
        json!({
            "n": num,
            "chunk_id": chunk_id,
            "document_id": document_id,
            "filename": filename,
            "kind": kind,
            "excerpt": excerpt,
        })
    });
    (Some(n), Some(chunk_id))
}

/// 元素项的补齐上下文（0077 §5.4：元素项除定义外还要给示例与 serves 问题）。
#[derive(Default)]
struct ElementContext {
    /// 采纳提案从抽取证据带过来的例句：(target_kind, key) → 例句
    examples: HashMap<(String, String), Vec<String>>,
    /// 采纳提案声明服务的问题：(target_kind, key) → 问题 id
    proposal_serves: HashMap<(String, String), Vec<Uuid>>,
    /// 问题按 needs 点名的类键 / 属性键 → 问题 id
    class_needs: HashMap<String, Vec<Uuid>>,
    property_needs: HashMap<String, Vec<Uuid>>,
    /// 问题 id → (原话, 状态)
    questions: HashMap<Uuid, (String, String)>,
}

/// 提案分档 → 元素种类；`map_to` 提案不建元素，没有元素可补。
fn section_target_kind(section: &str) -> Option<&'static str> {
    match section {
        "entity_types" => Some("entity_type"),
        "relation_types" => Some("relation_type"),
        "attribute_types" => Some("attribute_type"),
        _ => None,
    }
}

/// 一次读齐本库元素项要带的示例与 serves（元素结果集不大，不逐条查库）。
async fn load_element_context(pool: &MySqlPool, kb_id: Uuid) -> ElementContext {
    let mut ctx = ElementContext::default();
    if let Ok(qs) = competency_questions::list(pool, kb_id).await {
        for q in qs {
            ctx.questions
                .insert(q.id, (q.question.clone(), q.status.clone()));
            let Some(needs) = q.needs.as_ref() else {
                continue;
            };
            for field in ["classes", "properties"] {
                let Some(arr) = needs.get(field).and_then(Value::as_array) else {
                    continue;
                };
                for k in arr.iter().filter_map(Value::as_str) {
                    let map = if field == "classes" {
                        &mut ctx.class_needs
                    } else {
                        &mut ctx.property_needs
                    };
                    map.entry(k.to_string()).or_default().push(q.id);
                }
            }
        }
    }
    let rows: Vec<(String, String, Value, Value)> = sqlx::query_as(
        "SELECT section, `key`, payload, serves FROM ontology_proposals
         WHERE kb_id = ? AND status = 'adopted'",
    )
    .bind(kb_id)
    .fetch_all(pool)
    .await
    .unwrap_or_default();
    for (section, key, payload, serves) in rows {
        let Some(kind) = section_target_kind(&section) else {
            continue;
        };
        let mut examples: Vec<String> = payload
            .get("examples")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        if let Some(one) = payload
            .get("example")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if !examples.iter().any(|e| e == one) {
                examples.push(one.to_string());
            }
        }
        examples.truncate(3);
        if !examples.is_empty() {
            ctx.examples
                .insert((kind.to_string(), key.clone()), examples);
        }
        let ids: Vec<Uuid> = serves
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().and_then(|s| Uuid::parse_str(s).ok()))
                    .collect()
            })
            .unwrap_or_default();
        if !ids.is_empty() {
            ctx.proposal_serves.insert((kind.to_string(), key), ids);
        }
    }
    ctx
}

fn limit_arg(args: &Value, default: u64, max: u64) -> u64 {
    args.get("limit")
        .and_then(Value::as_u64)
        .unwrap_or(default)
        .clamp(1, max)
}

// ─────────────────────────────────────────────────────────────────────────────
// 1. search_ontology（只读）
// ─────────────────────────────────────────────────────────────────────────────

pub(super) async fn search_ontology(
    ctx: &ToolCtx<'_>,
    sink: &mut ToolSink,
    args: &Value,
) -> ToolResult {
    let tool = "search_ontology";
    let pool = &ctx.state.pool;
    let kb_id = ctx.kb_id;
    let limit = limit_arg(args, 20, 50);
    let query = opt_str(args, "query").unwrap_or("").to_string();
    let like = format!("%{}%", query.to_lowercase());

    let domain_id = match parse_uuid_opt(args, "domain_id") {
        Ok(v) => v,
        Err(e) => return fail(tool, e, Some("domain_id")),
    };
    if let Some(did) = domain_id {
        match domains::get(pool, kb_id, did).await {
            Ok(Some(d)) if d.archived_at.is_none() => {}
            Ok(Some(_)) => {
                return fail(tool, "domain is archived; cannot scope search to an archived domain", Some("domain_id"));
            }
            Ok(None) => return fail(tool, "domain_id does not belong to this knowledge base", Some("domain_id")),
            Err(e) => return fail(tool, format!("failed to load domain: {e}"), None),
        }
    }

    // 接受 types: [...] 或 kind: "..."
    let mut kinds: Vec<String> = Vec::new();
    if let Some(arr) = args.get("types").and_then(Value::as_array) {
        for v in arr {
            if let Some(s) = v.as_str() {
                kinds.push(s.trim().to_string());
            }
        }
    }
    if let Some(s) = opt_str(args, "kind") {
        kinds.push(s.to_string());
    }
    if kinds.is_empty() {
        kinds = SEARCH_KINDS.iter().map(|s| s.to_string()).collect();
    }
    for k in &kinds {
        if !SEARCH_KINDS.contains(&k.as_str()) {
            return fail(
                tool,
                format!("unknown types entry '{k}'; allowed: {}", SEARCH_KINDS.join(", ")),
                Some("types"),
            );
        }
    }
    let wants = |k: &str| kinds.iter().any(|x| x == k);

    let mut items: Vec<Value> = Vec::new();

    // 元素项要带的示例与 serves 一次读齐
    let element_ctx =
        if wants("entity_type") || wants("relation_type") || wants("attribute_type") {
            load_element_context(pool, kb_id).await
        } else {
            ElementContext::default()
        };

    // 1) 本体元素：entity_types / relation_types(kind=relation) / relation_types(kind=attribute)
    for (kind_filter, target_kind) in [
        ("entity_types", "entity_type"),
        ("relation_types", "relation_type"),
        ("attribute_types", "attribute_type"),
    ] {
        if !wants(target_kind) || items.len() >= limit as usize {
            continue;
        }
        let mut qb = if target_kind == "entity_type" {
            QueryBuilder::<MySql>::new(
                "SELECT id, `key`, COALESCE(label, '') AS label, COALESCE(description, '') AS description FROM entity_types WHERE kb_id = ",
            )
        } else if target_kind == "relation_type" {
            QueryBuilder::<MySql>::new(
                "SELECT id, `key`, COALESCE(label, '') AS label, COALESCE(description, '') AS description FROM relation_types WHERE kb_id = ",
            )
        } else {
            QueryBuilder::<MySql>::new(
                "SELECT id, `key`, COALESCE(label, '') AS label, COALESCE(description, '') AS description FROM relation_types WHERE kb_id = ",
            )
        };
        qb.push_bind(kb_id);
        if target_kind != "entity_type" {
            qb.push(" AND kind = ");
            qb.push_bind(if target_kind == "relation_type" { "relation" } else { "attribute" });
        }
        if !query.is_empty() {
            qb.push(" AND (lower(`key`) LIKE ").push_bind(&like);
            qb.push(" OR lower(label) LIKE ").push_bind(&like);
            qb.push(" OR lower(COALESCE(description, '')) LIKE ").push_bind(&like).push(")");
        }
        if let Some(did) = domain_id {
            qb.push(" AND EXISTS (SELECT 1 FROM ontology_domain_objects o WHERE o.kb_id = ");
            qb.push_bind(kb_id);
            qb.push(" AND o.domain_id = ").push_bind(did);
            qb.push(" AND o.target_kind = '").push(target_kind).push("' AND o.target_key = `key`)");
        }
        qb.push(" ORDER BY `key` ASC LIMIT ").push_bind(limit as i64);
        let rows = match qb
            .build_query_as::<(Uuid, String, String, String)>()
            .fetch_all(pool)
            .await
        {
            Ok(r) => r,
            Err(e) => return fail(tool, format!("ontology search failed: {e}"), None),
        };
        let keys: Vec<String> = rows.iter().map(|r| r.1.clone()).collect();
        let dom_map = match domains::domain_map_for_targets(pool, kb_id, target_kind, &keys).await {
            Ok(m) => m,
            Err(e) => return fail(tool, format!("domain mapping lookup failed: {e}"), None),
        };
        let _ = kind_filter;
        for (id, key, label, description) in rows {
            // 计划要求元素项带「定义、示例、serves 问题与证据引用」（0077 §5.4）：
            // 示例来自采纳提案从抽取证据带过来的例句，serves 来自提案声明 + needs 点名，
            // 证据引用取链到这个元素的已发布页面（登记进 sink，调用方拿得到引用号）。
            let examples = element_ctx
                .examples
                .get(&(target_kind.to_string(), key.clone()))
                .cloned()
                .unwrap_or_default();
            let mut serve_ids = element_ctx
                .proposal_serves
                .get(&(target_kind.to_string(), key.clone()))
                .cloned()
                .unwrap_or_default();
            let needs_map = if target_kind == "entity_type" {
                &element_ctx.class_needs
            } else {
                &element_ctx.property_needs
            };
            if let Some(ids) = needs_map.get(&key) {
                for qid in ids {
                    if !serve_ids.contains(qid) {
                        serve_ids.push(*qid);
                    }
                }
            }
            let serves: Vec<Value> = serve_ids
                .iter()
                .filter_map(|qid| {
                    element_ctx.questions.get(qid).map(|(question, status)| {
                        json!({"id": qid, "question": question, "status": status})
                    })
                })
                .collect();
            let mut evidence = Vec::new();
            if let Ok(linked) = pages::pages_linking_to(pool, kb_id, target_kind, id).await {
                for p in linked.into_iter().take(3) {
                    // 只给已发布版本：草稿标题/正文改动绝不随元素项外泄
                    let Some(pub_text) = pages::live_materialized_text(pool, kb_id, p.id).await
                    else {
                        continue;
                    };
                    let pub_title = pub_text
                        .lines()
                        .next()
                        .and_then(|l| l.strip_prefix("# "))
                        .unwrap_or(&p.slug)
                        .to_string();
                    let ext = pages::materialized_external_key(p.id);
                    let (citation, chunk_id, document_id) = cite_external_key(
                        pool,
                        kb_id,
                        &ext,
                        &format!("{}.md", p.slug),
                        "page",
                        sink,
                    )
                    .await;
                    evidence.push(json!({
                        "page_id": p.id,
                        "title": pub_title,
                        "slug": p.slug,
                        "citation": citation,
                        "chunk_id": chunk_id,
                        "document_id": document_id,
                    }));
                }
            }
            let first_citation = evidence
                .first()
                .and_then(|e| e.get("citation"))
                .and_then(Value::as_u64);
            items.push(json!({
                "type": target_kind,
                "id": id,
                "key": key,
                "label": label,
                "definition": description,
                "examples": examples,
                "serves": serves,
                "evidence": evidence,
                "citation": first_citation,
                "domain_id": dom_map.get(&key),
            }));
            if items.len() >= limit as usize {
                break;
            }
        }
    }

    // 2) 已发布页面：物化文档仍存活即对检索可见（编辑回 draft 但未重新发布时，旧发布版仍可见）；
    //    内容一律取物化正文，未发布的草稿 title/summary/body 改动绝不泄露给检索调用方。
    if wants("page") && items.len() < limit as usize {
        match pages::list_pages(pool, kb_id, domain_id, None, false).await {
            Ok(rows) => {
                for p in rows {
                    if items.len() >= limit as usize {
                        break;
                    }
                    let Some(pub_text) = pages::live_materialized_text(pool, kb_id, p.id).await
                    else {
                        continue;
                    };
                    if !query.is_empty() {
                        let q = query.to_lowercase();
                        if !pub_text.to_lowercase().contains(&q)
                            && !p.slug.to_lowercase().contains(&q)
                        {
                            continue;
                        }
                    }
                    let ext = pages::materialized_external_key(p.id);
                    let filename = format!("{}.md", p.slug);
                    let (citation, chunk_id, document_id) =
                        cite_external_key(pool, kb_id, &ext, &filename, "page", sink).await;
                    let pub_title = pub_text
                        .lines()
                        .next()
                        .and_then(|l| l.strip_prefix("# "))
                        .unwrap_or(&p.title)
                        .to_string();
                    items.push(json!({
                        "type": "page",
                        "id": p.id,
                        "title": pub_title,
                        "slug": p.slug,
                        "status": "published",
                        "has_unpublished_draft": p.status != "published",
                        "published_excerpt": excerpt_of(&pub_text, 600),
                        "domain_id": p.domain_id,
                        "citation": citation,
                        "chunk_id": chunk_id,
                        "document_id": document_id,
                    }));
                }
            }
            Err(e) => return fail(tool, format!("page search failed: {e}"), None),
        }
    }

    // 3) 能力问题（accepted / proposed 对 agent 有参考意义；带 status 标明）
    if wants("competency_question") && items.len() < limit as usize {
        match competency_questions::list(pool, kb_id).await {
            Ok(qs) => {
                let q = query.to_lowercase();
                for cq in qs {
                    if items.len() >= limit as usize {
                        break;
                    }
                    if !matches!(cq.status.as_str(), "accepted" | "proposed") {
                        continue;
                    }
                    if !query.is_empty() && !cq.question.to_lowercase().contains(&q) {
                        continue;
                    }
                    items.push(json!({
                        "type": "competency_question",
                        "id": cq.id,
                        "question": cq.question,
                        "expected_answer": cq.expected_answer,
                        "status": cq.status,
                        "origin": cq.origin,
                        "last_checked_at": cq.last_checked_at,
                        "last_result": cq.last_result,
                    }));
                }
            }
            Err(e) => return fail(tool, format!("competency question lookup failed: {e}"), None),
        }
    }

    // 4) Snippet 摘要（存活来源文档下的 snippets）
    if wants("snippet") && items.len() < limit as usize {
        let mut qb = QueryBuilder::<MySql>::new(
            "SELECT s.id, s.external_key, s.kind, s.title, COALESCE(s.definition, '') AS definition, COALESCE(s.formula, '') AS formula, COALESCE(s.unit, '') AS unit, s.domain_id, s.document_id \
             FROM snippets s JOIN documents d ON d.id = s.document_id AND d.kb_id = s.kb_id \
             WHERE s.kb_id = ",
        );
        qb.push_bind(kb_id);
        qb.push(" AND d.deleted_at IS NULL");
        if let Some(did) = domain_id {
            qb.push(" AND s.domain_id = ").push_bind(did);
        }
        if !query.is_empty() {
            qb.push(" AND (lower(s.title) LIKE ").push_bind(&like);
            qb.push(" OR lower(s.external_key) LIKE ").push_bind(&like);
            qb.push(" OR lower(COALESCE(s.definition, '')) LIKE ").push_bind(&like).push(")");
        }
        qb.push(" ORDER BY s.updated_at DESC, s.id LIMIT ").push_bind(limit as i64);
        match qb
            .build_query_as::<(Uuid, String, String, String, String, String, String, Option<Uuid>, Uuid)>()
            .fetch_all(pool)
            .await
        {
            Ok(rows) => {
                for (id, external_key, skind, title, definition, formula, unit, sdom, doc_id) in rows {
                    if items.len() >= limit as usize {
                        break;
                    }
                    let (citation, chunk_id) =
                        cite_document(pool, kb_id, doc_id, &title, "snippet", sink).await;
                    items.push(json!({
                        "type": "snippet",
                        "n": citation,
                        "id": id,
                        "external_key": external_key,
                        "snippet_kind": skind,
                        "title": title,
                        "definition": definition,
                        "formula": formula,
                        "unit": unit,
                        "domain_id": sdom,
                        "citation": citation,
                        "chunk_id": chunk_id,
                        "document_id": doc_id,
                    }));
                }
            }
            Err(e) => return fail(tool, format!("snippet search failed: {e}"), None),
        }
    }

    let mut lines = Vec::with_capacity(items.len());
    for item in &items {
        let ty = item["type"].as_str().unwrap_or("item");
        let head = item["label"]
            .as_str()
            .or_else(|| item["title"].as_str())
            .or_else(|| item["key"].as_str())
            .or_else(|| item["question"].as_str())
            .unwrap_or("");
        let cite_str = item["citation"]
            .as_u64()
            .map(|n| format!(" [{n}]"))
            .unwrap_or_default();
        let key_part = item["key"]
            .as_str()
            .map(|k| format!(" (`{k}`)"))
            .unwrap_or_default();
        lines.push(format!("- [{ty}] {head}{key_part}{cite_str}"));
    }
    let text = if lines.is_empty() {
        "No ontology entries, published pages, competency questions or snippets matched.".to_string()
    } else {
        format!("Found {} ontology-related entries:\n{}", items.len(), lines.join("\n"))
    };

    let step = tool_step(tool, &text).count(items.len()).json();
    let structured = json!({
        "items": items,
        "returned": items.len(),
        "limit": limit,
        "domain_id": domain_id,
        "sources": sink.sources,
    });
    ToolResult::new(text, step).structured(structured)
}

// ─────────────────────────────────────────────────────────────────────────────
// 2. get_ontology_page（只读）
// ─────────────────────────────────────────────────────────────────────────────

pub(super) async fn get_ontology_page(
    ctx: &ToolCtx<'_>,
    sink: &mut ToolSink,
    args: &Value,
) -> ToolResult {
    let tool = "get_ontology_page";
    let pool = &ctx.state.pool;
    let kb_id = ctx.kb_id;

    let page_id = match parse_uuid_opt(args, "page_id") {
        Ok(v) => v,
        Err(e) => return fail(tool, e, Some("page_id")),
    };
    let slug = opt_str(args, "slug");
    if page_id.is_none() && slug.is_none() {
        return fail(tool, "provide either page_id or slug", None);
    }

    let found = if let Some(id) = page_id {
        pages::get_live(pool, kb_id, id).await
    } else {
        let sid = match sqlx::query_scalar::<_, Uuid>(
            "SELECT id FROM ontology_pages WHERE kb_id = ? AND slug = ? AND deleted_at IS NULL LIMIT 1",
        )
        .bind(kb_id)
        .bind(slug.unwrap_or(""))
        .fetch_optional(pool)
        .await
        {
            Ok(r) => r,
            Err(e) => return fail(tool, format!("page lookup failed: {e}"), None),
        };
        match sid {
            Some(id) => pages::get_live(pool, kb_id, id).await,
            None => Ok(None),
        }
    };

    let page = match found {
        Ok(Some(p)) => p,
        Ok(None) => {
            return ToolResult::new(
                "No visible page with that id or slug in this knowledge base.".into(),
                tool_step(tool, "not found").status("not_found").json(),
            )
            .structured(json!({"found": false, "page": null}));
        }
        Err(e) => return fail(tool, format!("page lookup failed: {e}"), None),
    };

    // 页面可见性（Cut 1.3 两态 + 草稿仅本人可见）与 HTTP 读路径共用同一份判定：
    // - status='published'：所有人可读已发布工作稿；
    // - status='draft' 但物化文档仍存活：对外仍可读「已发布版本」（物化正文），不泄露未发布草稿；
    //   创建者本人可读自己的草稿工作稿；
    // - status='draft' 且无物化文档（纯草稿 / 已下线撤回）：仅创建者本人可见，其他人 not found。
    let is_owner = ctx.actor.is_some() && page.created_by == ctx.actor;
    let Some(view) = pages_service::visible_page_view(pool, kb_id, &page, is_owner, false).await
    else {
        return ToolResult::new(
            "No visible page with that id or slug in this knowledge base. Draft pages are only visible to their creator and curators via the review UI."
                .into(),
            tool_step(tool, "not visible").status("not_found").json(),
        )
        .structured(json!({"found": false, "page": null}));
    };
    let out_page = view.page;
    let view_label = out_page.status.as_str();
    let body_text = view.body_text;

    let links = match pages::list_links(pool, kb_id, page.id).await {
        Ok(l) => l,
        Err(e) => return fail(tool, format!("page links lookup failed: {e}"), None),
    };
    let ext = pages::materialized_external_key(page.id);
    let filename = format!("{}.md", page.slug);
    let (citation, chunk_id, document_id) =
        cite_external_key(pool, kb_id, &ext, &filename, "page", sink).await;

    let text = {
        let mut s = body_text;
        if citation.is_some() {
            s.push_str(&format!("\n\n(Reference [{}])", citation.unwrap()));
        }
        s
    };
    let structured = json!({
        "found": true,
        "view": view_label,
        "page": out_page,
        "links": links,
        "citation": citation,
        "chunk_id": chunk_id,
        "document_id": document_id,
        "sources": sink.sources,
    });
    let step = tool_step(tool, "page").count(1).json();
    ToolResult::new(text, step).structured(structured)
}

// ─────────────────────────────────────────────────────────────────────────────
// 3. list_competency_questions（只读）
// ─────────────────────────────────────────────────────────────────────────────

pub(super) async fn list_competency_questions(
    ctx: &ToolCtx<'_>,
    _sink: &mut ToolSink,
    args: &Value,
) -> ToolResult {
    let tool = "list_competency_questions";
    let pool = &ctx.state.pool;
    let kb_id = ctx.kb_id;
    let limit = limit_arg(args, 50, 200);

    let status = opt_str(args, "status");
    if let Some(s) = status {
        if !matches!(s, "accepted" | "proposed" | "rejected" | "retired" | "all") {
            return fail(
                tool,
                "status must be one of accepted, proposed, rejected, retired, all",
                Some("status"),
            );
        }
    }

    let qs = match competency_questions::list(pool, kb_id).await {
        Ok(v) => v,
        Err(e) => return fail(tool, format!("competency questions lookup failed: {e}"), None),
    };
    let report = match competency_questions::report(pool, kb_id).await {
        Ok(r) => r,
        Err(e) => return fail(tool, format!("competency report lookup failed: {e}"), None),
    };

    let filtered: Vec<Value> = qs
        .into_iter()
        .filter(|q| match status {
            None | Some("all") => true,
            Some(s) => q.status == s,
        })
        .take(limit as usize)
        .map(|q| {
            json!({
                "id": q.id,
                "question": q.question,
                "expected_answer": q.expected_answer,
                "status": q.status,
                "origin": q.origin,
                "created_at": q.created_at,
                "last_checked_at": q.last_checked_at,
                "last_result": q.last_result,
            })
        })
        .collect();

    let mut lines = Vec::with_capacity(filtered.len());
    for q in &filtered {
        let st = q["status"].as_str().unwrap_or("");
        let question = q["question"].as_str().unwrap_or("");
        let checked = match q["last_result"]["answered"].as_bool() {
            Some(true) => "answered",
            Some(false) => "unanswered",
            None => "not checked yet",
        };
        lines.push(format!("- [{st}] {question} ({checked})"));
    }
    let text = if lines.is_empty() {
        "No competency questions recorded for this filter.".into()
    } else {
        format!(
            "Competency questions (accepted: {}/{} checked answered):\n{}",
            report.answered,
            report.accepted,
            lines.join("\n")
        )
    };
    let step = tool_step(tool, "competency questions").count(filtered.len()).json();
    let structured = json!({
        "questions": filtered,
        "returned": filtered.len(),
        "report": report,
    });
    ToolResult::new(text, step).structured(structured)
}

// ─────────────────────────────────────────────────────────────────────────────
// 4. submit_ontology_feedback（写：仅进提案 / 缺失 / 问题 / 页面草稿队列）
// ─────────────────────────────────────────────────────────────────────────────

async fn record_feedback_audit(
    pool: &MySqlPool,
    kb_id: Uuid,
    actor: Uuid,
    via_token: Option<Uuid>,
    action: &str,
    target_kind: &str,
    target_id: Option<Uuid>,
    feedback_kind: &str,
    outcome: &str,
    reason: Option<&str>,
    evidence: &Evidence,
) {
    let detail = audit::via_token(
        json!({
            "feedback_kind": feedback_kind,
            "outcome": outcome,
            "reason": reason,
            "evidence": evidence.to_json(),
            "via_token": via_token,
            "origin": "mcp",
        }),
        via_token,
    );
    let _ = audit::record(
        pool,
        Some(kb_id),
        actor,
        action,
        target_kind,
        target_id,
        detail,
    )
    .await;
}

fn outcome_result(
    tool: &str,
    mut payload: Map<String, Value>,
    evidence: &Evidence,
    via_token: Option<Uuid>,
) -> ToolResult {
    payload.insert("evidence".into(), evidence.to_json());
    payload.insert("via_token".into(), json!(via_token));
    payload.insert("origin".into(), json!("mcp"));
    let val = Value::Object(payload);
    let summary = val["outcome"]
        .as_str()
        .map(|o| format!("{tool}: {o}"))
        .unwrap_or_else(|| tool.to_string());
    let is_skipped = val["submitted"] == Value::Bool(false);
    let step = tool_step(tool, &summary)
        .status(if is_skipped { "skipped" } else { "ok" })
        .json();
    ToolResult::new(summary, step).structured(val)
}

pub(super) async fn submit_ontology_feedback(
    ctx: &ToolCtx<'_>,
    _sink: &mut ToolSink,
    args: &Value,
) -> ToolResult {
    let tool = "submit_ontology_feedback";
    if !ctx.can_write {
        return fail(tool, "this tool requires write scope and editor role on the knowledge base", None);
    }
    let pool = &ctx.state.pool;
    let kb_id = ctx.kb_id;
    let Some(actor) = ctx.actor else {
        return fail(tool, "an authenticated user is required to submit feedback", None);
    };

    let Some(kind) = opt_str(args, "kind") else {
        return fail(
            tool,
            format!("kind is required; allowed: {}", VALID_FEEDBACK_KINDS.join(", ")),
            Some("kind"),
        );
    };
    if !VALID_FEEDBACK_KINDS.contains(&kind) {
        return fail(
            tool,
            format!("unknown kind '{kind}'; allowed: {}", VALID_FEEDBACK_KINDS.join(", ")),
            Some("kind"),
        );
    }

    // 证据边界在一切写操作之前校验：跨库引用整单拒绝、不落任何数据。
    let evidence = match Evidence::from_args(args) {
        Ok(e) => e,
        Err(e) => return fail(tool, e, Some("evidence")),
    };
    if let Err(e) = evidence.validate(pool, kb_id).await {
        return fail(tool, e, Some("evidence"));
    }

    let reason = opt_str(args, "reason").or_else(|| opt_str(args, "description"));

    // A. 本体缺失 → ontology_misses
    if matches!(kind, "missing_entity_type" | "missing_relation_type" | "missing_attribute_type") {
        let miss_kind = match kind {
            "missing_entity_type" => "entity_type",
            "missing_relation_type" => "relation_type",
            _ => "attribute_type",
        };
        let Some(key) = opt_str(args, "key") else {
            return fail(tool, "key is required for missing_* feedback", Some("key"));
        };
        if key.chars().count() > 255 {
            return fail(tool, "key is too long (max 255 characters)", Some("key"));
        }
        let example = opt_str(args, "example").or(reason);

        // 已存在的本体元素不算缺失
        let already_exists: bool = if miss_kind == "entity_type" {
            sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM entity_types WHERE kb_id = ? AND `key` = ?)")
                .bind(kb_id)
                .bind(key)
                .fetch_one(pool)
                .await
                .unwrap_or(false)
        } else {
            sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM relation_types WHERE kb_id = ? AND `key` = ? AND kind = ?)",
            )
            .bind(kb_id)
            .bind(key)
            .bind(miss_kind)
            .fetch_one(pool)
            .await
            .unwrap_or(false)
        };
        if already_exists {
            record_feedback_audit(
                pool, kb_id, actor, ctx.via_token, "ontology_feedback.skipped",
                "ontology_miss", None, kind, "already_in_ontology", reason, &evidence,
            )
            .await;
            let mut m = Map::new();
            m.insert("submitted".into(), json!(false));
            m.insert("outcome".into(), json!("already_in_ontology"));
            m.insert("key".into(), json!(key));
            m.insert("miss_kind".into(), json!(miss_kind));
            return outcome_result(tool, m, &evidence, ctx.via_token);
        }

        let existing: Option<(i64, Option<chrono::DateTime<chrono::Utc>>)> = sqlx::query_as(
            "SELECT count, dismissed_at FROM ontology_misses WHERE kb_id = ? AND kind = ? AND `key` = ?",
        )
        .bind(kb_id)
        .bind(miss_kind)
        .bind(key)
        .fetch_optional(pool)
        .await
        .ok()
        .flatten();

        match existing {
            Some((_, Some(_))) => {
                // 人已经驳回过：保留记忆、不复活、不改计数，只留审计痕迹说明 agent 又遇到一次。
                record_feedback_audit(
                    pool, kb_id, actor, ctx.via_token, "ontology_feedback.skipped",
                    "ontology_miss", None, kind, "previously_dismissed", reason, &evidence,
                )
                .await;
                let mut m = Map::new();
                m.insert("submitted".into(), json!(false));
                m.insert("outcome".into(), json!("previously_dismissed"));
                m.insert("key".into(), json!(key));
                m.insert("miss_kind".into(), json!(miss_kind));
                return outcome_result(tool, m, &evidence, ctx.via_token);
            }
            Some(_) => {
                let ev_json = evidence.to_json();
                if let Err(e) = sqlx::query(
                    "UPDATE ontology_misses \
                     SET example = COALESCE(?, example), count = count + 1, updated_at = NOW(6), \
                         origin = 'mcp', via_token = ?, evidence = ? \
                     WHERE kb_id = ? AND kind = ? AND `key` = ?",
                )
                .bind(example)
                .bind(ctx.via_token)
                .bind(&ev_json)
                .bind(kb_id)
                .bind(miss_kind)
                .bind(key)
                .execute(pool)
                .await
                {
                    return fail(tool, format!("failed to update ontology_miss: {e}"), None);
                }
                record_feedback_audit(
                    pool, kb_id, actor, ctx.via_token, "ontology_feedback.submitted",
                    "ontology_miss", None, kind, "refreshed", reason, &evidence,
                )
                .await;
                let mut m = Map::new();
                m.insert("submitted".into(), json!(true));
                m.insert("outcome".into(), json!("refreshed"));
                m.insert("key".into(), json!(key));
                m.insert("miss_kind".into(), json!(miss_kind));
                return outcome_result(tool, m, &evidence, ctx.via_token);
            }
            None => {
                let ev_json = evidence.to_json();
                if let Err(e) = sqlx::query(
                    "INSERT INTO ontology_misses (kb_id, kind, `key`, example, count, origin, via_token, evidence) \
                     VALUES (?, ?, ?, ?, 1, 'mcp', ?, ?)",
                )
                .bind(kb_id)
                .bind(miss_kind)
                .bind(key)
                .bind(example)
                .bind(ctx.via_token)
                .bind(&ev_json)
                .execute(pool)
                .await
                {
                    return fail(tool, format!("failed to insert ontology_miss: {e}"), None);
                }
                record_feedback_audit(
                    pool, kb_id, actor, ctx.via_token, "ontology_feedback.submitted",
                    "ontology_miss", None, kind, "created", reason, &evidence,
                )
                .await;
                let mut m = Map::new();
                m.insert("submitted".into(), json!(true));
                m.insert("outcome".into(), json!("created"));
                m.insert("key".into(), json!(key));
                m.insert("miss_kind".into(), json!(miss_kind));
                return outcome_result(tool, m, &evidence, ctx.via_token);
            }
        }
    }

    // B. 提案 / 改定义 → ontology_proposals
    if matches!(
        kind,
        "proposal_entity_type"
            | "proposal_relation_type"
            | "proposal_attribute_type"
            | "proposal_map_to"
            | "proposal"
            | "wrong_definition"
    ) {
        let section_opt: Option<&'static str> = match kind {
            "proposal_entity_type" => Some("entity_types"),
            "proposal_relation_type" => Some("relation_types"),
            "proposal_attribute_type" => Some("attribute_types"),
            "proposal_map_to" => Some("map_to"),
            _ => None,
        };
        let explicit_target = opt_str(args, "target_kind")
            .or_else(|| opt_str(args, "element_type"))
            .or_else(|| opt_str(args, "section"))
            .map(|s| match s {
                "entity" | "entity_type" | "entity_types" => "entity_types",
                "relation" | "relation_type" | "relation_types" => "relation_types",
                "attribute" | "attribute_type" | "attribute_types" => "attribute_types",
                "map_to" => "map_to",
                _ => "",
            })
            .filter(|s| !s.is_empty());

        let section = match section_opt.or(explicit_target) {
            Some(s) => s,
            None => {
                // wrong_definition / 通用 proposal 未显式给 target_kind 时，按库里已有元素归属推断
                let Some(key) = opt_str(args, "key") else {
                    return fail(tool, "key is required for proposal feedback", Some("key"));
                };
                let ent: bool = sqlx::query_scalar(
                    "SELECT EXISTS (SELECT 1 FROM entity_types WHERE kb_id = ? AND `key` = ?)",
                )
                .bind(kb_id)
                .bind(key)
                .fetch_one(pool)
                .await
                .unwrap_or(false);
                if ent {
                    "entity_types"
                } else {
                    let rel: bool = sqlx::query_scalar(
                        "SELECT EXISTS (SELECT 1 FROM relation_types WHERE kb_id = ? AND `key` = ? AND kind = 'relation')",
                    )
                    .bind(kb_id)
                    .bind(key)
                    .fetch_one(pool)
                    .await
                    .unwrap_or(false);
                    if rel {
                        "relation_types"
                    } else {
                        let attr: bool = sqlx::query_scalar(
                            "SELECT EXISTS (SELECT 1 FROM relation_types WHERE kb_id = ? AND `key` = ? AND kind = 'attribute')",
                        )
                        .bind(kb_id)
                        .bind(key)
                        .fetch_one(pool)
                        .await
                        .unwrap_or(false);
                        if attr { "attribute_types" } else { "entity_types" }
                    }
                }
            }
        };

        let Some(key) = opt_str(args, "key") else {
            return fail(tool, "key is required for proposal feedback", Some("key"));
        };
        if key.chars().count() > 255 {
            return fail(tool, "key is too long (max 255 characters)", Some("key"));
        }

        let label = opt_str(args, "label").unwrap_or(key);
        let description = opt_str(args, "description")
            .or_else(|| opt_str(args, "definition"))
            .unwrap_or("");
        let domains_val = args.get("domains").cloned().unwrap_or_else(|| json!([]));
        let ranges_val = args.get("ranges").cloned().unwrap_or_else(|| json!([]));
        let parents_val = args.get("parents").cloned().unwrap_or_else(|| json!([]));
        let serves_val = args.get("serves").cloned().unwrap_or_else(|| json!([]));
        let signatures_val = args.get("signatures").cloned().unwrap_or_else(|| json!([]));
        let datatype = opt_str(args, "datatype").unwrap_or("text");

        let mut payload_map = Map::new();
        payload_map.insert("label".into(), json!(label));
        payload_map.insert("description".into(), json!(description));
        payload_map.insert("domains".into(), domains_val);
        payload_map.insert("ranges".into(), ranges_val);
        payload_map.insert("parents".into(), parents_val);
        payload_map.insert("datatype".into(), json!(datatype));
        payload_map.insert("feedback_kind".into(), json!(kind));
        payload_map.insert("reason".into(), json!(reason));
        payload_map.insert("current_definition".into(), json!(opt_str(args, "current_definition")));
        payload_map.insert("example".into(), json!(opt_str(args, "example")));
        payload_map.insert("evidence".into(), evidence.to_json());
        payload_map.insert("via_token".into(), json!(ctx.via_token));
        let payload = Value::Object(payload_map);

        let existing: Option<(Uuid, String, Option<String>)> = sqlx::query_as(
            "SELECT id, status, reason FROM ontology_proposals WHERE kb_id = ? AND section = ? AND `key` = ?",
        )
        .bind(kb_id)
        .bind(section)
        .bind(key)
        .fetch_optional(pool)
        .await
        .ok()
        .flatten();

        match existing {
            Some((pid, status, rej_reason)) if status == "rejected" => {
                record_feedback_audit(
                    pool, kb_id, actor, ctx.via_token, "ontology_feedback.skipped",
                    "ontology_proposal", Some(pid), kind, "previously_rejected", reason, &evidence,
                )
                .await;
                let mut m = Map::new();
                m.insert("submitted".into(), json!(false));
                m.insert("outcome".into(), json!("previously_rejected"));
                m.insert("proposal_id".into(), json!(pid));
                m.insert("rejection_reason".into(), json!(rej_reason));
                m.insert("key".into(), json!(key));
                m.insert("section".into(), json!(section));
                return outcome_result(tool, m, &evidence, ctx.via_token);
            }
            Some((pid, status, _)) if status == "adopted" => {
                record_feedback_audit(
                    pool, kb_id, actor, ctx.via_token, "ontology_feedback.skipped",
                    "ontology_proposal", Some(pid), kind, "already_adopted", reason, &evidence,
                )
                .await;
                let mut m = Map::new();
                m.insert("submitted".into(), json!(false));
                m.insert("outcome".into(), json!("already_adopted"));
                m.insert("proposal_id".into(), json!(pid));
                return outcome_result(tool, m, &evidence, ctx.via_token);
            }
            Some((pid, _, _)) => {
                let upd = sqlx::query(
                    "UPDATE ontology_proposals \
                     SET payload = ?, serves = ?, signatures = ?, proposed_by = 'mcp_agent' \
                     WHERE id = ? AND kb_id = ? AND status = 'open'",
                )
                .bind(&payload)
                .bind(&serves_val)
                .bind(&signatures_val)
                .bind(pid)
                .bind(kb_id)
                .execute(pool)
                .await;
                if let Err(e) = upd {
                    return fail(tool, format!("failed to refresh proposal: {e}"), None);
                }
                record_feedback_audit(
                    pool, kb_id, actor, ctx.via_token, "ontology_feedback.submitted",
                    "ontology_proposal", Some(pid), kind, "refreshed", reason, &evidence,
                )
                .await;
                let mut m = Map::new();
                m.insert("submitted".into(), json!(true));
                m.insert("outcome".into(), json!("refreshed"));
                m.insert("proposal_id".into(), json!(pid));
                m.insert("key".into(), json!(key));
                m.insert("section".into(), json!(section));
                return outcome_result(tool, m, &evidence, ctx.via_token);
            }
            None => {
                let pid = Uuid::now_v7();
                let ins = sqlx::query(
                    "INSERT INTO ontology_proposals \
                     (id, kb_id, section, `key`, payload, status, proposed_by, serves, signatures) \
                     VALUES (?, ?, ?, ?, ?, 'open', 'mcp_agent', ?, ?)",
                )
                .bind(pid)
                .bind(kb_id)
                .bind(section)
                .bind(key)
                .bind(&payload)
                .bind(&serves_val)
                .bind(&signatures_val)
                .execute(pool)
                .await;
                if let Err(e) = ins {
                    return fail(tool, format!("failed to insert proposal: {e}"), None);
                }
                record_feedback_audit(
                    pool, kb_id, actor, ctx.via_token, "ontology_feedback.submitted",
                    "ontology_proposal", Some(pid), kind, "created", reason, &evidence,
                )
                .await;
                let mut m = Map::new();
                m.insert("submitted".into(), json!(true));
                m.insert("outcome".into(), json!("created"));
                m.insert("proposal_id".into(), json!(pid));
                m.insert("key".into(), json!(key));
                m.insert("section".into(), json!(section));
                return outcome_result(tool, m, &evidence, ctx.via_token);
            }
        }
    }

    // C. 能力问题反馈 → competency_questions（origin='agent', status='proposed'）
    if matches!(kind, "missing_competency_question" | "wrong_competency_question") {
        let Some(question) = opt_str(args, "question").or_else(|| opt_str(args, "key")) else {
            return fail(tool, "question is required for competency question feedback", Some("question"));
        };
        let duplicate = competency_questions::exists_text(pool, kb_id, question)
            .await
            .unwrap_or(false);
        if duplicate {
            record_feedback_audit(
                pool, kb_id, actor, ctx.via_token, "ontology_feedback.skipped",
                "competency_question", None, kind, "duplicate_question", reason, &evidence,
            )
            .await;
            let mut m = Map::new();
            m.insert("submitted".into(), json!(false));
            m.insert("outcome".into(), json!("duplicate_question"));
            m.insert("question".into(), json!(question));
            return outcome_result(tool, m, &evidence, ctx.via_token);
        }
        let expected_answer = opt_str(args, "expected_answer");
        let qid = match competency_questions::create(
            pool,
            kb_id,
            competency_questions::NewQuestion {
                question,
                expected_answer,
                needs: None,
                origin: "agent",
                status: "proposed",
                created_by: Some(actor),
            },
        )
        .await
        {
            Ok(id) => id,
            Err(e) => return fail(tool, format!("failed to create competency question: {e}"), None),
        };
        record_feedback_audit(
            pool, kb_id, actor, ctx.via_token, "ontology_feedback.submitted",
            "competency_question", Some(qid), kind, "created", reason, &evidence,
        )
        .await;
        let mut m = Map::new();
        m.insert("submitted".into(), json!(true));
        m.insert("outcome".into(), json!("created"));
        m.insert("question_id".into(), json!(qid));
        m.insert("question".into(), json!(question));
        return outcome_result(tool, m, &evidence, ctx.via_token);
    }

    // D. missing_page：有正文建草稿（供 curator 审后发布），没正文也建最小草稿并在 title/body 里标明意图
    if kind == "missing_page" {
        let title = opt_str(args, "title")
            .or_else(|| opt_str(args, "key"))
            .unwrap_or("");
        if title.is_empty() {
            return fail(tool, "title (or key) is required for missing_page", Some("title"));
        }
        let body = opt_str(args, "body")
            .or_else(|| opt_str(args, "definition"))
            .or(reason)
            .unwrap_or("");
        let domain_id = match parse_uuid_opt(args, "domain_id") {
            Ok(v) => v,
            Err(e) => return fail(tool, e, Some("domain_id")),
        };
        let links = match parse_links(args) {
            Ok(l) => l.unwrap_or_default(),
            Err(e) => return fail(tool, e, Some("links")),
        };
        match write_agent_draft(
            ctx, domain_id, title, opt_str(args, "slug"), opt_str(args, "summary"), body,
            None, links, false,
        )
        .await
        {
            Ok((page, links_out, created)) => {
                record_feedback_audit(
                    pool, kb_id, actor, ctx.via_token, "ontology_feedback.submitted",
                    "ontology_page", Some(page.id), kind, "page_draft_created", reason, &evidence,
                )
                .await;
                let mut m = Map::new();
                m.insert("submitted".into(), json!(true));
                m.insert("outcome".into(), json!("page_draft_created"));
                m.insert("page_id".into(), json!(page.id));
                m.insert("slug".into(), json!(page.slug));
                m.insert("status".into(), json!(page.status));
                m.insert("draft_created".into(), json!(created));
                m.insert("links".into(), json!(links_out));
                return outcome_result(tool, m, &evidence, ctx.via_token);
            }
            Err(msg) => return fail(tool, msg, None),
        }
    }

    fail(tool, "unsupported kind", Some("kind"))
}

// ─────────────────────────────────────────────────────────────────────────────
// 5. create_ontology_page_draft（写：只建 / 改自己的 agent 草稿）
// ─────────────────────────────────────────────────────────────────────────────

/// 建或改 agent 草稿的内部共用实现。
///
/// `existing_target` 为 Some((page, clear_domain_sentinel)) 时执行更新：
/// - 仅允许 `status == 'draft'` 且 `created_via == 'agent'` 且 `created_by == actor`；
/// - `domain_arg`：`None` 保留原域，`Some(None)` 清空，`Some(Some(did))` 改域。
#[allow(clippy::too_many_arguments)]
async fn write_agent_draft(
    ctx: &ToolCtx<'_>,
    domain_id: Option<Uuid>,
    title: &str,
    slug: Option<&str>,
    summary: Option<&str>,
    body: &str,
    existing: Option<(&utopia_core::models::OntologyPageRow, Option<Option<Uuid>>)>,
    links: Vec<(String, Uuid)>,
    links_provided: bool,
) -> Result<(utopia_core::models::OntologyPageRow, Vec<utopia_core::models::PageLinkView>, bool), String> {
    let pool = &ctx.state.pool;
    let kb_id = ctx.kb_id;
    let Some(actor) = ctx.actor else {
        return Err("an authenticated user is required to write a page draft".into());
    };

    if let Some(did) = domain_id {
        match domains::get(pool, kb_id, did).await {
            Ok(Some(d)) if d.archived_at.is_none() => {}
            Ok(Some(_)) => return Err("cannot place a page into an archived domain".into()),
            Ok(None) => return Err("domain_id does not belong to this knowledge base".into()),
            Err(e) => return Err(format!("failed to load domain: {e}")),
        }
    }

    pages::validate_links(pool, kb_id, &links)
        .await
        .map_err(|e| format!("invalid links: {e}"))?;

    if let Some((page, domain_arg)) = existing {
        if page.status != "draft" || page.created_via != "agent" || page.created_by != Some(actor) {
            return Err(
                "agents can only edit their own drafts (created_via='agent'); published pages and other users' drafts cannot be modified"
                    .into(),
            );
        }
        let domain_arg = domain_arg.or_else(|| {
            if domain_id.is_some() {
                Some(domain_id)
            } else {
                None
            }
        });
        let updated = pages::update_page(
            pool,
            kb_id,
            page.id,
            Some(title).filter(|t| !t.trim().is_empty()),
            summary,
            if body.is_empty() && !title.is_empty() { None } else { Some(body) },
            domain_arg,
            actor,
        )
        .await
        .map_err(|e| format!("failed to update draft: {e}"))?
        .ok_or_else(|| "draft disappeared during update".to_string())?;

        let links_out = if links_provided {
            pages::replace_links(pool, kb_id, updated.id, &links)
                .await
                .map_err(|e| format!("failed to replace links: {e}"))?
        } else {
            pages::list_links(pool, kb_id, updated.id)
                .await
                .map_err(|e| format!("failed to load links: {e}"))?
        };

        let detail = audit::via_token(
            json!({
                "via_token": ctx.via_token,
                "slug": updated.slug,
                "domain_id": updated.domain_id,
                "origin": "mcp",
            }),
            ctx.via_token,
        );
        let _ = audit::record(
            pool,
            Some(kb_id),
            actor,
            "ontology_page.draft_updated",
            "ontology_page",
            Some(updated.id),
            detail,
        )
        .await;
        return Ok((updated, links_out, false));
    }

    let created = pages::create_page(
        pool,
        kb_id,
        domain_id,
        title,
        slug,
        summary,
        body,
        actor,
        "agent",
        ctx.via_token,
    )
    .await
    .map_err(|e| format!("failed to create page draft: {e}"))?;

    let links_out = if !links.is_empty() {
        pages::replace_links(pool, kb_id, created.id, &links)
            .await
            .map_err(|e| format!("failed to set links: {e}"))?
    } else {
        Vec::new()
    };

    let detail = audit::via_token(
        json!({
            "via_token": ctx.via_token,
            "slug": created.slug,
            "domain_id": created.domain_id,
            "origin": "mcp",
        }),
        ctx.via_token,
    );
    let _ = audit::record(
        pool,
        Some(kb_id),
        actor,
        "ontology_page.draft_created",
        "ontology_page",
        Some(created.id),
        detail,
    )
    .await;

    Ok((created, links_out, true))
}

pub(super) async fn create_ontology_page_draft(
    ctx: &ToolCtx<'_>,
    _sink: &mut ToolSink,
    args: &Value,
) -> ToolResult {
    let tool = "create_ontology_page_draft";
    if !ctx.can_write {
        return fail(tool, "this tool requires write scope and editor role on the knowledge base", None);
    }
    if ctx.actor.is_none() {
        return fail(tool, "an authenticated user is required to write a page draft", None);
    }

    // 状态红线：任何试图直接发布的状态参数一律拒绝（ADR 0076 §2：PAT 永不发布）。
    if let Some(raw_status) = args.get("status") {
        if !raw_status.is_null() && raw_status.as_str() != Some("draft") {
            return fail(
                tool,
                "agents can only create or edit draft pages (status='draft'); publishing is restricted to a curator or KB admin in a web session",
                Some("status"),
            );
        }
    }
    if args.get("publish").and_then(Value::as_bool) == Some(true)
        || args.get("published").and_then(Value::as_bool) == Some(true)
    {
        return fail(
            tool,
            "agents cannot publish pages directly; only status='draft' is allowed",
            Some("publish"),
        );
    }

    let pool = &ctx.state.pool;
    let kb_id = ctx.kb_id;

    let links = match parse_links(args) {
        Ok(l) => l.unwrap_or_default(),
        Err(e) => return fail(tool, e, Some("links")),
    };
    let links_provided = args.get("links").map(|v| !v.is_null()).unwrap_or(false);

    let requested_id = match parse_uuid_opt(args, "page_id") {
        Ok(v) => v,
        Err(e) => return fail(tool, e, Some("page_id")),
    };
    let slug_arg = opt_str(args, "slug");

    // 定位目标草稿：显式 page_id 优先，其次 slug；都没有则新建
    let existing_row = if let Some(pid) = requested_id {
        match pages::get_live(pool, kb_id, pid).await {
            Ok(Some(p)) => Some(p),
            Ok(None) => return fail(tool, "page_id does not refer to a live page in this knowledge base", Some("page_id")),
            Err(e) => return fail(tool, format!("page lookup failed: {e}"), None),
        }
    } else if let Some(s) = slug_arg {
        match sqlx::query_scalar::<_, Uuid>(
            "SELECT id FROM ontology_pages WHERE kb_id = ? AND slug = ? AND deleted_at IS NULL LIMIT 1",
        )
        .bind(kb_id)
        .bind(s)
        .fetch_optional(pool)
        .await
        {
            Ok(Some(id)) => match pages::get_live(pool, kb_id, id).await {
                Ok(p) => p,
                Err(e) => return fail(tool, format!("page lookup failed: {e}"), None),
            },
            Ok(None) => None,
            Err(e) => return fail(tool, format!("page lookup failed: {e}"), None),
        }
    } else {
        None
    };

    let domain_arg: Option<Option<Uuid>> = match args.get("domain_id") {
        None => None,
        Some(Value::Null) => Some(None),
        Some(v) => match v.as_str().and_then(|s| Uuid::parse_str(s.trim()).ok()) {
            Some(did) => Some(Some(did)),
            None => return fail(tool, "domain_id must be a uuid or null", Some("domain_id")),
        },
    };

    if let Some(existing) = &existing_row {
        if existing.status != "draft" {
            return fail(
                tool,
                "cannot update a published page through this tool; create a new draft page instead, or ask a curator to edit it in the web session",
                Some("page_id"),
            );
        }
        if existing.created_via != "agent" || existing.created_by != ctx.actor {
            return fail(
                tool,
                "agents can only edit their own agent-created drafts",
                Some("page_id"),
            );
        }
        let title = opt_str(args, "title").unwrap_or(&existing.title);
        let body: &str = match args.get("body") {
            Some(Value::String(s)) => s.as_str(),
            _ => existing.body.as_str(),
        };
        let summary: Option<&str> = match args.get("summary") {
            Some(Value::String(s)) => Some(s.as_str()),
            Some(Value::Null) => None,
            _ => existing.summary.as_deref(),
        };
        match write_agent_draft(
            ctx,
            None,
            title,
            None,
            summary,
            body,
            Some((existing, domain_arg)),
            links,
            links_provided,
        )
        .await
        {
            Ok((page, links_out, created)) => draft_ok_result(tool, page, links_out, created, ctx.via_token),
            Err(e) => fail(tool, e, None),
        }
    } else {
        let Some(title) = opt_str(args, "title") else {
            return fail(tool, "title is required to create a page draft", Some("title"));
        };
        let body = opt_str(args, "body").unwrap_or("");
        let domain_id = domain_arg.flatten();
        match write_agent_draft(
            ctx,
            domain_id,
            title,
            slug_arg,
            opt_str(args, "summary"),
            body,
            None,
            links,
            links_provided,
        )
        .await
        {
            Ok((page, links_out, created)) => draft_ok_result(tool, page, links_out, created, ctx.via_token),
            Err(e) => fail(tool, e, None),
        }
    }
}

fn draft_ok_result(
    tool: &str,
    page: utopia_core::models::OntologyPageRow,
    links_out: Vec<utopia_core::models::PageLinkView>,
    created: bool,
    via_token: Option<Uuid>,
) -> ToolResult {
    let status = page.status.clone();
    let id = page.id;
    let slug = page.slug.clone();
    let text = format!(
        "Saved agent draft page \"{}\" (slug: {}, status: {}). A curator or KB admin must review and publish it in the web session.",
        page.title, page.slug, page.status
    );
    let step = tool_step(tool, &text).field("created", created).json();
    let structured = json!({
        "page": page,
        "links": links_out,
        "created": created,
        "page_id": id,
        "slug": slug,
        "status": status,
        "via_token": via_token,
    });
    ToolResult::new(text, step).structured(structured)
}