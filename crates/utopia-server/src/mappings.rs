//! 问数语义映射的 Agentic 探索：读挂载源的 schema + KB 既有概念，让 LLM 提议
//! "业务概念（Metric/Dimension 实体）→ 数据资产定义" 的映射。
//!
//! 提议写进 `concept_mappings`（status = proposed）→ Review 页自成一档，
//! Confirm / Reject 之后 status 变 confirmed，问数只读确认过的那些。
//!
//! **从前它是一条 0.6 置信的 `mapped_to` 事实**,借「低置信事实」那一档露面。
//! 搬出来的理由见 0011:它不是关于世界的断言,是配置——而「确认」这个动作
//! 当时是 `UPDATE facts SET confidence = 1.0`,原地改一张不许原地改的表。
//! agent 只提议，口径生效权在人——与消解"宁分勿合"同一哲学。

use crate::llm_util;
use crate::state::AppState;
use serde_json::{json, Value};
use utopia_store::exploration_runs::drop_reason;
use uuid::Uuid;

const MAX_SCHEMA_CHARS: usize = 12_000;

/// schema 文本开头那一句图例：列行里的方括号是什么
const COLUMN_MARKERS: &str =
    "Column markers: [PK] single-column primary key; [FK→schema.table] foreign key to that table.
";

/// schema 文本里的一列：`  名字 类型 [PK, FK→schema.table] -- 注释`。
///
/// 键标记放在类型后面、注释前面，用方括号：`-- ` 已经是注释的分隔，写成 `-- PK`
/// 就与一条内容恰好是「PK」的注释分不开。主键又是外键（一对一的扩展表）两个都标。
/// 可空不写进来：宽表上几乎每列都是 NOT NULL，每列多十几个字符会让
/// `MAX_SCHEMA_CHARS` 装下的列明显变少，而两个提示词都用不到它（#502）
fn column_line(c: &crate::query_engine::SchemaColumn) -> String {
    let mut marks = Vec::new();
    if c.is_primary_key {
        marks.push("PK".to_string());
    }
    if let Some(target) = &c.references_table {
        marks.push(format!("FK→{target}"));
    }
    let marks = if marks.is_empty() {
        String::new()
    } else {
        format!(" [{}]", marks.join(", "))
    };
    let comment = c
        .comment
        .as_deref()
        .map(|x| format!(" -- {x}"))
        .unwrap_or_default();
    format!(
        "  {} {}{marks}{comment}
",
        c.column, c.data_type
    )
}

/// 一轮允许提几条口径。
///
/// **上限跟着 schema 的大小走。** 写死的 12 对一个三张表的小库绰绰有余，
/// 对一张八十列的宽表就是覆盖率的天花板：实测 TPC-H 八张表、二十四条口径，
/// 十二条上限之下覆盖率 25%，漏掉的包括那条出现在七条基准查询里的核心收入
/// 口径（#501）。
///
/// 每张表三条是个估计而不是定律——一张事实表值得的口径远多于三条，一张
/// 码表一条都不值。它只需要比常数强：**规模大的时候不至于一开始就封顶**。
/// 下限仍是 12，小 schema 不该因此缩水；上限 60 挡住提示词与一轮人工审阅
/// 的规模。
fn proposal_cap(tables: i32) -> i32 {
    (tables * 3).clamp(12, 60)
}

/// 模型回的 JSON 常裹着代码栅栏；剥掉它。
fn json_body(reply: &str) -> &str {
    reply
        .trim()
        .trim_start_matches("```json")
        .trim_start_matches("```")
        .trim_end_matches("```")
        .trim()
}

/// 一轮描述最多留几个问题。多了没人答；八个已经是一页
const MAX_DATA_QUESTIONS: usize = 8;

/// 已采纳对齐在口径提示词里的那一段（0076 cut 3）。空列表 → 空串，提示词照旧。
/// 上限 80 条：提示词有预算，对齐多了截断——排序按 key，截掉的是稳定的尾巴
fn aligned_section(aligned: &[(String, Value)]) -> String {
    if aligned.is_empty() {
        return String::new();
    }
    let lines: Vec<String> = aligned
        .iter()
        .take(80)
        .map(|(key, p)| {
            format!(
                "{} ({}) on {}.{} [{}]",
                p["label"].as_str().unwrap_or(key),
                key,
                p["source"]["source"].as_str().unwrap_or(""),
                p["source"]["table"].as_str().unwrap_or(""),
                p["source"]["expr"].as_str().unwrap_or(""),
            )
        })
        .collect();
    format!(
        "Adopted attribute alignments (a person confirmed these columns ARE these business \
         attributes — build definitions over them and cite their names in rationale):\n{}\n",
        lines.join("\n")
    )
}

/// 开放图陈述在口径提示词里的那一段（0076 cut 3）。签名已按计数降序——
/// 业务里说得最多的形状排前面，截断截掉的是长尾。空 → 空串，提示词照旧
fn open_statements_section(sigs: &[utopia_store::phrase_bindings::PhraseSignature]) -> String {
    if sigs.is_empty() {
        return String::new();
    }
    let lines: Vec<String> = sigs
        .iter()
        .take(40)
        .map(|s| {
            let example = s.examples.first().map(String::as_str).unwrap_or("");
            format!("{} ({} statements) e.g. {}", s.phrase, s.count, example)
        })
        .collect();
    format!(
        "Open-graph statements extracted from this base's documents (how people actually talk \
         about the business — prefer these phrasings when naming concepts):\n{}\n",
        lines.join("\n")
    )
}

/// 模型回的 `{"description": …, "questions": […]}`。描述空的整个不要——
/// 一个空描述盖掉上一轮的好描述，比没写更糟
fn parse_description(reply: &str) -> Option<(String, Vec<String>)> {
    let v: serde_json::Value = serde_json::from_str(json_body(reply)).ok()?;
    let description = v["description"].as_str()?.trim().to_string();
    if description.is_empty() {
        return None;
    }
    let questions = v["questions"]
        .as_array()
        .map(|qs| {
            qs.iter()
                .filter_map(|q| q.as_str())
                .map(str::trim)
                .filter(|q| !q.is_empty())
                .map(str::to_string)
                .take(MAX_DATA_QUESTIONS)
                .collect()
        })
        .unwrap_or_default();
    Some((description, questions))
}

/// 探索写库的数据描述，并列出它拿不准的地方（#570）。
///
/// **两半，两个来路。** schema 与注释说了的——一行是什么、键、单位、码值、时间轴、
/// 哪两列长得像——探索读得出来，这里写；schema 没说的——测试单不算数、有效订单是
/// 2/3/4、GMV 用实付不用优惠前——探索生成不了，**而且不能猜**：猜出来的约定进了
/// 提示词，问数会照着算，比没有更糟。所以拿不准的写成问题，人答，答案进
/// `data_conventions`，这里不碰那一列。
///
/// 语言跟本体语言走（0004：生成的文字跟语料走，不跟界面走）。
async fn describe_data(
    state: &AppState,
    client: &utopia_llm::LlmClient,
    settings: &utopia_core::models::LlmSettings,
    kb: &utopia_core::models::KnowledgeBase,
    schema_txt: &str,
) -> anyhow::Result<()> {
    let lang = if kb.ontology_lang == "zh" {
        "Chinese"
    } else {
        "English"
    };
    let prompt = format!(
        "You are documenting a database for analysts who will ask questions about it in plain \
         language. Reply with ONLY a JSON object {{\"description\": \"...\", \"questions\": [\"...\"]}}.\n\
         description ({lang}, 10 to 20 short lines): what each table is a table of and what one \
         row is; which columns are keys; the unit of money and quantity columns ONLY where a \
         comment states it; what status or code values mean ONLY where a comment states it; \
         which columns are the time axis; which columns look alike and how they differ (gross vs \
         net, list vs paid). State only what the schema and its comments say. Do not invent \
         business rules, thresholds, or which rows count.\n\
         questions ({lang}, at most {MAX_DATA_QUESTIONS}): the conventions you would need to \
         compute business figures correctly but the schema does not state, each phrased so the \
         owner of the data can answer in one line — which status values count, whether flagged \
         rows (test, internal, gift) are excluded, which of two similar amount columns is the \
         figure, units where no comment states them, whether net figures subtract refunds. Ask \
         only what the schema leaves open.\n\
         Schemas:\n{schema_txt}"
    );
    let _permit = llm_util::acquire_chat(state, settings).await;
    let reply = client
        .chat(&[utopia_llm::ChatMessage {
            role: "user".into(),
            content: prompt,
        }])
        .await?;
    let Some((description, questions)) = parse_description(&reply) else {
        anyhow::bail!(
            "description reply did not parse: {}",
            reply.chars().take(120).collect::<String>()
        );
    };
    utopia_store::kbs::set_data_description(&state.pool, kb.id, &description, &questions).await?;
    tracing::info!(kb_id = %kb.id, lines = description.lines().count(), questions = questions.len(), "数据描述已写");
    Ok(())
}

/// Metric / Dimension 两个概念类的键与定义（0076 cut 1）。
///
/// **从前探索发现缺类就悄悄建**（`ensure_concept_types`）——一条写本体的 agent
/// 路径，0012 不许。现在缺类时：口径提议照旧丢在 `type` 原因上，而本体提案的
/// 词表里带着这两个类的定义，模型对着用到量/维度的表把它们提出来，人采纳了
/// 类再重跑，口径才落得下去。人写口径那条路（mapping_routes::create）也读这份
/// 定义给错误提示，不再代建
pub(crate) const CONCEPT_TYPES: [(&str, &str, &str); 2] = [
    (
        "metric",
        "Metric",
        "An aggregatable business quantity (revenue, order count, average ticket) that maps to a definition in a mounted database.",
    ),
    (
        "dimension",
        "Dimension",
        "A group-by attribute (region, month, product line) that maps to a column in a mounted database.",
    ),
];

