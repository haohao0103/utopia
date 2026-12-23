//! Snippets 同步层（0077 Cut 1.1）。
//!
//! 支持 csv / json / glossary_md 三种 feed 格式，统一归一化为同一组片段字段，渲染成
//! 可检索的 Markdown 文档走既有摄入链路（分块、embedding、检索、external_key 身份、
//! missing_since 墓碑），并额外写一条 snippets 元数据行。
//!
//! 删除语义是**全集对账**：本轮 feed 中缺席的活文档打上 missing_since 墓碑；默认
//! 75% 删除比例 fail-safe，超过阈值时整轮拒绝、不改任何文档，需要 Editor 及以上
//! 显式传 `acknowledge_bulk_delete` 才放行。
//!
//! 域归属：feed 的 `domain_key`（csv 列 / json 字段）是显式归属，解析成本库未归档域后
//! 写入 `snippets.domain_id`，自动规则不再覆盖；未给出 `domain_key` 的条目仍按规则匹配。

use crate::ingest_sources::{
    ingest_item_with_outcome, sha_hex, Identity, IngestAction, SyncStats,
};
use crate::state::AppState;
use anyhow::{anyhow, bail, Context};
use serde::Serialize;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use utopia_core::models::Source;
use utopia_store::snippets::{SnippetUpsert, SourceDocumentState};
use uuid::Uuid;

const DEFAULT_DELETE_RATIO_THRESHOLD: f64 = 0.75;
const MAX_FEED_BYTES: usize = 8 * 1024 * 1024;
const MAX_DEFINITION_BYTES: usize = 60_000;

const SNIPPET_KINDS: &[&str] = &["term", "metric", "wiki", "csv_row", "custom"];

#[derive(Debug, Clone)]
pub struct SnippetsConfig {
    pub format: String,
    pub url: String,
    pub auth_header: Option<String>,
    pub delete_ratio_threshold: f64,
}

impl SnippetsConfig {
    pub fn parse(config: &Value) -> anyhow::Result<Self> {
        let obj = config
            .as_object()
            .ok_or_else(|| anyhow!("snippets source config must be a JSON object"))?;
        let url = obj
            .get("url")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| anyhow!("snippets source is missing config.url"))?;
        let parsed = reqwest::Url::parse(url).map_err(|e| anyhow!("Invalid snippets URL: {e}"))?;
        if !matches!(parsed.scheme(), "http" | "https") {
            bail!("snippets config.url must use http or https");
        }
        let format = match obj
            .get("format")
            .and_then(Value::as_str)
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
        {
            Some(f) => f,
            None => infer_format_from_url(url).ok_or_else(|| {
                anyhow!("snippets source is missing config.format (csv, json or glossary_md)")
            })?,
        };
        if !matches!(format.as_str(), "csv" | "json" | "glossary_md") {
            bail!(
                "unsupported snippets format `{format}`; expected csv, json or glossary_md"
            );
        }
        let delete_ratio_threshold = match obj.get("delete_ratio_threshold") {
            None | Some(Value::Null) => DEFAULT_DELETE_RATIO_THRESHOLD,
            Some(v) => {
                let n = v
                    .as_f64()
                    .ok_or_else(|| anyhow!("config.delete_ratio_threshold must be a number"))?;
                if !n.is_finite() || !(0.0..=1.0).contains(&n) {
                    bail!("config.delete_ratio_threshold must be between 0 and 1");
                }
                n
            }
        };
        let auth_header = obj
            .get("auth_header")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        Ok(Self {
            format,
            url: url.to_string(),
            auth_header,
            delete_ratio_threshold,
        })
    }
}

fn infer_format_from_url(url: &str) -> Option<String> {
    let path = reqwest::Url::parse(url).ok()?.path().to_ascii_lowercase();
    if path.ends_with(".csv") {
        Some("csv".into())
    } else if path.ends_with(".json") {
        Some("json".into())
    } else if path.ends_with(".md") || path.ends_with(".markdown") {
        Some("glossary_md".into())
    } else {
        None
    }
}

