//! 集成测试连库的入口（#248）。
//!
//! 每个连库测试都以同一句开头：没有 `UTOPIA_DATABASE_URL` 就跳过而不是失败，
//! 本地随手 `cargo test` 不必先起库。可 CI 上也这么跳，绿色就成了假的：backend job
//! 曾经没有库，24 个 store 集成测试全部静默返回，而有库的 migrations job 只跑了一个。
//!
//! 所以跳过要分场合：设了 `UTOPIA_TEST_REQUIRE_DB` 的地方（CI 的 backend job，
//! 它现在自带 Postgres），没有库就是失败——「本该跑的没跑」得看得见。
//!
//! 这里只给地址，不迁移：绝大多数调用方假定库已经迁好。空库先跑
//! `cargo run -p utopia-store --example migrate`，CI 也是这么做的。

/// 连库测试用的数据库地址。`None` = 这次跳过。
///
/// 设了 `UTOPIA_TEST_REQUIRE_DB` 而没有地址时 panic：这是给 CI 的——那里跳过
/// 等于测试根本没执行，不能显示绿色
pub fn url() -> Option<String> {
    match std::env::var("UTOPIA_DATABASE_URL") {
        Ok(u) if !u.trim().is_empty() => Some(u),
        _ => {
            if std::env::var_os("UTOPIA_TEST_REQUIRE_DB").is_some() {
                panic!(
                    "UTOPIA_TEST_REQUIRE_DB is set but UTOPIA_DATABASE_URL is not:                      this run must not skip database-backed tests"
                );
            }
            eprintln!(
                "跳过：未设 UTOPIA_DATABASE_URL（设 UTOPIA_TEST_REQUIRE_DB=1 让跳过变成失败）"
            );
            None
        }
    }
}

/// OceanBase（MySQL 模式）测试库地址。`None` = 这次跳过。
///
/// 跳过纪律与 [`url`] 完全一致：设了 `UTOPIA_TEST_REQUIRE_DB` 而没有地址时 panic。
/// 迁移期间两套地址并存——`UTOPIA_DATABASE_URL` 指向 PG，`UTOPIA_MYSQL_URL` 指向 OB，
/// 阶段 1 起测试逐步从 PG 切到 OB。
pub fn mysql_url() -> Option<String> {
    match std::env::var("UTOPIA_MYSQL_URL") {
        Ok(u) if !u.trim().is_empty() => Some(u),
        _ => {
            if std::env::var_os("UTOPIA_TEST_REQUIRE_DB").is_some() {
                panic!(
                    "UTOPIA_TEST_REQUIRE_DB is set but UTOPIA_MYSQL_URL is not:                      this run must not skip database-backed tests"
                );
            }
            eprintln!(
                "跳过：未设 UTOPIA_MYSQL_URL（设 UTOPIA_TEST_REQUIRE_DB=1 让跳过变成失败）"
            );
            None
        }
    }
}

/// 测试连库的池：会话状态与生产完全一致（[`crate::db::prepare_session`]）。
///
/// **别再用 `MySqlPool::connect(&url)`**——那会漏掉会话排序规则（`utf8mb4_0900_as_cs`，
/// 少了它与业务列比较就是 1267）、UTC 与 `GROUP_CONCAT` 长度（默认 1024 字节、超长
/// 静默截断）。这些都**没法写在 URL 上**：sqlx 0.8 的排序规则表里没有
/// `utf8mb4_0900_as_cs`，写了直接连不上；OB 的 `default_collation_for_utf8mb4` 也改不动。
/// 测试与生产共用一份会话设置，看到的才是生产真会看到的行为。
pub async fn pool(url: &str) -> Result<sqlx::MySqlPool, sqlx::Error> {
    options().connect(url).await
}

/// 同 [`pool`]，给要自己配连接数 / 超时的调用方：从此起手，别用
/// `MySqlPoolOptions::new()`。
pub fn options() -> sqlx::mysql::MySqlPoolOptions {
    crate::db::options()
}

/// OB 向量列的维度是**建表时写死的**（本项目全是 `VECTOR(1024)`）：写入维度不符直接
/// 报 7600 inconsistent dimension。所以测试里的向量一律从这里造，别手写短向量。
pub const VECTOR_DIMS: usize = 1024;

/// 第 `axis` 维为 1、其余为 0 的 `VECTOR_DIMS` 维向量。不同 axis 两两正交，天然
/// 「互不相似」；要「相似」就在同一个 axis 上改幅度。
pub fn unit_vec(axis: usize) -> Vec<f32> {
    let mut v = vec![0.0_f32; VECTOR_DIMS];
    v[axis] = 1.0;
    v
}

/// 全零向量：只要求「有个向量」时用。
pub fn zero_vec() -> Vec<f32> {
    vec![0.0_f32; VECTOR_DIMS]
}