/// 一轮探索开账、干活、收账（#503）。
///
/// **先开行再干活**：跑挂了的那一轮也留一行，因为「失败」与「跑了但一条都没提」
/// 从前在页面上都是「没有新提议」，而该做的事完全不同。
pub async fn explore_mappings(state: &AppState, kb_id: Uuid) -> anyhow::Result<()> {
    let run = utopia_store::exploration_runs::start(&state.pool, kb_id).await?;
    match explore(state, kb_id, run).await {
        Ok(()) => Ok(()),
        Err(e) => {
            // 报错路径上的失败不该淹掉它要报的那件事（与 `source_name` 同一条理由）
            let _ = utopia_store::exploration_runs::fail(&state.pool, run, &e.to_string()).await;
            Err(e)
        }
    }
}

async fn explore(state: &AppState, kb_id: Uuid, run: Uuid) -> anyhow::Result<()> {
    let kb = utopia_store::kbs::get(&state.pool, kb_id).await?;
    let settings = utopia_store::settings::get(&state.pool, kb.workspace_id)
        .await?
        .ok_or_else(|| anyhow::anyhow!("Chat model not configured"))?;
    let client = llm_util::chat_client(&settings)
        .ok_or_else(|| anyhow::anyhow!("Chat model not configured"))?;

    let sources = utopia_store::datasources::mounted(&state.pool, kb_id).await?;
    if sources.is_empty() {
        anyhow::bail!("No data sources mounted");
    }

    // 各源 schema（引擎直读，保证新鲜；限量防 prompt 爆炸）+ 列画像证据（0076：
    // SQL 算的统计跟在列行后面，模型判断、SQL 计数；没画过的列只有类型没有统计）
    //
    // **上限是跨源的一个总数。** 从前那个 `break` 只跳出当前源的列循环，
    // 下一个源接着往同一个字符串里追加——`MAX_SCHEMA_CHARS` 读起来像个上限，
    // 实际上是「每个源各自超一次」的下限。
    let mut schema_txt = String::from(COLUMN_MARKERS);
    let mut tables_scanned = 0i32;
    let mut columns_scanned = 0i32;
    let mut truncated = false;
    for ds in &sources {
        if truncated {
            break;
        }
        let (engine, conn) = utopia_store::datasources::engine_and_conn(&state.pool, ds.id).await?;
        let cols = crate::query_engine::engine_for(&engine, &conn)?
            .fetch_schema()
            .await?;
        let profiles = utopia_store::column_profiles::for_source(&state.pool, kb_id, ds.id)
            .await
            .unwrap_or_default();
        schema_txt.push_str(&format!("\n=== source: {} ===\n", ds.name));
        let mut current = String::new();
        for c in cols {
            let key = format!("{}.{}", c.schema, c.table);
            if key != current {
                current = key.clone();
                tables_scanned += 1;
                schema_txt.push_str(&format!("table {key}:\n"));
            }
            columns_scanned += 1;
            schema_txt.push_str(&column_line(&c));
            if let Some(p) = profiles.iter().find(|p| {
                p.schema_name == c.schema && p.table_name == c.table && p.column_name == c.column
            }) {
                schema_txt.push_str(&crate::schema_profiling::profile_line(p));
            }
            if schema_txt.len() > MAX_SCHEMA_CHARS {
                schema_txt.push_str("(truncated)\n");
                truncated = true;
                break;
            }
        }
    }

    let cap = proposal_cap(tables_scanned);
    let source_list: Vec<String> = sources.iter().map(|d| d.name.clone()).collect();
    let _ = utopia_store::exploration_runs::scanned(
        &state.pool,
        run,
        &source_list,
        tables_scanned,
        columns_scanned,
        truncated,
        cap,
    )
    .await;

    // 先写库的数据描述与拿不准的问题，再提口径。**描述不依赖提议成不成**：
    // 提议那一步解析失败整轮报错，描述已经落下了；反过来描述写不出来也不该
    // 拖垮提议——它是顺手的，warn 一句继续
    if let Err(e) = describe_data(state, &client, &settings, &kb, &schema_txt).await {
        tracing::warn!(%kb_id, error = %e, "数据描述没写成，提议照常");
    }

    // 库表路的本体提案（0076 cut 1）：一表一类、每列归属，走 ontology_proposals，
    // 人采纳才成为本体。**失败不拖垮口径提议**——两条路各有各的产出，这里 warn 一句继续
    if let Err(e) = propose_table_ontology(state, kb_id, &kb, &sources, &client, &settings).await {
        tracing::warn!(%kb_id, error = %e, "库表路的本体提案没写成，口径照常");
    }

    // 既有概念（供归并复用，避免重复起名）
    let existing: Vec<(String,)> = sqlx::query_as(
        "SELECT e.canonical_name FROM entities e
         JOIN entity_types t ON t.id = e.type_id
         WHERE e.kb_id = $1 AND e.merged_into IS NULL AND t.key IN ('metric','dimension')
         ORDER BY e.canonical_name LIMIT 100",
    )
    .bind(kb_id)
    .fetch_all(&state.pool)
    .await?;
    let existing_names: Vec<String> = existing.into_iter().map(|(n,)| n).collect();

    // 人写的约定进提议的提示词。schema 里没有「测试单不算数」这句话，探索在宽表上
    // 0/18 正是因为它；有了这句，一条提议才可能长出 FILTER (WHERE is_test = 0)（#570）
    let conventions = kb
        .data_conventions
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("(none stated)");
    // 已采纳的属性对齐进提示词（0076 cut 3）：定义是对齐属性上的规则（0036 §4）。
    // 人采纳过的「这一列就是这个业务属性」比 schema 裸列可信——expr 优先用它的列，
    // rationale 引它的名字。没采纳过就没有这一段，口径照旧从 schema 提
    let aligned = utopia_store::ontology::exploration_adopted_attributes(&state.pool, kb_id)
        .await
        .unwrap_or_default();
    let aligned_txt = aligned_section(&aligned);
    // 开放图陈述进提示词（0076 cut 3）：业务语言那一半。文档抽出来的陈述说
    // 「Acme —located in→ London」，schema 说列——两半都在提示词里，口径才可能
    // 把业务说法落到列上。只给签名与例句（最多 40 条签名，计数多的在前），
    // 不给全量事实：提示词有预算，陈述多了截断
    let statements_txt = open_statements_section(
        &utopia_store::phrase_bindings::signatures(&state.pool, kb_id)
            .await
            .unwrap_or_default(),
    );
    let prompt = format!(
        "You are building the semantic layer of a BI system. Given database schemas, propose \
         business concepts a user would ask about, each mapped to a concrete definition.\n\
         Existing concepts (reuse these names when the meaning matches): {}\n\
         Conventions stated by the owner of this base — apply them in every definition, as \
         filters, unit conversions, or the choice of column: {conventions}\n\
         {aligned_txt}\
         {statements_txt}\
         Schemas:\n{}\n\
         Reply with ONLY a JSON array, each item:\n\
         {{\"name\": \"business concept name\", \"kind\": \"metric\"|\"dimension\", \
         \"source\": \"data source name\", \
         \"definition\": {{\"table\": \"schema.table\", \"expr\": \"SQL expression\", \
         \"sql\": \"full SELECT if joins are needed (optional)\", \"unit\": \"optional\"}}, \
         \"summary\": \"one line: source + expression, shown to reviewers\", \
         \"rationale\": \"why this mapping, citing column comments\"}}\n\
         Metrics are aggregatable quantities (use sum/count/avg in expr); dimensions are \
         group-by columns. Propose at most {cap}, only well-grounded ones.",
        if existing_names.is_empty() {
            "(none)".into()
        } else {
            existing_names.join(", ")
        },
        schema_txt
    );

    let _permit = llm_util::acquire_chat(state, &settings).await;
    let reply = client
        .chat(&[utopia_llm::ChatMessage {
            role: "user".into(),
            content: prompt,
        }])
        .await?;
    let json_str = reply
        .trim()
        .trim_start_matches("```json")
        .trim_start_matches("```")
        .trim_end_matches("```")
        .trim();
    let proposals: Vec<serde_json::Value> = serde_json::from_str(json_str)
        .map_err(|e| anyhow::anyhow!("Mapping proposal parse error: {e}"))?;

    let source_names: Vec<&str> = sources.iter().map(|d| d.name.as_str()).collect();
    let mut accepted = 0usize;
    // 丢弃要计数，还要留一条例子——**光有计数诊断不动**：「十二条源名对不上」
    // 得配上「模型说的是 tpch，挂的是 tpch-2026-09-08」才知道该改什么
    let mut drops: std::collections::BTreeMap<&'static str, (i64, String)> = Default::default();
    let mut note = |reason: &'static str, example: String| {
        let e = drops.entry(reason).or_insert((0, example));
        e.0 += 1;
    };
    let mut covered: std::collections::BTreeSet<String> = Default::default();
    for p in proposals.iter().take(cap as usize) {
        let name = p["name"].as_str().map(str::trim).unwrap_or("");
        let kind = p["kind"].as_str().unwrap_or("");
        let said = p["source"].as_str().map(str::trim).unwrap_or("");
        if name.is_empty() || !matches!(kind, "metric" | "dimension") {
            note(drop_reason::KIND, format!("name={name:?} kind={kind:?}"));
            continue;
        }
        // **只挂了一个源时，模型说什么都算它。** 没有歧义可言，而对不上的代价是
        // 整条提议消失：实测源叫 `tpch-2026-09-08-12-30`，模型照着 schema 回
        // `tpch`，十二条一条不剩地被吞掉，任务照样 done（#501 跑第一轮时踩的）
        let source = if sources.len() == 1 {
            source_names[0]
        } else {
            match source_names
                .iter()
                .find(|s| s.eq_ignore_ascii_case(said))
                .copied()
            {
                Some(s) => s,
                None => {
                    note(
                        drop_reason::SOURCE,
                        format!("model said {said:?}, mounted: {}", source_names.join(", ")),
                    );
                    continue;
                }
            }
        };
        let type_id: Option<(Uuid,)> =
            sqlx::query_as("SELECT id FROM entity_types WHERE kb_id = $1 AND key = $2")
                .bind(kb_id)
                .bind(kind)
                .fetch_optional(&state.pool)
                .await?;
        let Some((type_id,)) = type_id else {
            note(
                drop_reason::TYPE,
                format!("no entity type {kind:?} in this base"),
            );
            continue;
        };

        // 概念实体：走消解（同名归并；无向量上下文按 v1 兼容归并）。
        // 没有块原文可给——这些名字来自数据源的 schema 探索，不是从文档句子里抽的
        let resolved = utopia_store::resolution::resolve_mention(
            &state.pool,
            kb_id,
            Some(type_id),
            name,
            None,
            None,
            None,
            &[],
        )
        .await?;

        // 定义拆成列写进 concept_mappings（0011）。从前它是一份塞进
        // `object_value` 的 JSON，宾语挂在一条叫 mapped_to 的关系上——
        // 而那条关系是本体里的一行，跟 works_at 并列。**它不是关于世界的
        // 断言，是配置**，所以搬去自己的表
        let def = &p["definition"];
        if !def.is_object() {
            note(
                drop_reason::DEFINITION,
                format!("{name:?} has no definition object"),
            );
            continue;
        }
        let s = |k: &str| {
            def[k]
                .as_str()
                .filter(|x| !x.is_empty())
                .map(str::to_string)
        };
        // 覆盖率的分子。分母是这一轮扫见的表数——**十一条提议对着八十列的宽表，
        // 与十一条刚好覆盖完一个小库，从 `concept_mappings` 里看长得一模一样**
        if let Some(t) = s("table") {
            covered.insert(t);
        }
        let (_, written) = utopia_store::mappings::propose(
            &state.pool,
            kb_id,
            resolved.entity_id,
            source,
            s("table").as_deref(),
            s("expr").as_deref(),
            s("sql").as_deref(),
            s("unit").as_deref(),
            // summary 是给人看的那句：Review 列表与问数 prompt 都靠它
            p["summary"].as_str().or(def["summary"].as_str()),
            def["derived"].as_bool().unwrap_or(false),
        )
        .await?;
        if written {
            accepted += 1;
        } else {
            note(
                drop_reason::DECIDED,
                format!("{name:?} on {source}: already confirmed or rejected"),
            );
        }
    }
    // 超过上限的那些一条没看，也得记：不然 returned 与 accepted + dropped 对不上，
    // 而账本的用处正是让人看出「模型回了六十条、我们只看了三十六条」
    if proposals.len() > cap as usize {
        drops.insert(
            drop_reason::CAP,
            (
                (proposals.len() - cap as usize) as i64,
                format!("model returned {}, cap {cap}", proposals.len()),
            ),
        );
    }

    let dropped = serde_json::Value::Object(
        drops
            .iter()
            .map(|(k, (n, ex))| {
                (
                    (*k).to_string(),
                    serde_json::json!({ "n": n, "example": ex }),
                )
            })
            .collect(),
    );
    let covered: Vec<String> = covered.into_iter().collect();
    if let Err(e) = utopia_store::exploration_runs::finish(
        &state.pool,
        run,
        proposals.len() as i32,
        accepted as i32,
        dropped,
        &covered,
    )
    .await
    {
        // 账没记上不该让提议白跑，但也不能装作记上了：留在日志里
        tracing::warn!(%kb_id, run = %run, error = %e, "探索账没记上");
    }
    tracing::info!(
        %kb_id,
        proposals = accepted,
        returned = proposals.len(),
        tables = tables_scanned,
        covered = covered.len(),
        truncated,
        "映射探索完成，提议已入审核队列"
    );
    // 一条都没提出来时页面上什么都不会变——Pending 还是 0，而"已排队"那句
    // 早就翻篇了。走告警中心说一声，人才知道该去刷新结构或给列加注释。
    //
    // **告警要带上是怎么空的。** 从前只说「0 条，这些源」，而「模型一条没回」
    // 与「回了十二条全被源名挡掉」是两件事，该做的动作也不同——前者去给列加注释，
    // 后者去看源名。`dropped` 就是这个区别，它现在也在这条告警里
    if accepted == 0 {
        if let Err(e) = utopia_store::alerts::raise(
            &state.pool,
            utopia_store::alerts::NewAlert {
                kb_id: Some(kb_id),
                severity: "info",
                kind: utopia_store::alerts::kind::MAPPING_EXPLORATION_EMPTY,
                min_role: utopia_core::models::Role::Editor,
                subject_type: None,
                subject_id: None,
                detail: serde_json::json!({
                    "proposals": 0,
                    "sources": source_names,
                    "returned": proposals.len(),
                    "dropped": drops.iter().map(|(k, (n, _))| (*k, *n))
                        .collect::<std::collections::BTreeMap<_, _>>(),
                    "tables_scanned": tables_scanned,
                }),
            },
        )
        .await
        {
            tracing::warn!(%kb_id, error = %e, "映射探索空结果的告警没写进去");
        }
        state.emit_alert();
    }
    state.emit_review(kb_id);
    Ok(())
}

