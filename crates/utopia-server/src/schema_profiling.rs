//! 列画像（0076 决定 2）：SQL 算证据，不问模型。
//!
//! 每张表按 `ROW_CAP` 一页采样（引擎的 `execute` 只读、限时，采样天然有界），
//! 每列算：采样行数、distinct 比例（≥95% 读作唯一）、空值比例、低基数枚举值
//! （≤20，高基数列永不采值）、日期格式、数值范围。写进 `column_profiles`，
//! 喂探索的提案提示词，也上评审卡片——模型判断，SQL 计数。
//!
//! 一期只画 postgres 与 mysql（已拍板）；别的引擎跳过并在日志里说一声，
//! 不猜方言。表名列名来自引擎自己的 catalog，仍按方言引起来再拼进 SQL。

use crate::query_engine::{QueryEngine, SchemaColumn};
use crate::state::AppState;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use utopia_store::column_profiles::ColumnProfile;
use uuid::Uuid;

/// distinct 比例到这个数以上读作唯一（0076 决定 2）
pub const UNIQUE_RATIO: f64 = 0.95;
/// 低基数列最多存这么多个枚举值
const ENUM_CAP: usize = 20;
/// 一轮画像最多这么多张表（同 sync-schema 的限量；其余等下一轮）
const MAX_TABLES: usize = 200;

/// 任务入口：画一个挂载源的全部表。纯 SQL，没有模型调用
pub async fn profile_source(state: &AppState, kb_id: Uuid, ds_id: Uuid) -> anyhow::Result<()> {
    let mounted = utopia_store::datasources::mounted(&state.pool, kb_id).await?;
    let ds = mounted
        .iter()
        .find(|d| d.id == ds_id)
        .ok_or_else(|| anyhow::anyhow!("Data source is not mounted on this knowledge base"))?;
    let (engine_name, conn) =
        utopia_store::datasources::engine_and_conn(&state.pool, ds_id).await?;
    if !matches!(engine_name.as_str(), "postgres" | "mysql") {
        tracing::info!(%kb_id, source = %ds.name, engine = %engine_name,
            "列画像一期只画 postgres / mysql，这个源跳过");
        return Ok(());
    }
    let engine = crate::query_engine::engine_for(&engine_name, &conn)?;
    let cols = engine.fetch_schema().await?;

    // 按表分组，保持 catalog 的列序
    let mut tables: BTreeMap<(String, String), Vec<SchemaColumn>> = BTreeMap::new();
    for c in cols {
        tables
            .entry((c.schema.clone(), c.table.clone()))
            .or_default()
            .push(c);
    }
    let total = tables.len();
    let mut profiled = 0usize;
    for ((schema, table), columns) in tables.into_iter().take(MAX_TABLES) {
        match profile_table(engine.as_ref(), &engine_name, &schema, &table, &columns).await {
            Ok(items) => {
                utopia_store::column_profiles::upsert(&state.pool, kb_id, ds_id, &items).await?;
                profiled += 1;
            }
            // 一张表画不动（权限、超时、怪类型）不拖垮其余：证据缺一块，
            // 提案提示词里那几列就只有类型没有统计，下一轮重画自愈
            Err(e) => {
                tracing::warn!(%kb_id, source = %ds.name, table = %format!("{schema}.{table}"),
                error = %e, "这张表的列画像没算出来，跳过")
            }
        }
    }
    tracing::info!(%kb_id, source = %ds.name, tables = profiled, total,
        "列画像完成");
    Ok(())
}

