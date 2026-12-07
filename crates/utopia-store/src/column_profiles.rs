//! 列画像（0076 决定 2）：SQL 算出来的证据，不是模型说的。
//!
//! 每列一行：采样行数、distinct 比例（≥95% 读作唯一）、空值比例、低基数枚举值
//! （至多 20 个，高基数列永不采值）、日期格式、数值范围。它喂探索的提案提示词，
//! 也上评审卡片——模型判断，SQL 计数。
//!
//! 比例列是 NUMERIC(6,4)：sqlx 没有 decimal 编解码，写入按 float8 收再转
//! numeric，读出转回 float8。四位小数对「≥95% 判唯一」绰绰有余。

use serde_json::Value;
use sqlx::PgPool;
use utopia_core::AppResult;
use uuid::Uuid;

/// 一列的画像。表身份（kb / 源 / schema / 表）在写入时给，行里只带列自己
#[derive(Debug, Clone)]
pub struct ColumnProfile {
    pub schema_name: String,
    pub table_name: String,
    pub column_name: String,
    pub sampled_rows: i64,
    pub distinct_ratio: f64,
    pub null_ratio: f64,
    /// 低基数列的枚举值（≤20）；高基数列是空数组
    pub distinct_values: Value,
    pub date_format: Option<String>,
    pub num_min: Option<String>,
    pub num_max: Option<String>,
}

/// 写一批画像：同列重画是覆盖（数据变了，证据跟着变）
pub async fn upsert(
    pool: &PgPool,
    kb_id: Uuid,
    data_source_id: Uuid,
    items: &[ColumnProfile],
) -> AppResult<()> {
    for it in items {
        sqlx::query(
            "INSERT INTO column_profiles
                 (kb_id, data_source_id, schema_name, table_name, column_name,
                  sampled_rows, distinct_ratio, null_ratio, distinct_values,
                  date_format, num_min, num_max, profiled_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7::float8::numeric, $8::float8::numeric,
                     $9, $10, $11, $12, now())
             ON CONFLICT (kb_id, data_source_id, schema_name, table_name, column_name)
             DO UPDATE SET sampled_rows = EXCLUDED.sampled_rows,
                           distinct_ratio = EXCLUDED.distinct_ratio,
                           null_ratio = EXCLUDED.null_ratio,
                           distinct_values = EXCLUDED.distinct_values,
                           date_format = EXCLUDED.date_format,
                           num_min = EXCLUDED.num_min, num_max = EXCLUDED.num_max,
                           profiled_at = now()",
        )
        .bind(kb_id)
        .bind(data_source_id)
        .bind(&it.schema_name)
        .bind(&it.table_name)
        .bind(&it.column_name)
        .bind(it.sampled_rows)
        .bind(it.distinct_ratio)
        .bind(it.null_ratio)
        .bind(&it.distinct_values)
        .bind(&it.date_format)
        .bind(&it.num_min)
        .bind(&it.num_max)
        .execute(pool)
        .await?;
    }
    Ok(())
}

/// 一个源的全部画像，按表、列序排。探索的提示词与评审卡片读它
pub async fn for_source(
    pool: &PgPool,
    kb_id: Uuid,
    data_source_id: Uuid,
) -> AppResult<Vec<ColumnProfile>> {
    type Row = (
        String,
        String,
        String,
        i64,
        f64,
        f64,
        Value,
        Option<String>,
        Option<String>,
        Option<String>,
    );
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT schema_name, table_name, column_name, sampled_rows,
                distinct_ratio::float8, null_ratio::float8, distinct_values,
                date_format, num_min, num_max
           FROM column_profiles
          WHERE kb_id = $1 AND data_source_id = $2
          ORDER BY schema_name, table_name, column_name",
    )
    .bind(kb_id)
    .bind(data_source_id)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(
            |(
                schema_name,
                table_name,
                column_name,
                sampled_rows,
                distinct_ratio,
                null_ratio,
                distinct_values,
                date_format,
                num_min,
                num_max,
            )| ColumnProfile {
                schema_name,
                table_name,
                column_name,
                sampled_rows,
                distinct_ratio,
                null_ratio,
                distinct_values,
                date_format,
                num_min,
                num_max,
            },
        )
        .collect())
}