/// 一轮本体提案最多看这么多张表。口径那边按 `proposal_cap` 限条数，这边限表数：
/// 一张宽表几十列，四十张已经是一轮人工审阅的规模，其余等下一轮（增量编译会跳过
/// 已经提过的表，所以「下一轮」真的只看新的）
const MAX_ONTOLOGY_TABLES: usize = 40;
/// 一次模型调用带几张表。一表一类、每列归属的纪律要模型逐表答，四张一批
/// 让回复不至于一屏读不完，也不至于每张表各烧一次调用
const TABLES_PER_CALL: usize = 4;

/// 一张待提的表：源身份 + catalog 列。画像另存（按 ds/schema/table/column 查）
type TableGroup = (
    Uuid,
    String,
    String,
    String,
    Vec<crate::query_engine::SchemaColumn>,
);

/// 一轮提案的产出：提案本体、各条的证据（section, key, evidence）、真出了提案的表
type ProposalBatch = (
    Vec<utopia_store::ontology::AgentProposal>,
    Vec<(String, String, Value)>,
    Vec<(String, String)>,
);

/// 提案提示词里的 schema 段（列行 + 画像行）。与口径那边同一套标记
fn table_schema_text(
    batch: &[TableGroup],
    profiles: &std::collections::HashMap<
        (Uuid, String, String, String),
        utopia_store::column_profiles::ColumnProfile,
    >,
) -> String {
    let mut txt = String::from(COLUMN_MARKERS);
    for (ds_id, source, schema, table, columns) in batch {
        txt.push_str(&format!(
            "\n=== source: {source} ===\ntable {schema}.{table}:\n"
        ));
        for c in columns {
            txt.push_str(&column_line(c));
            if let Some(p) =
                profiles.get(&(*ds_id, schema.clone(), table.clone(), c.column.clone()))
            {
                txt.push_str(&crate::schema_profiling::profile_line(p));
            }
        }
    }
    txt
}