/// 一张表：一次采样查询，逐列在内存里统计。采样有界（ROW_CAP），统计不必下推
async fn profile_table(
    engine: &dyn QueryEngine,
    engine_name: &str,
    schema: &str,
    table: &str,
    columns: &[SchemaColumn],
) -> anyhow::Result<Vec<ColumnProfile>> {
    let select_list: Vec<String> = columns
        .iter()
        .map(|c| quote_ident(engine_name, &c.column))
        .collect();
    let sql = format!(
        "SELECT {} FROM {}.{}",
        select_list.join(", "),
        quote_ident(engine_name, schema),
        quote_ident(engine_name, table),
    );
    let result = engine.execute(&sql).await?;
    let sampled = result.rows.len() as i64;

    let mut items = Vec::with_capacity(columns.len());
    for col in columns {
        // 每行取这一列。取不出（缺键）按 null 算：JSON 里没有的键就是没读到值
        let values: Vec<Value> = result
            .rows
            .iter()
            .map(|line| {
                serde_json::from_str::<Value>(line)
                    .ok()
                    .and_then(|row| row.get(&col.column).cloned())
                    .unwrap_or(Value::Null)
            })
            .collect();
        items.push(profile_column(schema, table, col, &values, sampled));
    }
    Ok(items)
}

/// 一列的统计。空表也写一行（sampled_rows = 0）：「画过了、没有行」与
/// 「没画过」是两件事，评审卡片要分得开
fn profile_column(
    schema: &str,
    table: &str,
    col: &SchemaColumn,
    values: &[Value],
    sampled: i64,
) -> ColumnProfile {
    let mut nulls = 0i64;
    // 文本化的 distinct 集合：数值与字符串按各自 JSON 文本区分，够画像用
    let mut distinct: BTreeMap<String, Value> = BTreeMap::new();
    let mut nums: Vec<f64> = Vec::new();
    let mut formats: BTreeMap<&'static str, usize> = BTreeMap::new();
    for v in values {
        if v.is_null() {
            nulls += 1;
            continue;
        }
        distinct.entry(v.to_string()).or_insert_with(|| v.clone());
        if let Some(n) = value_as_f64(v) {
            nums.push(n);
        }
        if let Some(s) = v.as_str() {
            if let Some(f) = detect_date_format(s) {
                *formats.entry(f).or_default() += 1;
            }
        }
    }
    let non_null = sampled - nulls;
    let distinct_ratio = if sampled > 0 {
        distinct.len() as f64 / sampled as f64
    } else {
        0.0
    };
    let null_ratio = if sampled > 0 {
        nulls as f64 / sampled as f64
    } else {
        0.0
    };
    // 采值看基数（distinct 个数），不看比例：两行的列 distinct_ratio=1.0，
    // 但两个码值正是评审要看的。「高基数永不采值」说的是值的个数多，不是比例高
    let distinct_values = if distinct.len() <= ENUM_CAP {
        Value::Array(distinct.values().take(ENUM_CAP).cloned().collect())
    } else {
        json!([])
    };
    // 日期格式取占非空值多数的那个：零星一个像日期的字符串不算格式
    let date_format = formats
        .iter()
        .max_by_key(|(_, n)| *n)
        .filter(|(_, n)| non_null > 0 && **n as f64 / non_null as f64 > 0.5)
        .map(|(f, _)| (*f).to_string());
    let (num_min, num_max) = if nums.is_empty() {
        (None, None)
    } else {
        let min = nums.iter().cloned().fold(f64::INFINITY, f64::min);
        let max = nums.iter().cloned().fold(f64::NEG_INFINITY, f64::max);
        (Some(format_num(min)), Some(format_num(max)))
    };
    ColumnProfile {
        schema_name: schema.into(),
        table_name: table.into(),
        column_name: col.column.clone(),
        sampled_rows: sampled,
        distinct_ratio,
        null_ratio,
        distinct_values,
        date_format,
        num_min,
        num_max,
    }
}

fn value_as_f64(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        // 定点数超出 f64 精度时引擎留成字符串（coerce 的规矩）：范围统计
        // 用近似值就够了，解析不动的（真正的文本）不进 nums
        Value::String(s) => s.parse::<f64>().ok(),
        _ => None,
    }
}

/// 整数不带小数点，浮点留原样：证据卡片上 `0` 比 `0.0` 好读
fn format_num(n: f64) -> String {
    if n.fract() == 0.0 && n.abs() < 1e15 {
        format!("{}", n as i64)
    } else {
        format!("{n}")
    }
}