pub(crate) fn validate_config(config: &Value) -> utopia_core::AppResult<()> {
    SnippetsConfig::parse(config)
        .map(|_| ())
        .map_err(|e| utopia_core::AppError::Validation(e.to_string()))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnippetInput {
    pub key: String,
    pub title: String,
    pub kind: String,
    pub definition: Option<String>,
    pub formula: Option<String>,
    pub unit: Option<String>,
    pub owner: Option<String>,
    pub aliases: Vec<String>,
    pub tags: Vec<String>,
    /// feed 显式给出的业务域 key（0077 §5.1）；非空即显式归属，优先级高于自动规则。
    pub domain_key: Option<String>,
}

impl SnippetInput {
    fn render(&self) -> String {
        let mut out = format!("# {}\n", self.title);
        if let Some(def) = &self.definition {
            out.push('\n');
            out.push_str(def);
            out.push('\n');
        }
        let mut meta: Vec<String> = Vec::new();
        if let Some(formula) = &self.formula {
            meta.push(format!("- 公式: {formula}"));
        }
        if let Some(unit) = &self.unit {
            meta.push(format!("- 单位: {unit}"));
        }
        if let Some(owner) = &self.owner {
            meta.push(format!("- 负责人: {owner}"));
        }
        if !self.aliases.is_empty() {
            meta.push(format!("- 别名: {}", self.aliases.join(", ")));
        }
        if !self.tags.is_empty() {
            meta.push(format!("- 标签: {}", self.tags.join(", ")));
        }
        if !meta.is_empty() {
            out.push('\n');
            out.push_str(&meta.join("\n"));
            out.push('\n');
        }
        out
    }

    fn filename(&self) -> String {
        let cleaned: String = self
            .title
            .chars()
            .map(|c| {
                if c.is_alphanumeric() || matches!(c, ' ' | '-' | '_' | '.') {
                    c
                } else {
                    '-'
                }
            })
            .collect();
        let trimmed = truncate_utf8(cleaned.trim(), 60).trim().to_string();
        let stem = if trimmed.trim_matches('-').is_empty() {
            truncate_utf8(&self.key, 60).to_string()
        } else {
            trimmed
        };
        format!("{stem}.md")
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct SnippetSyncPreview {
    pub discovered: usize,
    pub added: usize,
    pub updated: usize,
    pub unchanged: usize,
    pub tombstoned: usize,
    pub live: usize,
    pub delete_ratio: f64,
    pub threshold: f64,
    pub would_refuse: bool,
}

/// 纯计算的对账预览：预览 API 与实际同步共用同一套判定，避免「预览说不拒、跑了却拒」。
pub fn compute_preview(
    inputs: &[SnippetInput],
    states: &[SourceDocumentState],
    threshold: f64,
) -> SnippetSyncPreview {
    let by_key: HashMap<&str, &SourceDocumentState> = states
        .iter()
        .map(|s| (s.external_key.as_str(), s))
        .collect();
    let input_keys: HashSet<&str> = inputs.iter().map(|i| i.key.as_str()).collect();

    let mut added = 0usize;
    let mut updated = 0usize;
    let mut unchanged = 0usize;
    for input in inputs {
        let sha = sha_hex(input.render().as_bytes());
        match by_key.get(input.key.as_str()) {
            None => added += 1,
            Some(state) if state.is_live() && state.sha256 == sha => unchanged += 1,
            Some(_) => updated += 1,
        }
    }
    let live = states.iter().filter(|s| s.is_live()).count();
    let tombstoned = states
        .iter()
        .filter(|s| s.is_live() && !input_keys.contains(s.external_key.as_str()))
        .count();
    let delete_ratio = if live == 0 {
        0.0
    } else {
        tombstoned as f64 / live as f64
    };
    let would_refuse = tombstoned > 0 && delete_ratio > threshold;
    SnippetSyncPreview {
        discovered: inputs.len(),
        added,
        updated,
        unchanged,
        tombstoned,
        live,
        delete_ratio,
        threshold,
        would_refuse,
    }
}

async fn fetch_feed(config: &SnippetsConfig) -> anyhow::Result<Vec<u8>> {
    let url = reqwest::Url::parse(&config.url)
        .map_err(|e| anyhow!("Invalid snippets URL `{}`: {e}", config.url))?;
    let http = crate::http_fetch::client_for(
        &url,
        crate::http_fetch::Reach::Operator,
        crate::http_fetch::Limits::default(),
    )
    .await?;
    let mut req = http.get(url);
    if let Some(auth) = &config.auth_header {
        req = req.header(reqwest::header::AUTHORIZATION, auth.as_str());
    }
    let resp = req.send().await?;
    if !resp.status().is_success() {
        bail!("HTTP {} from snippets feed", resp.status());
    }
    let bytes = resp.bytes().await?;
    if bytes.len() > MAX_FEED_BYTES {
        bail!(
            "snippets feed is {} bytes, exceeding the {} byte limit",
            bytes.len(),
            MAX_FEED_BYTES
        );
    }
    Ok(bytes.to_vec())
}

async fn load_inputs(config: &SnippetsConfig) -> anyhow::Result<Vec<SnippetInput>> {
    let bytes = fetch_feed(config).await?;
    let inputs = parse_feed(&config.format, &bytes)?;
    normalize_inputs(inputs)
}

pub async fn preview(state: &AppState, source: &Source) -> anyhow::Result<SnippetSyncPreview> {
    let config = SnippetsConfig::parse(&source.config)?;
    let inputs = load_inputs(&config).await?;
    let states = utopia_store::snippets::source_document_states(&state.pool, source.id).await?;
    Ok(compute_preview(
        &inputs,
        &states,
        config.delete_ratio_threshold,
    ))
}

pub async fn sync_snippets(
    state: &AppState,
    source: &Source,
    acknowledge_bulk_delete: bool,
) -> anyhow::Result<SyncStats> {
    let config = SnippetsConfig::parse(&source.config)?;
    let inputs = load_inputs(&config).await?;
    let states = utopia_store::snippets::source_document_states(&state.pool, source.id).await?;
    let preview = compute_preview(&inputs, &states, config.delete_ratio_threshold);

    if preview.would_refuse && !acknowledge_bulk_delete {
        return Ok(SyncStats {
            discovered: inputs.len(),
            unchanged: preview.unchanged,
            tombstoned: preview.tombstoned,
            live: preview.live,
            threshold: config.delete_ratio_threshold,
            refused: true,
            ..Default::default()
        });
    }

    let mut states_by_key: HashMap<String, SourceDocumentState> = states
        .into_iter()
        .map(|s| (s.external_key.clone(), s))
        .collect();
    // feed 显式域 key → 本库未归档域；同一 key 在一轮同步里只解析一次。
    let mut explicit_domains: HashMap<String, Option<Uuid>> = HashMap::new();
    let mut stats = SyncStats {
        discovered: inputs.len(),
        ..Default::default()
    };

    for input in &inputs {
        let prior = states_by_key.remove(&input.key);
        let body = input.render();
        let filename = input.filename();
        let outcome = ingest_item_with_outcome(
            state,
            source.kb_id,
            source.id,
            &input.key,
            Identity::StableId,
            &filename,
            "text/markdown",
            body.as_bytes(),
            None,
        )
        .await?;
        match outcome.action {
            IngestAction::Created => stats.created += 1,
            IngestAction::Updated | IngestAction::Moved => stats.updated += 1,
            IngestAction::Unchanged => {
                if prior.as_ref().is_some_and(|s| !s.is_live()) {
                    stats.updated += 1;
                } else {
                    stats.unchanged += 1;
                }
            }
            IngestAction::Duplicate(_) => stats.unchanged += 1,
            IngestAction::Tombstoned => {}
        }

        let document_id = match outcome.action {
            IngestAction::Duplicate(id) => id,
            _ => utopia_store::documents::find_by_external_key(&state.pool, source.id, &input.key)
                .await?
                .map(|doc| doc.id)
                .ok_or_else(|| {
                    anyhow!(
                        "snippet `{}` was ingested but its document row could not be found",
                        input.key
                    )
                })?,
        };

        let aliases = (!input.aliases.is_empty()).then(|| serde_json::json!(input.aliases));
        let tags = (!input.tags.is_empty()).then(|| serde_json::json!(input.tags));
        let explicit_domain_id = match input.domain_key.as_deref() {
            None => None,
            Some(key) => {
                if let Some(cached) = explicit_domains.get(key) {
                    *cached
                } else {
                    let resolved = utopia_store::domains::resolve_domain_by_key(
                        &state.pool,
                        source.kb_id,
                        key,
                    )
                    .await?
                    .map(|d| d.id);
                    if resolved.is_none() {
                        tracing::warn!(
                            source_id = %source.id,
                            domain_key = key,
                            "snippets feed domain_key does not resolve to an active domain in this knowledge base"
                        );
                    }
                    explicit_domains.insert(key.to_string(), resolved);
                    resolved
                }
            }
        };
        let row = SnippetUpsert {
            kb_id: source.kb_id,
            source_id: source.id,
            document_id,
            external_key: &input.key,
            kind: &input.kind,
            title: &input.title,
            aliases: aliases.as_ref(),
            tags: tags.as_ref(),
            definition: input.definition.as_deref(),
            formula: input.formula.as_deref(),
            unit: input.unit.as_deref(),
            owner: input.owner.as_deref(),
            domain_key: input.domain_key.as_deref(),
            domain_id: explicit_domain_id,
        };
        utopia_store::snippets::upsert(&state.pool, &row).await?;
    }

    let seen_keys: Vec<String> = inputs.iter().map(|i| i.key.clone()).collect();
    utopia_store::documents::reconcile_missing(&state.pool, source.id, &seen_keys)
        .await
        .map_err(anyhow::Error::from)?;

    stats.tombstoned = preview.tombstoned;
    stats.live = preview.live;
    stats.threshold = config.delete_ratio_threshold;
    Ok(stats)
}

/// 写入 source_sync_runs.summary 与审计账本的统一分类计数。
pub fn summary(stats: &SyncStats) -> Value {
    serde_json::json!({
        "added": stats.created,
        "updated": stats.updated,
        "unchanged": stats.unchanged,
        "tombstoned": stats.tombstoned,
        "refused": if stats.refused { 1 } else { 0 },
    })
}

pub fn refusal_reason(stats: &SyncStats) -> String {
    format!(
        "bulk delete refused: would tombstone {} of {} live snippets ({:.1}% > {:.1}%); \
         pass acknowledge_bulk_delete to proceed",
        stats.tombstoned,
        stats.live,
        stats.delete_ratio(),
        stats.threshold * 100.0
    )
}

fn normalize_inputs(mut inputs: Vec<SnippetInput>) -> anyhow::Result<Vec<SnippetInput>> {
    if inputs.is_empty() {
        bail!("snippets feed contains no entries");
    }
    let mut seen = HashSet::new();
    for (idx, input) in inputs.iter_mut().enumerate() {
        input.key = input.key.trim().to_string();
        if input.key.is_empty() {
            bail!("snippets feed entry {} has an empty key", idx + 1);
        }
        if input.key.len() > 512 {
            bail!(
                "snippet key `{}` exceeds the 512 byte limit",
                truncate_utf8(&input.key, 80)
            );
        }
        if !seen.insert(input.key.clone()) {
            bail!("duplicate snippet key `{}` in feed", input.key);
        }
        input.title = truncate_utf8(input.title.trim(), 512)
            .trim()
            .to_string();
        if input.title.is_empty() {
            input.title = truncate_utf8(&input.key, 512).to_string();
        }
        input.kind = input.kind.trim().to_ascii_lowercase();
        if input.kind.is_empty() {
            input.kind = "term".into();
        }
        if !SNIPPET_KINDS.contains(&input.kind.as_str()) {
            bail!(
                "snippet `{}` has unsupported kind `{}`; expected one of {}",
                input.key,
                input.kind,
                SNIPPET_KINDS.join(", ")
            );
        }
        input.definition = input
            .definition
            .take()
            .map(|d| truncate_utf8(d.trim(), MAX_DEFINITION_BYTES).trim().to_string())
            .filter(|d| !d.is_empty());
        input.formula = input
            .formula
            .take()
            .map(|d| truncate_utf8(d.trim(), 2048).trim().to_string())
            .filter(|d| !d.is_empty());
        input.unit = input
            .unit
            .take()
            .map(|d| truncate_utf8(d.trim(), 128).trim().to_string())
            .filter(|d| !d.is_empty());
        input.owner = input
            .owner
            .take()
            .map(|d| truncate_utf8(d.trim(), 255).trim().to_string())
            .filter(|d| !d.is_empty());
        input.domain_key = input
            .domain_key
            .take()
            .map(|d| truncate_utf8(d.trim(), 255).trim().to_string())
            .filter(|d| !d.is_empty());
        input.aliases = dedup_clean(std::mem::take(&mut input.aliases));
        input.tags = dedup_clean(std::mem::take(&mut input.tags));
    }
    Ok(inputs)
}

fn dedup_clean(items: Vec<String>) -> Vec<String> {
    let mut seen = HashSet::new();
    items
        .into_iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty() && seen.insert(s.clone()))
        .collect()
}

fn truncate_utf8(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

pub fn parse_feed(format: &str, bytes: &[u8]) -> anyhow::Result<Vec<SnippetInput>> {
    match format {
        "csv" => parse_csv(bytes),
        "json" => parse_json(bytes),
        "glossary_md" | "md" | "markdown" => parse_glossary_md(bytes),
        other => bail!("unsupported snippets format `{other}`"),
    }
}

fn decode_utf8(bytes: &[u8]) -> anyhow::Result<&str> {
    let text = std::str::from_utf8(bytes).context("snippets feed is not valid UTF-8")?;
    Ok(text.strip_prefix('\u{feff}').unwrap_or(text))
}

fn parse_csv(bytes: &[u8]) -> anyhow::Result<Vec<SnippetInput>> {
    let text = decode_utf8(bytes)?;
    let mut reader = csv::ReaderBuilder::new()
        .has_headers(true)
        .flexible(true)
        .from_reader(text.as_bytes());
    let headers: HashMap<String, usize> = reader
        .headers()
        .context("failed to read CSV header row")?
        .iter()
        .enumerate()
        .map(|(i, h)| (h.trim().trim_start_matches('\u{feff}').to_ascii_lowercase(), i))
        .collect();
    if !headers.contains_key("term")
        && !headers.contains_key("title")
        && !headers.contains_key("key")
    {
        bail!("CSV snippets feed needs at least one of the columns: term, title, key");
    }
    let mut inputs = Vec::new();
    for (idx, record) in reader.records().enumerate() {
        let row_no = idx + 2;
        let record = record.with_context(|| format!("failed to read CSV row {row_no}"))?;
        let field = |name: &str| -> Option<String> {
            headers
                .get(name)
                .and_then(|i| record.get(*i))
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        };
        let title = field("term").or_else(|| field("title"));
        let Some(key) = field("key").or_else(|| title.clone()) else {
            bail!("CSV row {row_no} is missing term/title/key");
        };
        let kind = field("kind").unwrap_or_else(|| "csv_row".into());
        inputs.push(SnippetInput {
            title: title.unwrap_or_else(|| key.clone()),
            key,
            kind,
            definition: field("definition").or_else(|| field("description")),
            formula: field("formula"),
            unit: field("unit"),
            owner: field("owner"),
            aliases: parse_list_text(field("aliases")),
            tags: parse_list_text(field("tags")),
            domain_key: field("domain_key"),
        });
    }
    Ok(inputs)
}

fn parse_list_text(value: Option<String>) -> Vec<String> {
    let Some(raw) = value else {
        return Vec::new();
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    if trimmed.starts_with('[') {
        if let Ok(items) = serde_json::from_str::<Vec<String>>(trimmed) {
            return items;
        }
    }
    trimmed
        .split([';', '|', ','])
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

fn parse_list_json(value: Option<&Value>) -> Vec<String> {
    match value {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|v| v.as_str().map(|s| s.trim().to_string()))
            .filter(|s| !s.is_empty())
            .collect(),
        Some(Value::String(s)) => parse_list_text(Some(s.clone())),
        Some(_) => Vec::new(),
    }
}

fn json_str(obj: &serde_json::Map<String, Value>, names: &[&str]) -> Option<String> {
    names.iter().find_map(|name| {
        obj.get(*name)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    })
}

fn parse_json(bytes: &[u8]) -> anyhow::Result<Vec<SnippetInput>> {
    let text = decode_utf8(bytes)?;
    let value: Value = serde_json::from_str(text).context("snippets JSON feed is not valid JSON")?;
    let items: &Vec<Value> = value
        .as_array()
        .or_else(|| value.get("items").and_then(Value::as_array))
        .or_else(|| value.get("snippets").and_then(Value::as_array))
        .ok_or_else(|| {
            anyhow!("JSON snippets feed must be an array or an object with items[] / snippets[]")
        })?;
    let mut inputs = Vec::with_capacity(items.len());
    for (idx, item) in items.iter().enumerate() {
        let obj = item
            .as_object()
            .ok_or_else(|| anyhow!("JSON snippets item {} is not an object", idx + 1))?;
        let title = json_str(obj, &["term", "title", "name"])
            .ok_or_else(|| anyhow!("JSON snippets item {} is missing term/title", idx + 1))?;
        let key = json_str(obj, &["key", "id"]).unwrap_or_else(|| title.clone());
        inputs.push(SnippetInput {
            key,
            title,
            kind: json_str(obj, &["kind"]).unwrap_or_else(|| "term".into()),
            definition: json_str(obj, &["definition", "content", "body"]),
            formula: json_str(obj, &["formula"]),
            unit: json_str(obj, &["unit"]),
            owner: json_str(obj, &["owner"]),
            aliases: parse_list_json(obj.get("aliases")),
            tags: parse_list_json(obj.get("tags")),
            domain_key: json_str(obj, &["domain_key"]),
        });
    }
    Ok(inputs)
}

fn escape_md_heading(s: &str) -> String {
    s.trim().trim_end_matches('#').trim().to_string()
}

/// Markdown 术语表：`## 术语` 起一条，标题后的正文是定义（若没有二级标题，则一级标题当条目；
/// 首部只有一级标题且后面紧跟更深标题时，一级标题视为文档标题忽略）。
fn parse_glossary_md(bytes: &[u8]) -> anyhow::Result<Vec<SnippetInput>> {
    let text = decode_utf8(bytes)?;
    let lines: Vec<&str> = text.lines().map(|l| l.trim_end_matches('\r')).collect();

    struct Heading {
        line: usize,
        level: usize,
        title: String,
    }
    let mut headings: Vec<Heading> = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        let level = line.chars().take_while(|c| *c == '#').count();
        if level == 0 || level > 6 {
            continue;
        }
        let rest = &line[level..];
        if !rest.starts_with(' ') && !rest.is_empty() {
            continue;
        }
        let title = escape_md_heading(rest);
        if title.is_empty() {
            continue;
        }
        headings.push(Heading {
            line: i,
            level,
            title,
        });
    }
    if headings.is_empty() {
        bail!("Markdown glossary has no headings; use `## Term` followed by its definition");
    }
    let entry_level = headings
        .iter()
        .map(|h| h.level)
        .filter(|level| *level >= 2)
        .min()
        .unwrap_or(1);

    let mut entries: Vec<SnippetInput> = Vec::new();
    for (idx, heading) in headings.iter().enumerate() {
        if heading.level != entry_level {
            continue;
        }
        let body_start = heading.line + 1;
        let body_end = headings
            .iter()
            .skip(idx + 1)
            .find(|h| h.level <= entry_level)
            .map(|h| h.line)
            .unwrap_or(lines.len());
        if body_start >= body_end {
            continue;
        }
        let definition = lines[body_start..body_end]
            .join("\n")
            .trim()
            .to_string();
        if definition.is_empty() {
            continue;
        }
        entries.push(SnippetInput {
            key: heading.title.clone(),
            title: heading.title.clone(),
            kind: "term".into(),
            definition: Some(definition),
            formula: None,
            unit: None,
            owner: None,
            aliases: Vec::new(),
            tags: Vec::new(),
            domain_key: None,
        });
    }
    if entries.is_empty() {
        bail!("Markdown glossary has headings but no entries with a definition");
    }
    Ok(entries)
}

impl SyncStats {
    fn delete_ratio(&self) -> f64 {
        if self.live == 0 {
            0.0
        } else {
            self.tombstoned as f64 / self.live as f64
        }
    }
}

#[cfg(test)]
#[path = "snippets_sync_tests.rs"]
mod snippets_sync_tests;

#[cfg(test)]
#[path = "snippets_sync_db_tests.rs"]
mod snippets_sync_db_tests;