/// 模型回的一批表 → 提案（纯函数：不碰库，测试直接喂脚本 JSON）。
/// 返回（提案、证据、真出了提案的表）。三条纪律都在这：
/// 一表一类（junction class=null 除外）、每列归属、人拒过的键不再提
#[allow(clippy::too_many_arguments)]
fn table_proposals(
    tables: &[Value],
    batch: &[TableGroup],
    profiles: &std::collections::HashMap<
        (Uuid, String, String, String),
        utopia_store::column_profiles::ColumnProfile,
    >,
    class_keys: &std::collections::HashSet<String>,
    rejected_keys: &std::collections::HashSet<String>,
    used_keys: &mut std::collections::HashSet<String>,
    questions: &[utopia_store::competency_questions::Question],
) -> ProposalBatch {
    let mut items = Vec::new();
    let mut evidence = Vec::new();
    let mut proposed_tables = Vec::new();
    for t in tables {
        let source = t["source"].as_str().unwrap_or("").trim().to_string();
        let table = t["table"].as_str().unwrap_or("").trim().to_string();
        // 找回这一批里对应的表组（模型回的 source/table 要对得上）
        let Some((ds_id, src, schema, tbl, columns)) = batch
            .iter()
            .find(|(_, s, sc, tb, _)| *s == source && format!("{sc}.{tb}") == table)
        else {
            tracing::warn!(source = %source, table = %table, "库表路：模型回的表对不上，跳过");
            continue;
        };
        // 表身份以我们发的为准：模型回的 source 可能带错（口径那边 #501 踩过）
        let full_table = format!("{schema}.{tbl}");
        // junction 判定不交给模型：两条链接列、没实义列的中间表，catalog/名字
        // 就能看出来（0076 cut 2）。它不提类、不提属性，只等关系验证提两条边
        let junction = crate::relation_verify::is_junction(&crate::relation_verify::Table {
            ds_id: *ds_id,
            source: src,
            schema,
            name: tbl,
            columns,
        });
        let align = t["align_to"]
            .as_str()
            .map(str::trim)
            .filter(|k| class_keys.contains(*k));
        // 类：对齐到已有类就不另提；否则提一个新类（junction 表不提类）
        let class_key: Option<String> = if junction {
            None
        } else if let Some(a) = align {
            Some(a.to_string())
        } else if let Some(c) = t["class"].as_object() {
            let raw = c.get("key").and_then(Value::as_str).unwrap_or("");
            let key = sanitize_key(raw);
            if key.is_empty() || rejected_keys.contains(&key) {
                None
            } else {
                let key = unique_key(&key, used_keys);
                let label = c
                    .get("label")
                    .and_then(Value::as_str)
                    .unwrap_or(&key)
                    .to_string();
                let description = c
                    .get("description")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let serves = question_ids(c.get("questions"), questions);
                let payload = json!({
                    "key": key, "label": label, "description": description,
                    "parents": [], "proposed_by": "exploration", "closest": [],
                    "source": {"datasource_id": ds_id, "source": src, "table": full_table},
                });
                items.push(utopia_store::ontology::AgentProposal {
                    section: "entity_types".into(),
                    key: key.clone(),
                    payload,
                    serves,
                    signatures: json!({"phrases": [], "kind_words": []}),
                });
                evidence.push((
                    "entity_types".into(),
                    key.clone(),
                    table_evidence(columns, profiles, *ds_id, schema, tbl),
                ));
                Some(key)
            }
        } else {
            None
        };
        // 每列归属：模型说了的照它，没说的兜底——键/外键记证据，其余落属性，
        // 不让任何一列静默消失（0076 决定 3）
        let said: std::collections::HashMap<String, &Value> = t["columns"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|c| c["column"].as_str().map(|n| (n.to_string(), c)))
                    .collect()
            })
            .unwrap_or_default();
        for col in columns {
            let entry = said.get(&col.column);
            let role = entry.and_then(|c| c["role"].as_str()).unwrap_or(
                if col.is_primary_key || col.references_table.is_some() {
                    "key"
                } else {
                    "attribute"
                },
            );
            if role != "attribute" {
                continue; // key / join 进证据，不单独提属性（关系是 cut 2）
            }
            let Some(domain) = &class_key else { continue }; // junction 无类，属性无处挂
            let raw = entry.and_then(|c| c["key"].as_str()).unwrap_or(&col.column);
            let key = sanitize_key(raw);
            if key.is_empty() || rejected_keys.contains(&key) {
                continue;
            }
            let key = unique_key(&key, used_keys);
            let label = entry
                .and_then(|c| c["label"].as_str())
                .unwrap_or(&col.column)
                .to_string();
            let description = entry
                .and_then(|c| c["description"].as_str())
                .or(col.comment.as_deref())
                .unwrap_or("")
                .to_string();
            let datatype = match entry.and_then(|c| c["datatype"].as_str()) {
                Some(d @ ("text" | "number" | "date" | "bool")) => d,
                _ => guess_datatype(
                    col,
                    profiles.get(&(*ds_id, schema.clone(), tbl.clone(), col.column.clone())),
                ),
            };
            let serves = entry
                .map(|c| question_ids(c.get("questions"), questions))
                .unwrap_or_default();
            let payload = json!({
                "key": key, "label": label, "description": description,
                "datatype": datatype, "domains": [domain], "proposed_by": "exploration",
                "source": {"datasource_id": ds_id, "source": src, "table": full_table,
                           "column": col.column, "expr": col.column},
            });
            items.push(utopia_store::ontology::AgentProposal {
                section: "attribute_types".into(),
                key: key.clone(),
                payload,
                serves,
                signatures: json!({"phrases": [], "kind_words": []}),
            });
            let ev = profiles
                .get(&(*ds_id, schema.clone(), tbl.clone(), col.column.clone()))
                .map(column_evidence)
                .unwrap_or_else(|| json!({"column": col.column, "data_type": col.data_type}));
            evidence.push(("attribute_types".into(), key, ev));
        }
        proposed_tables.push((src.clone(), full_table));
    }
    (items, evidence, proposed_tables)
}