/// 常见的几种日期写法。顺序要紧：带时间的先判，不然 ISO 时间会被日期档抢走
fn detect_date_format(s: &str) -> Option<&'static str> {
    let s = s.trim();
    let digit = |c: char| c.is_ascii_digit();
    let at = |i: usize| s.as_bytes().get(i).copied().map(char::from);
    let all = |range: std::ops::Range<usize>| {
        s.get(range.clone())
            .is_some_and(|part| part.chars().all(digit) && part.len() == range.len())
    };
    // YYYY-MM-DD（可带 T/空格 + 时间，时区尾巴不管：格式说的是日期部分）
    if s.len() >= 10
        && all(0..4)
        && at(4) == Some('-')
        && all(5..7)
        && at(7) == Some('-')
        && all(8..10)
    {
        return if s.len() > 10 {
            Some("YYYY-MM-DDTHH:MM:SS")
        } else {
            Some("YYYY-MM-DD")
        };
    }
    // YYYY/MM/DD
    if s.len() == 10
        && all(0..4)
        && at(4) == Some('/')
        && all(5..7)
        && at(7) == Some('/')
        && all(8..10)
    {
        return Some("YYYY/MM/DD");
    }
    // MM/DD/YYYY（美式；与 DD/MM 分不开时按美式报，证据卡片给的是样本值）
    if s.len() == 10
        && all(0..2)
        && at(2) == Some('/')
        && all(3..5)
        && at(5) == Some('/')
        && all(6..10)
    {
        return Some("MM/DD/YYYY");
    }
    // YYYYMMDD 紧凑档：八位纯数字，年月日范围像话才算
    if s.len() == 8 && all(0..8) {
        let month: u32 = s[4..6].parse().ok()?;
        let day: u32 = s[6..8].parse().ok()?;
        if (1..=12).contains(&month) && (1..=31).contains(&day) {
            return Some("YYYYMMDD");
        }
    }
    None
}

/// 标识符按方言引起来。名字来自引擎自己的 catalog，仍要防内嵌引号。
/// 关系验证的 join 探测（0076 cut 2）也用它拼 SQL
pub(crate) fn quote_ident(engine: &str, name: &str) -> String {
    if engine == "mysql" {
        format!("`{}`", name.replace('`', "``"))
    } else {
        format!("\"{}\"", name.replace('"', "\"\""))
    }
}

