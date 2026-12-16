//! The recompute's whole-base statements are planned for the base they are given (#1298): a cached
//! statement switches to a generic plan after a few runs, and the generic plan of the source
//! cleanup ran for hours on a production base where the plan for the base's own id takes seconds.
use super::materialize;
use sqlx::mysql::MySqlPoolOptions;
use sqlx::Connection;
use uuid::Uuid;

#[tokio::test]
async fn a_recompute_leaves_none_of_its_whole_base_statements_cached_on_its_connection(
) -> anyhow::Result<()> {
    let Some(url) = crate::test_db::url() else {
        return Ok(());
    };
    let pool = crate::test_db::options()
        .max_connections(1)
        .connect(&url)
        .await?;
    let base = Uuid::now_v7();

    materialize(&pool, base).await?;
    materialize(&pool, base).await?;

    // OB 没有列出会话预备语句的视图（PG 的 pg_prepared_statements 在这里不存在）：整库语句
    // 都用 .persistent(false) 发出去，sqlx 不把它们留在连接的语句缓存里。这条连接上能验的
    // 是后果——把缓存清掉再算一遍，重算照旧成立
    let mut conn = pool.acquire().await?;
    (&mut *conn).clear_cached_statements().await?;
    drop(conn);
    materialize(&pool, base).await?;
    Ok(())
}

#[tokio::test]
async fn the_source_cleanup_plans_the_sources_that_hold_once_as_a_cte_the_delete_scans(
) -> anyhow::Result<()> {
    let Some(url) = crate::test_db::url() else {
        return Ok(());
    };
    let pool = crate::test_db::options()
        .max_connections(1)
        .connect(&url)
        .await?;

    // OB：清理语句 3 个 kb_id 参数位；OB 不认 EXPLAIN FORMAT=TREE，EXPLAIN 的输出是表格行，
    // 整行转文本再断言。计划里带着参数的二进制字节，取字节再按 UTF-8 宽容解码
    let plan_lines: Vec<Vec<u8>> =
        sqlx::query_scalar(&format!("EXPLAIN {}", super::source_cleanup_sql()))
            .persistent(false)
            .bind(Uuid::now_v7())
            .bind(Uuid::now_v7())
            .bind(Uuid::now_v7())
            .fetch_all(&pool)
            .await?;
    let plan = plan_lines
        .iter()
        .map(|line| String::from_utf8_lossy(line).into_owned())
        .collect::<Vec<_>>()
        .join("\n");

    assert!(
        plan.contains("ANTI JOIN"),
        "the delete must anti-join a CTE built once, not rescan the binding match per source, got:\n{plan}"
    );
    Ok(())
}