/// 库表路的本体提案（0076 cut 1）：一表一类、每列归属，全部进 `ontology_proposals`
/// （`proposed_by = 'exploration'`），人采纳才成为本体——0012 的红线。
///
/// 与口径提议同在一轮探索里，但各走各的产出：口径进 `concept_mappings`（0011），
/// 类与属性进本体提案队列（0061 同一个 `adopt()`）。这里失败不拖垮口径。
///
/// 增量编译：开着或采纳过的表不再提（`exploration_table_states`），人拒过的键
/// 不再提（0078 的记忆）。同表重跑先 supersede 旧 open 提案，不堆第二条。
async fn propose_table_ontology(
    state: &AppState,
    kb_id: Uuid,
    kb: &utopia_core::models::KnowledgeBase,
    sources: &[utopia_core::models::DataSourceView],
    client: &utopia_llm::LlmClient,
    settings: &utopia_core::models::LlmSettings,
) -> anyhow::Result<()> {
    let pool = &state.pool;
    // 已提过的表：开着 / 采纳过 / 人拒过的都不再花一次模型调用
    let blocked: std::collections::HashSet<(String, String)> =
        utopia_store::ontology::exploration_table_states(pool, kb_id)
            .await?
            .into_iter()
            .filter(|(_, _, b)| *b)
            .map(|(s, t, _)| (s, t))
            .collect();
    let rejected_keys: std::collections::HashSet<String> =
        utopia_store::ontology::exploration_rejected_keys(pool, kb_id)
            .await?
            .into_iter()
            .collect();

    // 本体里已有的类与属性：模型看得到就不该重提；对齐到已有类时属性直接挂它
    let classes = utopia_store::graph::entity_types(pool, kb_id).await?;
    let props = utopia_store::ontology::relation_type_views(pool, kb_id).await?;
    let class_keys: std::collections::HashSet<String> =
        classes.iter().map(|c| c.key.clone()).collect();
    let prop_keys: std::collections::HashSet<String> =
        props.iter().map(|p| p.key.clone()).collect();

    // 逐源收表 + 画像。catalog 再读一次（便宜），画像读库。
    // cut 2 的关系验证要看全库（引用目标可能已提过、不在本轮 groups 里），
    // 所以 blocked 的表也收进 all_groups，只是不再送模型
    let mut groups: Vec<(
        Uuid,
        String,
        String,
        String,
        Vec<crate::query_engine::SchemaColumn>,
    )> = Vec::new();
    let mut all_groups: Vec<(
        Uuid,
        String,
        String,
        String,
        Vec<crate::query_engine::SchemaColumn>,
    )> = Vec::new();
    let mut engines: std::collections::HashMap<Uuid, (String, String)> =
        std::collections::HashMap::new();
    let mut profiles: std::collections::HashMap<
        (Uuid, String, String, String),
        utopia_store::column_profiles::ColumnProfile,
    > = std::collections::HashMap::new();
    for ds in sources {
        let (engine_name, conn) = utopia_store::datasources::engine_and_conn(pool, ds.id).await?;
        let cols = crate::query_engine::engine_for(&engine_name, &conn)?
            .fetch_schema()
            .await?;
        engines.insert(ds.id, (engine_name, conn));
        for p in utopia_store::column_profiles::for_source(pool, kb_id, ds.id).await? {
            profiles.insert(
                (
                    ds.id,
                    p.schema_name.clone(),
                    p.table_name.clone(),
                    p.column_name.clone(),
                ),
                p,
            );
        }
        let mut by_table: std::collections::BTreeMap<
            (String, String),
            Vec<crate::query_engine::SchemaColumn>,
        > = std::collections::BTreeMap::new();
        for c in cols {
            by_table
                .entry((c.schema.clone(), c.table.clone()))
                .or_default()
                .push(c);
        }
        for ((schema, table), columns) in by_table {
            if !blocked.contains(&(ds.name.clone(), format!("{schema}.{table}"))) {
                groups.push((
                    ds.id,
                    ds.name.clone(),
                    schema.clone(),
                    table.clone(),
                    columns.clone(),
                ));
            }
            all_groups.push((ds.id, ds.name.clone(), schema, table, columns));
        }
    }
    if groups.is_empty() {
        tracing::info!(%kb_id, "库表路：没有新表要提（都提过或都被挡着）");
        return Ok(());
    }
    groups.truncate(MAX_ONTOLOGY_TABLES);

    // 能力问题：提案要答「服务哪些问题」（0061）。只给认下的
    let questions = utopia_store::competency_questions::accepted(pool, kb_id).await?;
    let q_text = if questions.is_empty() {
        "(none)".to_string()
    } else {
        questions
            .iter()
            .enumerate()
            .map(|(i, q)| format!("[{i}] {}", q.question))
            .collect::<Vec<_>>()
            .join("\n")
    };
    // 已有类的词表：模型命名前先看见它们，含义对得上就 align_to，不另起新类
    let glossary = if classes.is_empty() {
        "(none)".to_string()
    } else {
        classes
            .iter()
            .map(|c| format!("{} · {}", c.label, c.description))
            .collect::<Vec<_>>()
            .join("\n")
    };
    // 缺 Metric / Dimension 时把定义摆出来：探索不再悄悄建类（ensure_concept_types
    // 已退休），模型对着用到量/维度的表把它们提出来，人采纳了口径才落得下去
    let missing_concepts: Vec<String> = CONCEPT_TYPES
        .iter()
        .filter(|(key, _, _)| !class_keys.contains(*key))
        .map(|(key, label, desc)| format!("{key} ({label}): {desc}"))
        .collect();
    let concept_hint = if missing_concepts.is_empty() {
        String::new()
    } else {
        format!(
            "The ontology lacks these concept classes; propose them when a table uses them:\n{}\n",
            missing_concepts.join("\n")
        )
    };
    let lang = if kb.ontology_lang == "zh" {
        "Chinese"
    } else {
        "English"
    };

    let mut used_keys: std::collections::HashSet<String> =
        class_keys.iter().chain(prop_keys.iter()).cloned().collect();
    let mut items: Vec<utopia_store::ontology::AgentProposal> = Vec::new();
    let mut evidence: Vec<(String, String, Value)> = Vec::new();
    let mut proposed_tables: Vec<(String, String)> = Vec::new();
    // 表 → 类键（本轮提的 + 对齐到的已有类）：cut 2 关系的 domain/range 从这查。
    // 已提过的表从库里读回来（增量编译不重提类，但新表的关系可能指向它们）
    let mut table_class: std::collections::HashMap<(Uuid, String), String> =
        utopia_store::ontology::exploration_class_keys_by_table(pool, kb_id)
            .await?
            .into_iter()
            .map(|(ds, t, k)| ((ds, t), k))
            .collect();
    // cut 2 的记忆：关系候选上一轮的裁决与画像指纹（0128）。要在 supersede 之前读
    let reviews = utopia_store::agent_reviews::list(pool, kb_id).await?;
    let relation_memory: std::collections::HashMap<String, (String, String)> = reviews
        .iter()
        .filter(|r| r.kind == "relation_candidate")
        .map(|r| (r.shape.to_string(), (r.outcome.clone(), r.basis.clone())))
        .collect();
    // junction 没有任何提案，增量编译（看提案队列）看不见它：判定记进 reviews
    // （0128 同一张记忆表），下一轮据此跳过，不再白烧一次模型调用。
    // 判定是确定性的（catalog/名字），不依赖模型回什么——本轮没见过的表都算
    let junction_seen: std::collections::HashSet<(String, String)> = reviews
        .iter()
        .filter(|r| r.kind == "junction_table" && r.outcome == "declined")
        .filter_map(|r| {
            Some((
                r.shape["source"].as_str()?.to_string(),
                r.shape["table"].as_str()?.to_string(),
            ))
        })
        .collect();
    let junction_memory: Vec<utopia_store::agent_reviews::Review> = all_groups
        .iter()
        .filter(|(_, src, sc, tb, _)| !junction_seen.contains(&(src.clone(), format!("{sc}.{tb}"))))
        .filter(|(ds, _, sc, tb, cols)| {
            crate::relation_verify::is_junction(&crate::relation_verify::Table {
                ds_id: *ds,
                source: "",
                schema: sc,
                name: tb,
                columns: cols,
            })
        })
        .map(|(_, src, sc, tb, _)| utopia_store::agent_reviews::Review {
            kind: "junction_table".into(),
            shape: json!({"source": src, "table": format!("{sc}.{tb}")}),
            outcome: "declined".into(),
            target: None,
            basis: "junction: two link columns, no substantive columns".into(),
        })
        .collect();
    if !junction_memory.is_empty() {
        utopia_store::agent_reviews::record(pool, kb_id, &junction_memory).await?;
    }
    // 判定过的（含刚记下的）不再送模型
    let skip: std::collections::HashSet<(String, String)> = junction_seen
        .into_iter()
        .chain(junction_memory.iter().filter_map(|r| {
            Some((
                r.shape["source"].as_str()?.to_string(),
                r.shape["table"].as_str()?.to_string(),
            ))
        }))
        .collect();
    groups.retain(|(_, src, sc, tb, _)| !skip.contains(&(src.clone(), format!("{sc}.{tb}"))));
    if groups.is_empty() {
        return Ok(());
    }

    for batch in groups.chunks(TABLES_PER_CALL) {
        let schema_txt = table_schema_text(batch, &profiles);
        let prompt = format!(
            "You are proposing ontology elements from database tables. Reply with ONLY a JSON \
             object {{\"tables\": [...]}}.\n\
             Existing classes (align_to one of these keys when the meaning matches, do not invent \
             a duplicate):\n{glossary}\n{concept_hint}\
             Competency questions this base must answer (cite their [index] in \"questions\"):\n{q_text}\n\
             Rules: one class per table unless the table is clearly a junction (then class=null); \
             EVERY column is assigned a role: \"attribute\" (a property of the class), \"key\" \
             (identifier), or \"join\" (foreign key / junction link). Keys and joins carry no \
             attribute proposal. Labels and descriptions in {lang}. Keys lowercase snake_case, \
             max 40 chars. datatype one of text|number|date|bool.\n\
             Each table item:\n\
             {{\"source\": \"data source name\", \"table\": \"schema.table\", \
             \"align_to\": \"existing class key or null\", \
             \"class\": {{\"key\": \"...\", \"label\": \"...\", \"description\": \"...\", \"questions\": [0]}} or null, \
             \"columns\": [{{\"column\": \"...\", \"role\": \"attribute\"|\"key\"|\"join\", \
             \"key\": \"...\", \"label\": \"...\", \"description\": \"...\", \"datatype\": \"text\", \"questions\": [0]}}]}}\n\
             Schemas:\n{schema_txt}"
        );
        let reply = crate::extraction::chat_retrying_rate_limits_at(
            state,
            settings,
            client,
            &[utopia_llm::ChatMessage {
                role: "user".into(),
                content: prompt,
            }],
            Some(0.0),
        )
        .await?;
        let parsed: Value = serde_json::from_str(json_body(&reply.text))
            .map_err(|e| anyhow::anyhow!("ontology proposal parse error: {e}"))?;
        let Some(tables) = parsed["tables"].as_array() else {
            anyhow::bail!("ontology proposal reply has no tables array");
        };
        let (batch_items, batch_evidence, batch_tables) = table_proposals(
            tables,
            batch,
            &profiles,
            &class_keys,
            &rejected_keys,
            &mut used_keys,
            &questions,
        );
        // 表 → 类键：从刚落好的提案里读（含 align_to 已有类的——那条类提案没有，
        // 但 align 的表在 payload.source 里有键。直接扫模型回的表补 align 一档）
        for it in &batch_items {
            if it.section == "entity_types" {
                if let (Some(ds), Some(t)) = (
                    it.payload["source"]["datasource_id"]
                        .as_str()
                        .and_then(|s| s.parse::<Uuid>().ok()),
                    it.payload["source"]["table"].as_str(),
                ) {
                    table_class.insert((ds, t.to_string()), it.key.clone());
                }
            }
        }
        for t in tables {
            let Some(a) = t["align_to"].as_str().filter(|k| class_keys.contains(*k)) else {
                continue;
            };
            let Some((ds_id, _, schema, tbl, _)) = batch.iter().find(|(_, s, sc, tb, _)| {
                Some(s.as_str()) == t["source"].as_str()
                    && t["table"].as_str() == Some(format!("{sc}.{tb}").as_str())
            }) else {
                continue;
            };
            table_class.insert((*ds_id, format!("{schema}.{tbl}")), a.to_string());
        }
        items.extend(batch_items);
        evidence.extend(batch_evidence);
        proposed_tables.extend(batch_tables);
    }

    // cut 2：数据验证的关系提案。三闸（值包含 → join 探测 → 稠密 id 巧合守卫），
    // 失败的完全不进队列，只记 agent_reviews。失败不拖垮类/属性——warn 一句继续
    match propose_verified_relations(
        state,
        kb_id,
        &all_groups,
        &engines,
        &profiles,
        &table_class,
        &relation_memory,
        &rejected_keys,
        &mut used_keys,
        &questions,
        client,
        settings,
        lang,
    )
    .await
    {
        Ok((rel_items, rel_evidence)) => {
            items.extend(rel_items);
            evidence.extend(rel_evidence);
        }
        Err(e) => tracing::warn!(%kb_id, error = %e, "关系验证没跑成，类与属性照常"),
    }

    if items.is_empty() {
        return Ok(());
    }
    // 同表重跑：旧 open 提案让位（superseded），不堆第二条。只对本轮真出了**类**提案
    // 的表做——关系提案也带源表（from 表），但那张表的类可能上一轮就提了、还开着；
    // 让位它会把关系的 domain 指向一条 superseded 的类
    let class_tables: std::collections::HashSet<(String, String)> = items
        .iter()
        .filter(|it| it.section == "entity_types")
        .filter_map(|it| {
            Some((
                it.payload["source"]["source"].as_str()?.to_string(),
                it.payload["source"]["table"].as_str()?.to_string(),
            ))
        })
        .collect();
    for (source, table) in &class_tables {
        let _ = utopia_store::ontology::supersede_open(pool, kb_id, source, table).await;
    }
    utopia_store::ontology::save_proposals_by(pool, kb_id, "exploration", &items).await?;
    for (section, key, ev) in &evidence {
        let _ = utopia_store::ontology::set_evidence(pool, kb_id, section, key, ev).await;
    }
    // 审的人要在采纳前看见「它最像谁」：向量近邻，不问模型（同 0061 代理）
    let idx: Vec<usize> = items
        .iter()
        .enumerate()
        .filter(|(_, it)| it.section == "entity_types")
        .map(|(i, _)| i)
        .collect();
    if !idx.is_empty() {
        let queries: Vec<String> = idx
            .iter()
            .map(|i| {
                let p = &items[*i].payload;
                format!(
                    "{} · {}",
                    p["label"].as_str().unwrap_or(""),
                    p["description"].as_str().unwrap_or("")
                )
            })
            .collect();
        if let Ok(found) = crate::ontology_index::nearest_for_each(
            state,
            kb_id,
            &queries,
            2,
            crate::ontology_index::Target::Class,
        )
        .await
        {
            // closest 只进评审卡片，不改已落库的 payload 主体；重读 open 提案补这一格
            for (i, cands) in idx.into_iter().zip(found) {
                let key = &items[i].key;
                let closest = json!(cands
                    .iter()
                    .map(|c| json!({"key": c.key, "label": c.label, "distance": c.distance}))
                    .collect::<Vec<_>>());
                if let Ok(Some(mut stored)) =
                    utopia_store::ontology::open_proposal(pool, kb_id, "entity_types", key).await
                {
                    if let Some(o) = stored.payload.as_object_mut() {
                        o.insert("closest".into(), closest);
                        let _ = utopia_store::ontology::refresh_open_payload(
                            pool,
                            kb_id,
                            "entity_types",
                            key,
                            &stored.payload,
                        )
                        .await;
                    }
                }
            }
        }
    }
    tracing::info!(%kb_id, proposals = items.len(), tables = proposed_tables.len(), "库表路本体提案已入审核队列");
    state.emit_pending(kb_id);
    Ok(())
}