/// 画像写进提示词的一行（跟在列行后面）：`    profile: rows=200 unique nulls=0% values=[…]`。
/// 高基数列没有 values——「值没采」与「没有值」在评审卡片上也分得开
pub fn profile_line(p: &ColumnProfile) -> String {
    let mut parts = vec![format!("rows={}", p.sampled_rows)];
    if p.sampled_rows > 0 {
        if p.distinct_ratio >= UNIQUE_RATIO {
            parts.push("unique".into());
        } else {
            parts.push(format!("distinct={:.0}%", p.distinct_ratio * 100.0));
        }
        if p.null_ratio > 0.0 {
            parts.push(format!("nulls={:.0}%", p.null_ratio * 100.0));
        }
    }
    // 采过值的就摆出来（采值本身已按基数把关：高基数列存的是空数组）。
    // 不再按比例二次过滤：两行的码表 distinct_ratio=1.0，码值恰恰是评审要看的
    if let Some(vals) = p.distinct_values.as_array() {
        if !vals.is_empty() {
            let shown: Vec<String> = vals.iter().map(Value::to_string).collect();
            parts.push(format!("values=[{}]", shown.join(", ")));
        }
    }
    if let Some(f) = &p.date_format {
        parts.push(format!("date={f}"));
    }
    if let (Some(min), Some(max)) = (&p.num_min, &p.num_max) {
        parts.push(format!("range=[{min}, {max}]"));
    }
    format!("    profile: {}\n", parts.join(" "))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn col(name: &str) -> SchemaColumn {
        SchemaColumn {
            schema: "s".into(),
            table: "t".into(),
            column: name.into(),
            data_type: "text".into(),
            comment: None,
            is_primary_key: false,
            references_table: None,
        }
    }

    #[test]
    fn a_unique_column_reads_as_unique_and_keeps_no_enum() {
        let values: Vec<Value> = (0..200).map(|i| json!(format!("id-{i}"))).collect();
        let p = profile_column("s", "t", &col("id"), &values, 200);
        assert_eq!(p.sampled_rows, 200);
        assert!(p.distinct_ratio >= UNIQUE_RATIO);
        assert_eq!(p.distinct_values, json!([]), "高基数列不采值");
        assert_eq!(p.null_ratio, 0.0);
    }

    #[test]
    fn a_low_cardinality_column_keeps_its_enum_and_null_share() {
        let mut values: Vec<Value> = (0..190)
            .map(|i| json!(["paid", "pending", "refunded"][i % 3]))
            .collect();
        values.extend(std::iter::repeat_n(Value::Null, 10));
        let p = profile_column("s", "t", &col("status"), &values, 200);
        assert!((p.null_ratio - 0.05).abs() < 1e-9);
        let vals = p.distinct_values.as_array().unwrap();
        assert_eq!(vals.len(), 3);
        assert!(p.distinct_ratio < UNIQUE_RATIO);
    }

    #[test]
    fn a_numeric_column_reports_its_range() {
        let values: Vec<Value> = vec![json!(3), json!(1.5), json!(9), Value::Null];
        let p = profile_column("s", "t", &col("amount"), &values, 4);
        assert_eq!(p.num_min.as_deref(), Some("1.5"));
        assert_eq!(p.num_max.as_deref(), Some("9"));
    }

    #[test]
    fn date_formats_are_detected_by_the_majority() {
        let values: Vec<Value> = vec![
            json!("2026-01-02"),
            json!("2026-02-03"),
            json!("2026-03-04"),
            json!("not a date"),
        ];
        let p = profile_column("s", "t", &col("d"), &values, 4);
        assert_eq!(p.date_format.as_deref(), Some("YYYY-MM-DD"));
        assert_eq!(
            detect_date_format("2026-01-02T03:04:05Z"),
            Some("YYYY-MM-DDTHH:MM:SS")
        );
        assert_eq!(detect_date_format("20260102"), Some("YYYYMMDD"));
        assert_eq!(detect_date_format("01/02/2026"), Some("MM/DD/YYYY"));
        assert_eq!(detect_date_format("hello"), None);
    }

    #[test]
    fn an_empty_table_still_gets_a_profile_row() {
        let p = profile_column("s", "t", &col("x"), &[], 0);
        assert_eq!(p.sampled_rows, 0);
        assert_eq!(p.distinct_ratio, 0.0);
        assert_eq!(p.null_ratio, 0.0);
    }

    #[test]
    fn identifiers_are_quoted_per_dialect() {
        assert_eq!(quote_ident("postgres", "order"), "\"order\"");
        assert_eq!(quote_ident("mysql", "order"), "`order`");
        assert_eq!(quote_ident("postgres", "a\"b"), "\"a\"\"b\"");
        assert_eq!(quote_ident("mysql", "a`b"), "`a``b`");
    }

    #[test]
    fn the_prompt_line_says_unique_or_enum_never_both() {
        let unique = profile_column(
            "s",
            "t",
            &col("id"),
            &(0..50).map(|i| json!(i)).collect::<Vec<_>>(),
            50,
        );
        let line = profile_line(&unique);
        assert!(line.contains("unique"));
        assert!(!line.contains("values="));
        let enum_col = profile_column("s", "t", &col("s"), &[json!("a"), json!("b")], 2);
        let line = profile_line(&enum_col);
        assert!(line.contains("values=[\"a\", \"b\"]"));
    }
}
