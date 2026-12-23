//! utopia-store: sqlx 仓储、迁移、任务队列。
//! 全部使用运行时查询（非编译期宏），构建无需数据库。

pub mod access;
pub mod accounts;
pub mod agent_reviews;
pub mod alerts;
pub mod alignment_queue;
pub mod audit;
pub mod business_rules;
pub mod competency_questions;
pub mod conversations;
pub mod datasources;
pub mod db;
pub mod domains;
pub mod documents;
pub mod errata;
pub mod execution_gate;
pub mod exploration_runs;
pub mod export;
pub mod extraction_drops;
pub mod governance;
pub mod graph;
pub mod implication_rules;
pub mod jobs;
pub mod kbs;
pub mod locks;
pub mod mappings;
pub mod materialize;
pub mod members;
pub mod memory;
pub mod model_limits;
pub mod name_vectors;
pub mod names;
pub mod ontology;
pub mod pages;
pub mod ontology_regressions;
pub mod palette;
pub mod paths;
pub mod pending;
pub mod phrase_bindings;
pub mod reasoning;
pub mod record_axis;
pub mod resolution;
pub mod retention;
pub mod review;
pub mod review_summary;
pub mod rss_full_content;
pub mod sealing;
pub mod settings;
pub mod signature_vectors;
pub mod snippets;
pub mod sources;
pub mod temporal;
pub mod test_db;
pub mod time_mentions;
pub mod tokens;
pub mod type_bindings;
pub mod vector_index;
pub mod workspaces;
pub mod world_axis;

/// OB MySQL 模式没有数组参数，`col = ANY($n)` 要靠 JSON 数组传进来，这里把切片序列化
/// 成 JSON 数组字符串。
///
/// 配 `col IN (SELECT … FROM JSON_TABLE(CAST(? AS JSON), '$[*]' COLUMNS (v … PATH '$')) _j)`
/// 用：空切片序列化成 `[]`，子查询返回 0 行，与 `= ANY('{}')` 一致；元素类型必须与列
/// 类型一致（`'5'` 不匹配 `[5]`），与 PG 的类型严格性同向。
///
/// **不要配 `MEMBER OF` 用在带索引的列上**：OB 4.3.5.6 把这种条件编译成索引上的
/// `range_cond`，`JSON_MEMBER_OF` 本身不参与求值——主键列上 range 是 `MIN ; MAX`，等于恒真
/// （`WHERE id MEMBER OF (...)` 返回全表，`DELETE`/`UPDATE` 会命中每一行），唯一索引的
/// VARCHAR 列上则恒假。`NOT (col MEMBER OF …)` 走 filter 求值是对的，表达式
/// （`lower(col)`、`JSON_EXTRACT(…)`）上也是对的。带索引的列改用上面那个
/// `IN (SELECT … JSON_TABLE …)` 写法，字符串列用 `JSON_CONTAINS(CAST(? AS JSON), JSON_QUOTE(col))`。
pub fn json_array<T: serde::Serialize>(values: &[T]) -> String {
    serde_json::to_string(values).unwrap_or_else(|_| "[]".to_string())
}

/// `&[Vec<u8>]` 直接序列化是 JSON **数字**数组（`[[237,214,…]]`），跟 BINARY 列无从比较；
/// 这里改成十六进制字符串数组，配 `UNHEX(_j.v)` 用在 `IN (SELECT …)` 里。
pub fn json_hex_array(values: &[Vec<u8>]) -> String {
    let hexes: Vec<String> = values
        .iter()
        .map(|v| v.iter().map(|b| format!("{b:02x}")).collect())
        .collect();
    serde_json::to_string(&hexes).unwrap_or_else(|_| "[]".to_string())
}