/// cut 2 的关系候选上限：一轮最多验这么多个（声明 FK + 名字猜的），其余等下一轮
const MAX_RELATION_CANDIDATES: usize = 60;

/// 数据验证的关系提案（0076 决定 4）：候选来自声明 FK 与 `<x>_id` 名字，
/// 三闸裁决（值包含 → join 探测 → 稠密 id 巧合守卫），巧合守卫触发的交模型
/// 仅凭名字判断。**验证失败的完全不进队列**，只记 `ontology_agent_reviews`
/// （kind=relation_candidate, outcome=declined, basis=闸名+画像指纹）；
/// 数据没变的下一轮不再重测（0128）。
///
/// junction 表（两条链接列、没实义列）提两条关系、不提类——一表一类的唯一例外。
/// domain/range 只挂本轮或库里还开着的类提案键：人先采纳类、再采纳关系，
/// `adopt()` 的 `lock_classes` 挡住还不存在的类。失败不拖垮类/属性提案。
#[allow(clippy::too_many_arguments)]
async fn propose_verified_relations(
    state: &AppState,
    kb_id: Uuid,
    all_groups: &[TableGroup],
    engines: &std::collections::HashMap<Uuid, (String, String)>,
    profiles: &std::collections::HashMap<
        (Uuid, String, String, String),
        utopia_store::column_profiles::ColumnProfile,
    >,
    table_class: &std::collections::HashMap<(Uuid, String), String>,
    relation_memory: &std::collections::HashMap<String, (String, String)>,
    rejected_keys: &std::collections::HashSet<String>,
    used_keys: &mut std::collections::HashSet<String>,
    questions: &[utopia_store::competency_questions::Question],
    client: &utopia_llm::LlmClient,
    settings: &utopia_core::models::LlmSettings,
    lang: &str,
) -> anyhow::Result<(
    Vec<utopia_store::ontology::AgentProposal>,
    Vec<(String, String, Value)>,
)> {
    use crate::relation_verify::{self as rv, Verdict};
    let pool = &state.pool;
    // junction 判定要用全库表（目标表可能不在本轮 groups 里）
    let tables: Vec<rv::Table<'_>> = all_groups
        .iter()
        .map(|(ds, src, sc, tb, cols)| rv::Table {
            ds_id: *ds,
            source: src,
            schema: sc,
            name: tb,
            columns: cols,
        })
        .collect();
    let mut cands = rv::candidates(&tables);
    cands.truncate(MAX_RELATION_CANDIDATES);
    if cands.is_empty() {
        return Ok((Vec::new(), Vec::new()));
    }

    // 0078/0128 的记忆（主流程在 supersede 之前读好的）：declined 且画像指纹没变的
    // 不再重测；上一轮 proposed 且数据没变的不再重提（开着的还在队列里等人）

    // 每个源一个引擎（join 探测用；catalog 名字拼 SQL、过安全闸、只读限时）
    let mut probe_engines: std::collections::HashMap<
        Uuid,
        Box<dyn crate::query_engine::QueryEngine>,
    > = std::collections::HashMap::new();
    let prof = |ds: Uuid,
                full_table: &str,
                column: &str|
     -> Option<&utopia_store::column_profiles::ColumnProfile> {
        let (sc, tb) = full_table.split_once('.')?;
        profiles.get(&(ds, sc.to_string(), tb.to_string(), column.to_string()))
    };

    let mut items = Vec::new();
    let mut evidence = Vec::new();
    let mut memory: Vec<utopia_store::agent_reviews::Review> = Vec::new();
    // 巧合守卫触发的攒一批：一次模型调用仅凭名字判断（0076 决定 4）
    let mut need_judgment: Vec<(usize, rv::Candidate, f64)> = Vec::new();

    for (i, cand) in &cands {
        let t = &tables[*i];
        let (Some(from_cls), Some(to_cls)) = (
            table_class.get(&(t.ds_id, cand.from_table.clone())),
            table_class.get(&(t.ds_id, cand.to_table.clone())),
        ) else {
            continue; // 哪头的类都没提出来（junction 无类、被人拒了）：关系无处挂
        };
        let fp = prof(t.ds_id, &cand.from_table, &cand.from_column);
        let tp = prof(t.ds_id, &cand.to_table, &cand.to_column);
        let basis = rv::candidate_basis(fp, tp);
        let shape = cand.shape(t.source);
        if let Some((_, old_basis)) = relation_memory.get(&shape.to_string()) {
            if old_basis.ends_with(&basis) {
                continue; // 数据没变：declined 不再白烧 join，proposed 的还在队列里等人
            }
        }
        let verdict = rv::gates(cand, fp, tp);
        // join 探测是最终裁决：采样对不上可能只是 200 行窗错位
        let engine = match probe_engines.entry(t.ds_id) {
            std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
            std::collections::hash_map::Entry::Vacant(v) => {
                let Some((name, conn)) = engines.get(&t.ds_id) else {
                    continue;
                };
                v.insert(crate::query_engine::engine_for(name, conn)?)
            }
        };
        let (eng_name, _) = engines.get(&t.ds_id).unwrap();
        let joined = match rv::join_probe(engine.as_ref(), eng_name, cand).await {
            Ok(j) => j,
            Err(e) => {
                tracing::warn!(%kb_id, from = %cand.from_table, to = %cand.to_table, error = %e, "join 探测没跑成，候选记 declined");
                memory.push(utopia_store::agent_reviews::Review {
                    kind: "relation_candidate".into(),
                    shape,
                    outcome: "declined".into(),
                    target: None,
                    basis: format!("probe_error:{basis}"),
                });
                continue;
            }
        };
        if !joined {
            memory.push(utopia_store::agent_reviews::Review {
                kind: "relation_candidate".into(),
                shape,
                outcome: "declined".into(),
                target: None,
                basis: format!("join:{basis}"),
            });
            continue;
        }
        match verdict {
            Verdict::NeedsNameJudgment { containment } => {
                need_judgment.push((*i, cand.clone(), containment));
            }
            Verdict::Verified { containment } => {
                if let Some(p) = rv::relation_proposal(
                    cand,
                    &Verdict::Verified { containment },
                    from_cls,
                    to_cls,
                    t.source,
                    t.ds_id,
                    None,
                    questions,
                    used_keys,
                    fp,
                    tp,
                ) {
                    if rejected_keys.contains(&p.key) {
                        continue;
                    }
                    memory.push(utopia_store::agent_reviews::Review {
                        kind: "relation_candidate".into(),
                        shape,
                        outcome: "proposed".into(),
                        target: Some(p.key.clone()),
                        basis: basis.clone(),
                    });
                    evidence.push(("relation_types".into(), p.key.clone(), p.evidence));
                    items.push(utopia_store::ontology::AgentProposal {
                        section: "relation_types".into(),
                        key: p.key,
                        payload: p.payload,
                        serves: p.serves,
                        signatures: json!({"phrases": [], "kind_words": []}),
                    });
                }
            }
        }
    }

    // 巧合守卫触发的那批：模型仅凭名字判断（不给数据——数据已经证明不了什么）。
    // 一次调用；答 keep 的才进队列，其余记 declined（basis=coincidence）
    if !need_judgment.is_empty() {
        let listed: Vec<String> = need_judgment
            .iter()
            .enumerate()
            .map(|(n, (i, c, _))| {
                let t = &tables[*i];
                format!(
                    "[{n}] {}.{} -> {}.{} (source: {})",
                    c.from_table, c.from_column, c.to_table, c.to_column, t.source
                )
            })
            .collect();
        let prompt = format!(
            "These foreign-key candidates passed a data join probe, but the target key is a dense \
             integer id that would join almost anything, and the names share no token. Judge by \
             NAME AND MEANING ONLY: does the referencing column plausibly reference the target \
             table? Reply with ONLY a JSON object {{\"judgments\": [{{\"index\": 0, \"keep\": true, \
             \"key\": \"snake_case_key\", \"label\": \"...\", \"description\": \"...\", \
             \"questions\": []}}]}}. Labels and descriptions in {lang}. Keep only plausible \
             references; a coincidental id overlap is not a relation.\n{}",
            listed.join("\n")
        );
        let judged: Option<Value> = crate::extraction::chat_retrying_rate_limits_at(
            state,
            settings,
            client,
            &[utopia_llm::ChatMessage {
                role: "user".into(),
                content: prompt,
            }],
            Some(0.0),
        )
        .await
        .ok()
        .and_then(|r| serde_json::from_str(json_body(&r.text)).ok());
        let judgments: std::collections::HashMap<u64, &Value> = judged
            .as_ref()
            .and_then(|j| j["judgments"].as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|j| j["index"].as_u64().map(|i| (i, j)))
                    .collect()
            })
            .unwrap_or_default();
        for (n, (i, cand, containment)) in need_judgment.iter().enumerate() {
            let t = &tables[*i];
            let shape = cand.shape(t.source);
            let fp = prof(t.ds_id, &cand.from_table, &cand.from_column);
            let tp = prof(t.ds_id, &cand.to_table, &cand.to_column);
            let basis = rv::candidate_basis(fp, tp);
            let j = judgments.get(&(n as u64));
            let keep = j
                .map(|j| j["keep"].as_bool().unwrap_or(false))
                .unwrap_or(false);
            if !keep {
                memory.push(utopia_store::agent_reviews::Review {
                    kind: "relation_candidate".into(),
                    shape,
                    outcome: "declined".into(),
                    target: None,
                    basis: format!("coincidence:{basis}"),
                });
                continue;
            }
            let (Some(from_cls), Some(to_cls)) = (
                table_class.get(&(t.ds_id, cand.from_table.clone())),
                table_class.get(&(t.ds_id, cand.to_table.clone())),
            ) else {
                continue;
            };
            if let Some(p) = rv::relation_proposal(
                cand,
                &Verdict::Verified {
                    containment: *containment,
                },
                from_cls,
                to_cls,
                t.source,
                t.ds_id,
                j.copied(),
                questions,
                used_keys,
                fp,
                tp,
            ) {
                if rejected_keys.contains(&p.key) {
                    continue;
                }
                let mut ev = p.evidence.clone();
                ev["name_judgment"] = json!(true);
                memory.push(utopia_store::agent_reviews::Review {
                    kind: "relation_candidate".into(),
                    shape,
                    outcome: "proposed".into(),
                    target: Some(p.key.clone()),
                    basis: basis.clone(),
                });
                evidence.push(("relation_types".into(), p.key.clone(), ev));
                items.push(utopia_store::ontology::AgentProposal {
                    section: "relation_types".into(),
                    key: p.key,
                    payload: p.payload,
                    serves: p.serves,
                    signatures: json!({"phrases": [], "kind_words": []}),
                });
            }
        }
    }

    utopia_store::agent_reviews::record(pool, kb_id, &memory).await?;
    if !items.is_empty() {
        tracing::info!(%kb_id, relations = items.len(), declined = memory.iter().filter(|r| r.outcome == "declined").count(), "数据验证的关系提案已入审核队列");
    }
    Ok((items, evidence))
}

