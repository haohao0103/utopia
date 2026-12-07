//! 数据验证的关系提案（0076 决定 4 / cut 2）：名字提候选，行数据裁决。
//!
//! 三闸按序过：(a) 声明的外键先当候选（catalog 的 `references_table`）；
//! (b) 值包含——引用列的采样 distinct 值要含于被引键的；(c) join 探测
//! （`SELECT 1 … LIMIT 1`）要真返回一行。稠密整数键几乎含得住任何整数样本，
//! 所以再加一道巧合守卫：键值域近乎全覆盖候选值、且名字无共词时，join 本身
//! 不够格——交模型仅凭名字判断。**过不了闸的候选完全不进提案队列**，只记
//! `ontology_agent_reviews`（kind=relation_candidate，outcome=declined，
//! basis=失败的闸+画像指纹）：数据没变的下一轮不再重测。
//!
//! junction 表（两条外键、没别的实义列）提两条关系，不提自己的类。
//! 关系的 domain/range 用本轮类提案的键或已有类的键；人先采纳类、再采纳
//! 关系（`adopt()` 的 `lock_classes` 会挡住还不存在的类）——同一扇门，不改。

use crate::mappings::{question_ids, sanitize_key, unique_key};
use crate::query_engine::{QueryEngine, SchemaColumn};
use crate::schema_profiling::quote_ident;
use serde_json::{json, Value};
use std::collections::HashSet;
use utopia_store::column_profiles::ColumnProfile;
use uuid::Uuid;

/// 巧合守卫的覆盖率阈值：目标键的 [min,max] 装下候选值到这个比例以上，
/// 且名字无共词，就认为「稠密 id 装得下任何人」，join 不算数
const COINCIDENCE_COVER: f64 = 0.9;

/// 一张表：源身份 + catalog 列（与 mappings 的表组同构，这里不依赖那边的私有类型）
pub struct Table<'a> {
    pub ds_id: Uuid,
    pub source: &'a str,
    pub schema: &'a str,
    pub name: &'a str,
    pub columns: &'a [SchemaColumn],
}

impl<'a> Table<'a> {
    pub fn full(&self) -> String {
        format!("{}.{}", self.schema, self.name)
    }
    /// 单列主键（catalog 明说的）
    fn pk(&self) -> Option<&SchemaColumn> {
        self.columns.iter().find(|c| c.is_primary_key)
    }
}

/// 一个候选：谁指向谁（同一源内；跨源 join 探不了，一期不做）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    pub from_table: String,
    pub from_column: String,
    pub to_table: String,
    pub to_column: String,
    /// catalog 声明的外键——快 path，仍要过值包含与 join
    pub declared: bool,
}

impl Candidate {
    /// 记忆里的形状：候选的身份就是这四个名字
    pub fn shape(&self, source: &str) -> Value {
        json!({
            "source": source,
            "from": format!("{}.{}", self.from_table, self.from_column),
            "to": format!("{}.{}", self.to_table, self.to_column),
        })
    }
}

/// 验证的裁决。纯闸只产出这两种：失败（join 不连、巧合守卫否）在调用方
/// 记 declined，不经过这里——评审记忆要能答「为什么没提」，basis 在调用方拼
#[derive(Debug, Clone, PartialEq)]
pub enum Verdict {
    Verified {
        containment: f64,
    },
    /// 巧合守卫触发：数据装得下但名字不搭界，交模型仅凭名判断
    NeedsNameJudgment {
        containment: f64,
    },
}