/// 前 `head.len()` 维取 `head`、其余补零：把短向量测试值垫到列的真实维度。
pub fn padded_vec(head: &[f32]) -> Vec<f32> {
    let mut v = vec![0.0_f32; VECTOR_DIMS];
    v[..head.len()].copy_from_slice(head);
    v
}

/// [`unit_vec`] 的 [`utopia_core::Vector`] 形式（直接绑进向量列的那种）。
pub fn unit_vector(axis: usize) -> utopia_core::Vector {
    utopia_core::Vector::from(unit_vec(axis))
}

/// [`zero_vec`] 的 [`utopia_core::Vector`] 形式。
pub fn zero_vector() -> utopia_core::Vector {
    utopia_core::Vector::from(zero_vec())
}

/// [`padded_vec`] 的 [`utopia_core::Vector`] 形式。
pub fn padded_vector(head: &[f32]) -> utopia_core::Vector {
    utopia_core::Vector::from(padded_vec(head))
}

/// 同 [`unit_vec`]，但给 mock 的嵌入端点回包用（JSON 数组）。
pub fn unit_embedding(axis: usize) -> serde_json::Value {
    padded_embedding(&unit_vec(axis))
}

/// 同 [`padded_vec`]，但给 mock 的嵌入端点回包用（JSON 数组）。
pub fn padded_embedding(head: &[f32]) -> serde_json::Value {
    serde_json::Value::Array(
        padded_vec(head)
            .into_iter()
            .map(serde_json::Value::from)
            .collect(),
    )
}

/// OB 没有 `to_jsonb(row)` / `jsonb_agg(row ORDER BY ...)`：按 information_schema
/// 里的列现拼 `JSON_OBJECT`，PG 那套「整行快照」在 OB 上这么等价。
///
/// - uuid / 二进制列取 `HEX(...)`——JSON 里放不进裸字节；
/// - 向量列 OB 既进不了 `JSON_OBJECT`（3141 Invalid JSON text）也不能 `HEX`
///   （5083 Invalid data type），只留「有没有值」的布尔位：快照比的是整行有没有变，
///   向量内容另有专门的断言；
/// - 列名从库里取，表加列时快照自动跟上，不必手抄列清单。
///
/// 返回带 `?` 占位符的 SQL，参数由调用方自己绑（各测试的过滤条件不一样）。
/// 取回来是 `Vec<sqlx::types::Json<serde_json::Value>>`，用 [`json_array`] 拼成数组；
/// 顺序由外层 `ORDER BY` 保证——OB 的 `JSON_ARRAYAGG` 不保证元素顺序，别用它聚。
pub async fn rows_json_sql(
    pool: &sqlx::MySqlPool,
    table: &str,
    where_sql: &str,
    order_by: &str,
) -> Result<String, sqlx::Error> {
    let columns: Vec<(String, String)> = sqlx::query_as(
        "SELECT column_name, data_type FROM information_schema.columns
          WHERE table_schema = DATABASE() AND table_name = ? ORDER BY ordinal_position",
    )
    .bind(table)
    .fetch_all(pool)
    .await?;
    let fields: Vec<String> = columns
        .iter()
        .map(|(name, data_type)| {
            let binary = matches!(
                data_type.to_ascii_lowercase().as_str(),
                "binary" | "varbinary" | "blob" | "tinyblob" | "mediumblob" | "longblob"
            );
            let expr = if binary {
                format!("HEX(`{name}`)")
            } else if data_type.to_ascii_lowercase().starts_with("vector") {
                format!("`{name}` IS NOT NULL")
            } else {
                format!("`{name}`")
            };
            format!("'{name}', {expr}")
        })
        .collect();
    Ok(format!(
        "SELECT JSON_OBJECT({}) FROM `{table}` WHERE {where_sql} ORDER BY {order_by}",
        fields.join(", ")
    ))
}

/// 把 [`rows_json_sql`] 取回的行拼成 JSON 数组（PG 那边是 `jsonb_agg`）。
pub fn json_array(rows: Vec<sqlx::types::Json<serde_json::Value>>) -> serde_json::Value {
    serde_json::Value::Array(rows.into_iter().map(|row| row.0).collect())
}

/// 同 [`json_array`]，但按整行 JSON 文本排序——PG 那边是
/// `jsonb_agg(to_jsonb(t) ORDER BY to_jsonb(t)::text)`：整表快照要的是「与插入顺序无关」
/// 的稳定顺序，按行文本排最省事。
pub fn sorted_json_array(
    mut rows: Vec<sqlx::types::Json<serde_json::Value>>,
) -> serde_json::Value {
    rows.sort_by_key(|row| row.0.to_string());
    json_array(rows)
}