/// 模型回的键规整成本体的 snake_case（a-z0-9_，≤40）。空串表示没法用。
/// 关系提案（0076 cut 2）的键也从这里过
pub(crate) fn sanitize_key(raw: &str) -> String {
    let mut out = String::new();
    for c in raw.trim().chars() {
        let c = c.to_ascii_lowercase();
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            out.push(c);
        } else if !out.ends_with('_') && !out.is_empty() {
            out.push('_');
        }
    }
    let out = out.trim_matches('_').to_string();
    out.chars().take(40).collect()
}

/// 键撞了（本体已有、或本轮另一张表先用了）就缀一个区分尾巴，仍守 ≤40
pub(crate) fn unique_key(base: &str, used: &mut std::collections::HashSet<String>) -> String {
    if used.insert(base.to_string()) {
        return base.to_string();
    }
    for n in 2.. {
        let suffix = format!("_{n}");
        let stem: String = base.chars().take(40 - suffix.len()).collect();
        let cand = format!("{stem}{suffix}");
        if used.insert(cand.clone()) {
            return cand;
        }
    }
    unreachable!()
}

/// 模型给的 [index] 翻成能力问题 id，越界的丢掉
pub(crate) fn question_ids(
    v: Option<&serde_json::Value>,
    questions: &[utopia_store::competency_questions::Question],
) -> Vec<Uuid> {
    v.and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|i| i.as_u64())
                .filter_map(|i| questions.get(i as usize).map(|q| q.id))
                .collect()
        })
        .unwrap_or_default()
}

/// 列没给 datatype 时按类型与画像猜一个：日期格式→date，数值范围→number，其余 text
fn guess_datatype(
    col: &crate::query_engine::SchemaColumn,
    p: Option<&utopia_store::column_profiles::ColumnProfile>,
) -> &'static str {
    if let Some(p) = p {
        if p.date_format.is_some() {
            return "date";
        }
        if p.num_min.is_some() || p.num_max.is_some() {
            return "number";
        }
    }
    let t = col.data_type.to_ascii_lowercase();
    if t.contains("date") || t.contains("time") {
        "date"
    } else if t.contains("int")
        || t.contains("num")
        || t.contains("decimal")
        || t.contains("float")
        || t.contains("double")
        || t.contains("real")
    {
        "number"
    } else if t.contains("bool") {
        "bool"
    } else {
        "text"
    }
}

/// 一列的画像证据（评审卡片显示 SQL 算的数，不是模型说的）
fn column_evidence(p: &utopia_store::column_profiles::ColumnProfile) -> serde_json::Value {
    serde_json::json!({
        "sampled_rows": p.sampled_rows, "distinct_ratio": p.distinct_ratio,
        "null_ratio": p.null_ratio, "distinct_values": p.distinct_values,
        "date_format": p.date_format, "num_min": p.num_min, "num_max": p.num_max,
    })
}

/// 一张表的证据：各列画像的紧凑版（枚举值留在属性证据上，这里只给统计）
fn table_evidence(
    columns: &[crate::query_engine::SchemaColumn],
    profiles: &std::collections::HashMap<
        (Uuid, String, String, String),
        utopia_store::column_profiles::ColumnProfile,
    >,
    ds_id: Uuid,
    schema: &str,
    table: &str,
) -> serde_json::Value {
    let cols: Vec<serde_json::Value> = columns.iter().map(|c| {
        let p = profiles.get(&(ds_id, schema.to_string(), table.to_string(), c.column.clone()));
        serde_json::json!({
            "column": c.column, "data_type": c.data_type,
            "is_primary_key": c.is_primary_key, "references_table": c.references_table,
            "sampled_rows": p.map(|p| p.sampled_rows), "distinct_ratio": p.map(|p| p.distinct_ratio),
            "null_ratio": p.map(|p| p.null_ratio),
        })
    }).collect();
    serde_json::json!({ "columns": cols })
}

#[cfg(test)]
mod tests {
    use super::{
        aligned_section, column_line, open_statements_section, parse_description, proposal_cap,
        sanitize_key, unique_key,
    };
    use crate::query_engine::SchemaColumn;
    use serde_json::json;

    fn column(pk: bool, fk: Option<&str>, comment: Option<&str>) -> SchemaColumn {
        SchemaColumn {
            schema: "a".into(),
            table: "t".into(),
            column: "id".into(),
            data_type: "integer".into(),
            comment: comment.map(str::to_string),
            is_primary_key: pk,
            references_table: fk.map(str::to_string),
        }
    }

    #[test]
    fn a_column_line_marks_its_keys_before_the_comment() {
        assert_eq!(
            column_line(&column(false, None, None)),
            "  id integer
"
        );
        assert_eq!(
            column_line(&column(true, None, Some("Order id"))),
            "  id integer [PK] -- Order id
"
        );
        assert_eq!(
            column_line(&column(false, Some("a.orders"), None)),
            "  id integer [FK→a.orders]
"
        );
        // 一对一的扩展表：主键同时是外键，两个都标
        assert_eq!(
            column_line(&column(true, Some("a.p1"), None)),
            "  id integer [PK, FK→a.p1]
"
        );
        // 注释里写着 PK 的普通列，与标记分得开
        assert_eq!(
            column_line(&column(false, None, Some("PK"))),
            "  id integer -- PK
"
        );
    }

    #[test]
    fn a_description_is_kept_only_when_it_says_something() {
        let (d, qs) = parse_description(
            "```json\n{\"description\": \"dw.dwd_ord_dtl: one row per order line.\", \
             \"questions\": [\" Which ord_st values count? \", \"\", \"Exclude is_test = 1?\"]}\n```",
        )
        .unwrap();
        assert_eq!(d, "dw.dwd_ord_dtl: one row per order line.");
        // 空问题丢掉、首尾空白剥掉，顺序保留
        assert_eq!(
            qs,
            vec!["Which ord_st values count?", "Exclude is_test = 1?"]
        );
        // 空描述整个不要：一个空描述盖掉上一轮的好描述，比没写更糟
        assert!(parse_description("{\"description\": \"  \", \"questions\": []}").is_none());
        assert!(parse_description("not json").is_none());
        // 问题没给也行，描述照收
        assert_eq!(
            parse_description("{\"description\": \"x\"}").unwrap().1,
            Vec::<String>::new()
        );
    }