/// 声明外键 + 名字猜的候选。名字规则（Auto Ontology 的移植）：`<x>_id` / `<x>id`
/// 指向叫 `x` / `xs` / `xes` 的表的键；`customer_no` 这类非 id 尾巴不猜——
/// 猜错的代价是一次白烧的 join 探测，宁缺勿滥
pub fn candidates(tables: &[Table<'_>]) -> Vec<(usize, Candidate)> {
    let mut out: Vec<(usize, Candidate)> = Vec::new();
    let mut seen: HashSet<(String, String, String, String)> = HashSet::new();
    for (i, t) in tables.iter().enumerate() {
        for c in t.columns {
            // 声明的外键：目标键取那张表的单列主键；读不出主键就不猜目标列
            if let Some(ref_table) = &c.references_table {
                if let Some(target) = tables
                    .iter()
                    .find(|x| x.ds_id == t.ds_id && x.full() == *ref_table)
                {
                    if let Some(pk) = target.pk() {
                        let cand = Candidate {
                            from_table: t.full(),
                            from_column: c.column.clone(),
                            to_table: target.full(),
                            to_column: pk.column.clone(),
                            declared: true,
                        };
                        let k = (
                            cand.from_table.clone(),
                            cand.from_column.clone(),
                            cand.to_table.clone(),
                            cand.to_column.clone(),
                        );
                        if seen.insert(k) {
                            out.push((i, cand));
                        }
                        continue;
                    }
                }
            }
            // 名字猜的：`customer_id` → customers 表的键
            let stem = name_stem(&c.column);
            let Some(stem) = stem else { continue };
            for target in tables.iter() {
                if target.ds_id != t.ds_id || target.full() == t.full() {
                    continue;
                }
                if !table_matches(target.name, &stem) {
                    continue;
                }
                let Some(pk) = target.pk() else { continue };
                let cand = Candidate {
                    from_table: t.full(),
                    from_column: c.column.clone(),
                    to_table: target.full(),
                    to_column: pk.column.clone(),
                    declared: false,
                };
                let k = (
                    cand.from_table.clone(),
                    cand.from_column.clone(),
                    cand.to_table.clone(),
                    cand.to_column.clone(),
                );
                if seen.insert(k) {
                    out.push((i, cand));
                }
            }
        }
    }
    out
}

/// `customer_id` / `customerid` → `customer`；别的形状不猜
fn name_stem(column: &str) -> Option<String> {
    let lower = column.to_ascii_lowercase();
    let stem = lower
        .strip_suffix("_id")
        .or_else(|| lower.strip_suffix("id").filter(|s| s.len() >= 3))?;
    let stem = stem.trim_end_matches('_');
    if stem.is_empty() || stem == "id" {
        None
    } else {
        Some(stem.to_string())
    }
}

/// 表名与词干对上：同名、复数 s、复数 es（`box`→`boxes`）
fn table_matches(table: &str, stem: &str) -> bool {
    let t = table.to_ascii_lowercase();
    t == stem || t == format!("{stem}s") || t == format!("{stem}es")
}

/// 两个名字有共词吗（巧合守卫用）：`orders.customer_id` vs `customers.id`
/// 共 `customer`；`orders.seq` vs `customers.id` 一个都不共。
/// schema 前缀不算——同库的表都顶着同一个 schema，靠它谁都搭得上
pub fn names_share_token(
    from_table: &str,
    from_column: &str,
    to_table: &str,
    to_column: &str,
) -> bool {
    let bare = |t: &str| t.rsplit('.').next().unwrap_or(t).to_string();
    let mut a = tokens(&bare(from_table));
    a.extend(tokens(from_column));
    let mut b = tokens(&bare(to_table));
    b.extend(tokens(to_column));
    // id/pk/key 这类通用词不算共词——每张表都有 id，靠它谁都搭得上
    const GENERIC: &[&str] = &["id", "pk", "key", "no", "num", "code"];
    a.iter()
        .any(|x| !GENERIC.contains(&x.as_str()) && b.contains(x))
}

fn tokens(name: &str) -> Vec<String> {
    let lower = name.to_ascii_lowercase();
    let mut out: Vec<String> = lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();
    // 简单去复数：customers → customer，共词判断不被单复数骗过。
    // orders → order 也要去（len ≥ 3）；但 status/address 这类 -ss/-us 结尾的不是复数
    for t in &mut out {
        if t.len() >= 3 && t.ends_with('s') && !t.ends_with("ss") && !t.ends_with("us") {
            t.pop();
        }
    }
    out
}

/// 三闸的纯逻辑（不碰引擎）：值包含 → 巧合守卫。join 探测在外面做——
/// 采样里对不上的值可能在全表里对得上（200 行截断），join 是最终裁决。
/// containment 零只降为「要名字判断」不直接否：两张表各采 200 行，
/// 值集不相交可能是采样窗错位，不是数据否了它
pub fn gates(
    cand: &Candidate,
    from_profile: Option<&ColumnProfile>,
    to_profile: Option<&ColumnProfile>,
) -> Verdict {
    let (Some(fp), Some(tp)) = (from_profile, to_profile) else {
        // 没画像就没有采样证据；join 还能兜底，但值包含无从算起——按未知放行到 join
        return Verdict::Verified { containment: -1.0 };
    };
    let from_vals: Vec<&Value> = fp
        .distinct_values
        .as_array()
        .map(|a| a.iter().filter(|v| !v.is_null()).collect())
        .unwrap_or_default();
    let to_vals: Vec<&Value> = tp
        .distinct_values
        .as_array()
        .map(|a| a.iter().filter(|v| !v.is_null()).collect())
        .unwrap_or_default();
    // 两边的值都采到了才能算包含；高基数列没采值，join 兜底。
    // 未知按 -1.0 记（不是 1.0——评审卡上「没算过」不该显示成「全包含」）
    let containment = if from_vals.is_empty() || to_vals.is_empty() {
        -1.0
    } else {
        let contained = from_vals.iter().filter(|v| to_vals.contains(v)).count();
        contained as f64 / from_vals.len() as f64
    };
    // 巧合守卫：目标键近乎全覆盖候选值域 + 名字无共词 → join 不算数；
    // 声明的外键不受守卫拦：catalog 已经说过它们相连。
    // 值不相交（containment == 0.0）也触发——但只对真采到两边值的候选：
    // 一边没采值时 0 包含无从谈起，不能拿「未知」当巧合的证据
    if !cand.declared
        && !names_share_token(
            &cand.from_table,
            &cand.from_column,
            &cand.to_table,
            &cand.to_column,
        )
        && (containment == 0.0
            || (!from_vals.is_empty() && dense_cover(&from_vals, tp) >= COINCIDENCE_COVER))
    {
        return Verdict::NeedsNameJudgment { containment };
    }
    Verdict::Verified { containment }
}

/// 目标键的 [min,max] 装下候选值的比例。两边都得是数值才有「稠密」一说
fn dense_cover(from_vals: &[&Value], to: &ColumnProfile) -> f64 {
    let (Some(min), Some(max)) = (
        to.num_min.as_deref().and_then(|s| s.parse::<f64>().ok()),
        to.num_max.as_deref().and_then(|s| s.parse::<f64>().ok()),
    ) else {
        return 0.0;
    };
    if max <= min || from_vals.is_empty() {
        return 0.0;
    }
    let nums: Vec<f64> = from_vals
        .iter()
        .filter_map(|v| {
            v.as_f64()
                .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
        })
        .collect();
    if nums.len() != from_vals.len() {
        return 0.0; // 混着文本的值域谈不上稠密整数巧合
    }
    let inside = nums.iter().filter(|n| **n >= min && **n <= max).count();
    inside as f64 / nums.len() as f64
}

/// 一条验证过的关系提案。domains/ranges 是类键（本轮提的或已有的），
/// 采纳时 `lock_classes` 要求类先存在——人先采纳类再采纳关系
pub struct RelationProposal {
    pub key: String,
    pub payload: Value,
    pub serves: Vec<Uuid>,
    pub evidence: Value,
}

/// 裁决与画像 → 提案（纯函数）。键从表列名派生（`orders_customer`），撞了缀尾巴。
/// 模型给的 label/description/questions 有就收，没有就从名字造一个中性的
#[allow(clippy::too_many_arguments)]
pub fn relation_proposal(
    cand: &Candidate,
    verdict: &Verdict,
    from_class: &str,
    to_class: &str,
    source_name: &str,
    ds_id: Uuid,
    model: Option<&Value>,
    questions: &[utopia_store::competency_questions::Question],
    used_keys: &mut HashSet<String>,
    from_profile: Option<&ColumnProfile>,
    to_profile: Option<&ColumnProfile>,
) -> Option<RelationProposal> {
    let (Verdict::Verified { containment } | Verdict::NeedsNameJudgment { containment }) = verdict;
    let raw = model
        .and_then(|m| m["key"].as_str())
        .filter(|k| !k.trim().is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| default_relation_key(cand));
    let key = sanitize_key(&raw);
    if key.is_empty() {
        return None;
    }
    let key = unique_key(&key, used_keys);
    let label = model
        .and_then(|m| m["label"].as_str())
        .map(str::to_string)
        .unwrap_or_else(|| format!("{} → {}", cand.from_table, cand.to_table));
    let description = model
        .and_then(|m| m["description"].as_str())
        .unwrap_or("")
        .to_string();
    let serves = question_ids(model.and_then(|m| m.get("questions")), questions);
    let payload = json!({
        "key": key, "label": label, "description": description,
        "domains": [from_class], "ranges": [to_class],
        "proposed_by": "exploration",
        "source": {"datasource_id": ds_id, "source": source_name,
                   "table": cand.from_table, "column": cand.from_column,
                   "references": {"table": cand.to_table, "column": cand.to_column}},
    });
    let evidence = json!({
        "declared_fk": cand.declared,
        "containment": containment,
        "join_probe": true,
        "from": from_profile.map(profile_evidence),
        "to": to_profile.map(profile_evidence),
    });
    Some(RelationProposal {
        key,
        payload,
        serves,
        evidence,
    })
}

/// 默认键：`orders_customer`（源表 + 指向的词干）
fn default_relation_key(cand: &Candidate) -> String {
    let from = cand
        .from_table
        .rsplit('.')
        .next()
        .unwrap_or(&cand.from_table);
    let stem = name_stem(&cand.from_column).unwrap_or_else(|| cand.from_column.clone());
    format!("{from}_{stem}")
}

fn profile_evidence(p: &ColumnProfile) -> Value {
    json!({
        "sampled_rows": p.sampled_rows, "distinct_ratio": p.distinct_ratio,
        "null_ratio": p.null_ratio, "num_min": p.num_min, "num_max": p.num_max,
    })
}

/// 画像指纹：两列的采样统计串一起。数据没变（指纹没变）的 declined 候选不再重测
pub fn candidate_basis(fp: Option<&ColumnProfile>, tp: Option<&ColumnProfile>) -> String {
    fn one(p: Option<&ColumnProfile>) -> String {
        p.map(|p| {
            format!(
                "{}:{}:{:.4}:{:.4}",
                p.sampled_rows, p.column_name, p.distinct_ratio, p.null_ratio
            )
        })
        .unwrap_or_else(|| "unprofiled".into())
    }
    format!("{}|{}", one(fp), one(tp))
}

/// join 探测：真的有一行连得上吗。SQL 由 catalog 名字拼、按方言引起来，
/// 过引擎的安全闸（单条 SELECT + LIMIT + 只读会话 + 超时）
pub async fn join_probe(
    engine: &dyn QueryEngine,
    engine_name: &str,
    cand: &Candidate,
) -> anyhow::Result<bool> {
    let q = |n: &str| quote_ident(engine_name, n);
    let (fs, ft) = split_qualified(&cand.from_table);
    let (ts, tt) = split_qualified(&cand.to_table);
    let sql = format!(
        "SELECT 1 FROM {}.{} a JOIN {}.{} b ON a.{} = b.{} LIMIT 1",
        q(fs),
        q(ft),
        q(ts),
        q(tt),
        q(&cand.from_column),
        q(&cand.to_column),
    );
    let guarded = crate::query_engine::guard_sql_for(engine_name, &sql)?;
    let result = engine.execute(&guarded).await?;
    Ok(!result.rows.is_empty())
}

fn split_qualified(name: &str) -> (&str, &str) {
    name.split_once('.').unwrap_or(("", name))
}

/// junction 表：恰好两条外键列、其余全是键或审计列（created_at 这类）。
/// 一表一类的例外（0076 决定 4）：它提两条关系，不提自己的类。
/// 没声明外键的引擎（Trino 等）看名字：≥2 条 `<x>_id`、其余全是键/审计列也算
pub fn is_junction(t: &Table<'_>) -> bool {
    let links = t
        .columns
        .iter()
        .filter(|c| c.references_table.is_some() || name_stem(&c.column).is_some())
        .count();
    if links != 2 {
        return false;
    }
    t.columns.iter().all(|c| {
        c.is_primary_key
            || c.references_table.is_some()
            || name_stem(&c.column).is_some()
            || is_audit_column(&c.column)
    })
}

fn is_audit_column(name: &str) -> bool {
    const AUDIT: &[&str] = &[
        "created_at",
        "updated_at",
        "created_by",
        "updated_by",
        "deleted_at",
        "version",
    ];
    AUDIT.contains(&name.to_ascii_lowercase().as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn col(table: &str, name: &str, pk: bool, fk: Option<&str>) -> SchemaColumn {
        SchemaColumn {
            schema: "shop".into(),
            table: table.into(),
            column: name.into(),
            data_type: "integer".into(),
            comment: None,
            is_primary_key: pk,
            references_table: fk.map(str::to_string),
        }
    }

    fn profile(
        column: &str,
        vals: Vec<Value>,
        min: Option<&str>,
        max: Option<&str>,
    ) -> ColumnProfile {
        let n = vals.len() as i64;
        ColumnProfile {
            schema_name: "shop".into(),
            table_name: "t".into(),
            column_name: column.into(),
            sampled_rows: n,
            distinct_ratio: 1.0,
            null_ratio: 0.0,
            distinct_values: Value::Array(vals),
            date_format: None,
            num_min: min.map(str::to_string),
            num_max: max.map(str::to_string),
        }
    }

    fn cand(from_col: &str, to_table: &str, declared: bool) -> Candidate {
        Candidate {
            from_table: "shop.orders".into(),
            from_column: from_col.into(),
            to_table: to_table.into(),
            to_column: "id".into(),
            declared,
        }
    }

    #[test]
    fn declared_fks_and_name_guesses_become_candidates_once_each() {
        let orders = vec![
            col("orders", "id", true, None),
            col("orders", "customer_id", false, Some("shop.customers")),
            col("orders", "coupon_id", false, None),
        ];
        let customers = vec![col("customers", "id", true, None)];
        let coupons = vec![col("coupons", "id", true, None)];
        let ds = Uuid::now_v7();
        let tables = vec![
            Table {
                ds_id: ds,
                source: "s",
                schema: "shop",
                name: "orders",
                columns: &orders,
            },
            Table {
                ds_id: ds,
                source: "s",
                schema: "shop",
                name: "customers",
                columns: &customers,
            },
            Table {
                ds_id: ds,
                source: "s",
                schema: "shop",
                name: "coupons",
                columns: &coupons,
            },
        ];
        let cands = candidates(&tables);
        assert_eq!(cands.len(), 2);
        assert!(cands[0].1.declared, "catalog 说的先当候选");
        assert_eq!(cands[0].1.to_table, "shop.customers");
        assert!(!cands[1].1.declared, "coupon_id 是名字猜的");
        assert_eq!(cands[1].1.to_table, "shop.coupons");
    }

    #[test]
    fn a_non_id_suffix_is_not_guessed() {
        assert_eq!(name_stem("customer_id").as_deref(), Some("customer"));
        assert_eq!(name_stem("customerid").as_deref(), Some("customer"));
        assert_eq!(name_stem("customer_no"), None);
        assert_eq!(name_stem("id"), None);
        assert!(table_matches("customers", "customer"));
        assert!(table_matches("boxes", "box"));
        assert!(!table_matches("orders", "customer"));
    }

    #[test]
    fn disjoint_samples_need_a_name_judgment_not_an_outright_refusal() {
        // 名字搭界的：采样窗可能错位，join 是最终裁决——不在这里否
        let fp = profile("customer_id", vec![json!(1), json!(2)], None, None);
        let tp = profile("id", vec![json!(7), json!(8)], None, None);
        assert!(
            matches!(gates(&cand("customer_id", "shop.customers", true), Some(&fp), Some(&tp)),
            Verdict::Verified { containment } if containment == 0.0)
        );
        // 名字不搭界的：值又不相交，join 过了也要模型凭名判断
        assert!(matches!(
            gates(&cand("seq", "shop.customers", false), Some(&fp), Some(&tp)),
            Verdict::NeedsNameJudgment { .. }
        ));
    }

    #[test]
    fn a_dense_id_with_no_shared_token_needs_the_models_name_judgment() {
        // orders.seq 的值全落在 customers.id 的 [1,1000000] 里：稠密键装得下任何人
        let fp = profile("seq", vec![json!(3), json!(9)], None, None);
        let tp = profile("id", vec![], Some("1"), Some("1000000"));
        let v = gates(&cand("seq", "shop.customers", false), Some(&fp), Some(&tp));
        assert!(matches!(v, Verdict::NeedsNameJudgment { .. }));
        // 名字搭界（customer_id → customers）就不触发守卫：数据 + 名字都指向它
        let fp2 = profile("customer_id", vec![json!(3), json!(9)], None, None);
        let v2 = gates(
            &cand("customer_id", "shop.customers", false),
            Some(&fp2),
            Some(&tp),
        );
        assert!(matches!(v2, Verdict::Verified { .. }));
        // 声明的外键不受守卫拦：catalog 已经说过它们相连
        let v3 = gates(&cand("seq", "shop.customers", true), Some(&fp), Some(&tp));
        assert!(matches!(v3, Verdict::Verified { .. }));
    }

    #[test]
    fn generic_tokens_do_not_make_names_share() {
        assert!(names_share_token(
            "orders",
            "customer_id",
            "customers",
            "id"
        ));
        assert!(
            !names_share_token("orders", "seq", "customers", "id"),
            "id 是通用词，谁都有的不算共词"
        );
        assert!(
            !names_share_token("shop.orders", "seq", "shop.customers", "id"),
            "schema 前缀不算共词——同库的表都顶着它"
        );
        assert!(names_share_token(
            "shop.orders",
            "customer_id",
            "shop.customers",
            "id"
        ));
    }

    #[test]
    fn unprofiled_columns_fall_through_to_the_join() {
        assert!(matches!(
            gates(&cand("customer_id", "shop.customers", false), None, None),
            Verdict::Verified { .. }
        ));
    }

    #[test]
    fn a_junction_is_two_fks_and_nothing_else() {
        let j = vec![
            col("order_items", "order_id", true, Some("shop.orders")),
            col("order_items", "product_id", true, Some("shop.products")),
            col("order_items", "created_at", false, None),
        ];
        let ds = Uuid::now_v7();
        let t = Table {
            ds_id: ds,
            source: "s",
            schema: "shop",
            name: "order_items",
            columns: &j,
        };
        assert!(is_junction(&t));
        // 没声明外键的引擎：两条 `<x>_id` 也算（Trino 读不出 FK）
        let by_name = vec![
            col("order_items", "order_id", true, None),
            col("order_items", "product_id", true, None),
        ];
        let t3 = Table {
            ds_id: ds,
            source: "s",
            schema: "shop",
            name: "order_items",
            columns: &by_name,
        };
        assert!(is_junction(&t3));
        let mut wide = j.clone();
        wide.push(col("order_items", "quantity", false, None));
        let t2 = Table {
            ds_id: ds,
            source: "s",
            schema: "shop",
            name: "order_items",
            columns: &wide,
        };
        assert!(
            !is_junction(&t2),
            "有实义列的中间表是个类（带数量的订单行）"
        );
    }

    #[test]
    fn a_verified_candidate_becomes_a_proposal_with_evidence() {
        let c = cand("customer_id", "shop.customers", true);
        let fp = profile("customer_id", vec![json!(1)], None, None);
        let mut used = HashSet::new();
        let p = relation_proposal(
            &c,
            &Verdict::Verified { containment: 1.0 },
            "order",
            "customer",
            "shop-db",
            Uuid::now_v7(),
            Some(&json!({"label": "下单客户", "description": "订单属于哪个客户"})),
            &[],
            &mut used,
            Some(&fp),
            None,
        )
        .unwrap();
        assert_eq!(p.key, "orders_customer");
        assert_eq!(p.payload["domains"], json!(["order"]));
        assert_eq!(p.payload["ranges"], json!(["customer"]));
        assert_eq!(p.payload["label"], "下单客户");
        assert_eq!(p.evidence["declared_fk"], true);
        assert_eq!(p.evidence["join_probe"], true);
    }

    #[test]
    fn the_basis_changes_when_the_data_changes() {
        let a = profile("customer_id", vec![json!(1)], None, None);
        let b = profile("id", vec![json!(1)], None, None);
        let base = candidate_basis(Some(&a), Some(&b));
        let mut a2 = a.clone();
        a2.sampled_rows = 400;
        assert_ne!(base, candidate_basis(Some(&a2), Some(&b)), "数据变了要重测");
        assert_eq!(base, candidate_basis(Some(&a), Some(&b)), "数据没变不重测");
    }
}
