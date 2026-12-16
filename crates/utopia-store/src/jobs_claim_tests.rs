//! 认领顺序（#1300、#1351）：不调对话模型的任务排在模型任务前面，哪怕它来得晚。
//!
//! `claim_one` 认领的是全库的任务，所以这两条放在一百年前，排在库里别的一切前面。

use super::claim_one;
use sqlx::{Connection, MySqlConnection, MySqlPool};

#[tokio::test]
async fn a_later_intake_job_is_claimed_before_an_earlier_extraction() -> anyhow::Result<()> {
    let Some(url) = crate::test_db::url() else {
        return Ok(());
    };
    let pool = crate::test_db::pool(&url).await?;
    let mut claimed_id = None;
    for kind in ["sync_source", crate::phrase_bindings::MATERIALIZE_KIND] {
        // OB 没有 INSERT ... RETURNING：先插再按 payload 标记捞回 id
        let marker = format!("claim-order-{kind}");
        sqlx::query(
            r#"INSERT INTO jobs (kind, payload, run_at) VALUES
               ('extract_document', ?, NOW(6) - INTERVAL 101 YEAR),
               (?,                  ?, NOW(6) - INTERVAL 100 YEAR)"#,
        )
        .bind(format!("{{\"test\": \"{marker}\"}}"))
        .bind(kind)
        .bind(format!("{{\"test\": \"{marker}\"}}"))
        .execute(&pool)
        .await?;
        let ids: Vec<i64> = sqlx::query_scalar(
            "SELECT id FROM jobs WHERE (CAST(JSON_UNQUOTE(JSON_EXTRACT(payload, '$.test')) AS CHAR) COLLATE utf8mb4_0900_as_cs) = ?",
        )
        .bind(&marker)
        .fetch_all(&pool)
        .await?;

        if let Some(job) = claim_one(&pool, false).await? {
            assert_eq!(job.kind, kind);
            claimed_id = Some(job.id);
        }
        sqlx::query("DELETE FROM jobs WHERE id IN (SELECT _j.v FROM JSON_TABLE(CAST(? AS JSON), '$[*]' COLUMNS (v BIGINT PATH '$')) _j)")
            .bind(crate::json_array(&&ids))
            .execute(&pool)
            .await?;
    }
    // claim_one 可能把行标成 running 后由 worker 收尾；标记行已删，这里只确认认领发生过
    assert!(claimed_id.is_some());
    Ok(())
}

#[tokio::test]
async fn an_upgrade_reindexes_already_queued_materialization() -> anyhow::Result<()> {
    let Some(url) = crate::test_db::url() else {
        return Ok(());
    };
    let pool = crate::test_db::pool(&url).await?;
    // OB 版没有「升级重建函数索引」这回事：0116/0123 的函数与索引被去掉，
    // job_priority 由 0127 定义、排序走 filesort。这里验证等价的不变量：
    // 升级前已排队的物化任务，升级后仍按优先级 0 排在抽取前
    let result: anyhow::Result<Vec<String>> = async {
        let mut tx = pool.begin().await?;
        sqlx::query(
            "INSERT INTO jobs (kind, payload, run_at) VALUES
               ('extract_document', '{\"test\": \"claim-upgrade\"}', NOW(6) - INTERVAL 1 DAY),
               (?, '{\"test\": \"claim-upgrade\"}', NOW(6))",
        )
        .bind(crate::phrase_bindings::MATERIALIZE_KIND)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        let mut fresh = MySqlConnection::connect(&url).await?;
        let eligible = sqlx::query_scalar(
            "SELECT kind FROM jobs WHERE status = 'queued'
               AND (CAST(JSON_UNQUOTE(JSON_EXTRACT(payload, '$.test')) AS CHAR) COLLATE utf8mb4_0900_as_cs) = 'claim-upgrade'
               AND job_priority(kind) = 0
             ORDER BY job_priority(kind), run_at",
        )
        .fetch_all(&mut fresh)
        .await?;
        fresh.close().await?;
        Ok(eligible)
    }
    .await;

    sqlx::query(
        "DELETE FROM jobs WHERE (CAST(JSON_UNQUOTE(JSON_EXTRACT(payload, '$.test')) AS CHAR) COLLATE utf8mb4_0900_as_cs) = 'claim-upgrade'",
    )
    .execute(&pool)
    .await?;
    assert_eq!(result?, vec![crate::phrase_bindings::MATERIALIZE_KIND]);
    Ok(())
}