    #[test]
    fn adopted_alignments_enter_the_mapping_prompt_only_when_present() {
        // 没采纳过对齐：提示词一个字不多（0076 cut 3 之前的行为不变）
        assert_eq!(aligned_section(&[]), "");
        let aligned = vec![(
            "order_total".to_string(),
            json!({"label": "Total", "source": {"source": "shop-db", "table": "shop.orders", "expr": "total"}}),
        )];
        let txt = aligned_section(&aligned);
        assert!(txt.contains("Adopted attribute alignments"));
        assert!(txt.contains("Total (order_total) on shop-db.shop.orders [total]"));
        // label 缺了用 key 兜底，source 缺了也不 panic
        let bare = vec![("k".to_string(), json!({}))];
        assert!(aligned_section(&bare).contains("k (k) on . []"));
    }

    #[test]
    fn open_statements_enter_the_mapping_prompt_only_when_present() {
        use utopia_store::phrase_bindings::PhraseSignature;
        assert_eq!(open_statements_section(&[]), "");
        let sig = PhraseSignature {
            phrase: "located in".into(),
            subject_type_id: None,
            subject_type_key: Some("organization".into()),
            object_type_id: None,
            object_type_key: Some("place".into()),
            object_is_value: false,
            count: 3,
            examples: vec!["Acme —located in→ London".into()],
            quotes: vec![],
            example_statement_ids: vec![],
        };
        let txt = open_statements_section(&[sig]);
        assert!(txt.contains("Open-graph statements"));
        assert!(txt.contains("located in (3 statements) e.g. Acme —located in→ London"));
    }

    #[test]
    fn a_bigger_schema_gets_a_bigger_cap() {
        // 小库不缩水：从前写死的 12 在这一端是对的
        assert_eq!(proposal_cap(1), 12);
        assert_eq!(proposal_cap(4), 12);
        // 八张表的 TPC-H：从前 12 条封顶，二十四条真值只覆盖了 6 条（#501）
        assert_eq!(proposal_cap(8), 24);
        // TPC-DS 二十四张表
        assert_eq!(proposal_cap(24), 60);
        // 再大也到此为止：提示词与一轮人工审阅都有自己的上限
        assert_eq!(proposal_cap(300), 60);
        // 一张表都没扫见（源连不上、schema 是空的）也不该是 0——
        // **0 条上限会把「连不上」变成「模型什么都没提」**，两件事又混在一起了
        assert_eq!(proposal_cap(0), 12);
    }

    #[test]
    fn a_model_key_is_sanitized_to_snake_case() {
        assert_eq!(sanitize_key("Order Line"), "order_line");
        assert_eq!(sanitize_key("  GMV--Total  "), "gmv_total");
        assert_eq!(sanitize_key("订单"), "", "非 ASCII 规整不出键，调用方丢弃");
        assert_eq!(sanitize_key("a".repeat(60).as_str()).len(), 40);
    }

    #[test]
    fn a_taken_key_gets_a_suffix_within_the_limit() {
        let mut used = std::collections::HashSet::new();
        assert_eq!(unique_key("customer", &mut used), "customer");
        // 本体已有或本轮另一张表先用了：缀尾巴，不覆盖
        assert_eq!(unique_key("customer", &mut used), "customer_2");
        assert_eq!(unique_key("customer", &mut used), "customer_3");
        // 长键缀尾巴也不超 40
        let long = "x".repeat(40);
        let mut used2 = std::collections::HashSet::from([long.clone()]);
        let k = unique_key(&long, &mut used2);
        assert!(k.len() <= 40);
        assert!(k.ends_with("_2"));
    }

    mod table_proposals {
        use super::super::{table_proposals, TableGroup};
        use crate::query_engine::SchemaColumn;
        use serde_json::json;
        use uuid::Uuid;

        fn col(name: &str, pk: bool, fk: Option<&str>) -> SchemaColumn {
            SchemaColumn {
                schema: "shop".into(),
                table: "orders".into(),
                column: name.into(),
                data_type: "text".into(),
                comment: None,
                is_primary_key: pk,
                references_table: fk.map(str::to_string),
            }
        }

        fn batch() -> Vec<TableGroup> {
            vec![(
                Uuid::now_v7(),
                "shop-db".into(),
                "shop".into(),
                "orders".into(),
                vec![
                    col("id", true, None),
                    col("customer_id", false, Some("shop.customers")),
                    col("status", false, None),
                    col("total", false, None),
                ],
            )]
        }

        fn run(
            tables: serde_json::Value,
            batch: &[TableGroup],
            class_keys: &[&str],
            rejected: &[&str],
        ) -> Vec<utopia_store::ontology::AgentProposal> {
            let (items, _, _) = table_proposals(
                &tables["tables"].as_array().unwrap().clone(),
                batch,
                &std::collections::HashMap::new(),
                &class_keys.iter().map(|s| s.to_string()).collect(),
                &rejected.iter().map(|s| s.to_string()).collect(),
                &mut std::collections::HashSet::new(),
                &[],
            );
            items
        }

        #[test]
        fn one_class_per_table_and_keys_never_become_attributes() {
            let items = run(
                json!({"tables": [{
                    "source": "shop-db", "table": "shop.orders", "align_to": null,
                    "class": {"key": "order", "label": "订单", "description": "一笔购买"},
                    "columns": [
                        {"column": "id", "role": "key"},
                        {"column": "customer_id", "role": "join"},
                        {"column": "status", "role": "attribute", "key": "order_status"},
                        {"column": "total", "role": "attribute", "datatype": "number"}
                    ]
                }]}),
                &batch(),
                &[],
                &[],
            );
            let classes: Vec<_> = items
                .iter()
                .filter(|i| i.section == "entity_types")
                .collect();
            let attrs: Vec<_> = items
                .iter()
                .filter(|i| i.section == "attribute_types")
                .collect();
            assert_eq!(classes.len(), 1, "一表一类");
            assert_eq!(attrs.len(), 2, "key/join 不提属性");
            assert_eq!(attrs[0].payload["domains"], json!(["order"]));
            // 每列归属：模型没给键的列用列名当键
            assert_eq!(attrs[1].key, "total");
            assert_eq!(attrs[1].payload["datatype"], "number");
        }

        #[test]
        fn unsaid_columns_fall_back_to_catalog_roles() {
            // 模型只提了类，一列都没说：PK/FK 兜底成 key，其余落属性——不静默丢列
            let items = run(
                json!({"tables": [{
                    "source": "shop-db", "table": "shop.orders",
                    "class": {"key": "order", "label": "订单"}
                }]}),
                &batch(),
                &[],
                &[],
            );
            let attrs: Vec<_> = items
                .iter()
                .filter(|i| i.section == "attribute_types")
                .collect();
            assert_eq!(attrs.len(), 2);
            assert!(attrs.iter().all(|a| a.key == "status" || a.key == "total"));
        }

        #[test]
        fn align_to_reuses_the_existing_class_instead_of_a_duplicate() {
            let items = run(
                json!({"tables": [{
                    "source": "shop-db", "table": "shop.orders", "align_to": "purchase_order",
                    "class": {"key": "order", "label": "订单"},
                    "columns": [{"column": "status", "role": "attribute"}]
                }]}),
                &batch(),
                &["purchase_order"],
                &[],
            );
            assert!(
                items.iter().all(|i| i.section == "attribute_types"),
                "对齐了就不另提类"
            );
            assert_eq!(items[0].payload["domains"], json!(["purchase_order"]));
        }

        #[test]
        fn a_junction_table_proposes_no_class_and_no_attributes() {
            let items = run(
                json!({"tables": [{
                    "source": "shop-db", "table": "shop.orders", "class": null,
                    "columns": [{"column": "status", "role": "attribute"}]
                }]}),
                &batch(),
                &[],
                &[],
            );
            assert!(
                items.is_empty(),
                "junction 无类，属性无处挂（关系是 cut 2）"
            );
        }

        #[test]
        fn a_junction_is_recognized_even_when_the_model_proposes_a_class() {
            // 两条链接列 + 审计列，没实义列：判定不交给模型（0076 cut 2）
            let junction_batch: Vec<TableGroup> = vec![(
                Uuid::now_v7(),
                "shop-db".into(),
                "shop".into(),
                "order_tags".into(),
                vec![
                    col("order_id", false, Some("shop.orders")),
                    col("tag_id", false, Some("shop.tags")),
                    col("created_at", false, None),
                ],
            )];
            let items = run(
                json!({"tables": [{
                    "source": "shop-db", "table": "shop.order_tags",
                    "class": {"key": "order_tag", "label": "订单标签"},
                    "columns": [{"column": "created_at", "role": "attribute"}]
                }]}),
                &junction_batch,
                &[],
                &[],
            );
            assert!(
                items.is_empty(),
                "catalog/名字看得出是中间表：不提类不提属性，只等关系"
            );
        }

        #[test]
        fn a_rejected_key_never_comes_back() {
            let items = run(
                json!({"tables": [{
                    "source": "shop-db", "table": "shop.orders",
                    "class": {"key": "order", "label": "订单"},
                    "columns": [{"column": "status", "role": "attribute"}]
                }]}),
                &batch(),
                &[],
                &["order", "status"],
            );
            assert!(items.is_empty(), "人拒过的键不再提");
        }

        #[test]
        fn a_table_the_model_made_up_is_skipped() {
            let items = run(
                json!({"tables": [{
                    "source": "shop-db", "table": "shop.ghost",
                    "class": {"key": "ghost", "label": "幽灵"}
                }]}),
                &batch(),
                &[],
                &[],
            );
            assert!(items.is_empty());
        }
    }
}
