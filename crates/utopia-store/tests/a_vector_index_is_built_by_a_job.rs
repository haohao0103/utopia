//! 索引由任务建（0035）：写入一侧只负责「排一条」，且排一次就够。
//!
//! - 第一次写下某个维度：排上一条 `build_vector_index`
//! - 再写：不再排（队列里已经有一条）
//! - 建好之后再写：什么都不排（进程里记住了）
//! - 超过 HNSW 上限的维度：不排，也建不了——这种失败不该重试
//!
//! 建索引本身与查询的一致性在 `the_nearest_chunk_is_found_however_it_is_reached` 里。

use sqlx::MySqlPool;
use utopia_store::vector_index::{self, Target, JOB_KIND, MAX_DIMS};

/// 这个测试独占的维度
const DIMS: usize = 9;

async fn queued(pool: &MySqlPool, dims: usize) -> anyhow::Result<i64> {
    Ok(sqlx::query_scalar(
        "SELECT count(*) FROM jobs WHERE kind = ? AND payload = CAST(? AS JSON) AND status = 'queued'",
    )
    .bind(JOB_KIND)
    .bind(serde_json::json!({ "table": "chunks", "dims": dims }))
    .fetch_one(pool)
    .await?)
}

/// OB 一列只容一条向量索引，本文件三个测试都动 `chunks.embedding`，并行跑会互删
/// 对方刚建好的那条。测试之间排队（各测试内部的并发仍按原样跑）
fn serial() -> &'static tokio::sync::Mutex<()> {
    static LOCK: std::sync::OnceLock<tokio::sync::Mutex<()>> = std::sync::OnceLock::new();
    LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

#[tokio::test]
async fn dropping_an_index_waits_for_a_build() -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let _serial = serial().lock().await;
    let pool = utopia_store::test_db::pool(&url).await?;
    // OB 没有 pg_try_advisory_lock：build/drop 的互斥是进程内 build_lock
    // （跨进程由「先查再建 + 容忍已建」兜底，见 vector_index 模块注释）。
    // 测试抱住同一把锁模拟一次进行中的建索引：DROP 必须在 100ms 内回不来
    let guard = vector_index::build_mutex().lock().await;
    let blocked = tokio::time::timeout(
        std::time::Duration::from_millis(100),
        vector_index::drop(&pool, Target::Chunks, 17),
    )
    .await
    .is_err();
    drop(guard);
    assert!(blocked, "DROP must wait for an in-progress index build");
    vector_index::drop(&pool, Target::Chunks, 17).await?;
    Ok(())
}

#[tokio::test]
async fn the_first_write_of_a_dimension_queues_one_build() -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let _serial = serial().lock().await;
    let pool = utopia_store::test_db::pool(&url).await?;
    // 上一次跑留下的都清掉，从「什么都没有」开始
    vector_index::drop(&pool, Target::Chunks, DIMS).await?;
    sqlx::query("DELETE FROM jobs WHERE kind = ? AND (CAST(JSON_UNQUOTE(JSON_EXTRACT(payload, '$.dims')) AS CHAR) COLLATE utf8mb4_0900_as_cs) = ?")
        .bind(JOB_KIND)
        .bind(DIMS.to_string())
        .execute(&pool)
        .await?;

    let run = async {
        let first = vector_index::request(&pool, Target::Chunks, DIMS).await?;
        assert!(first.is_some(), "第一次写下 9 维：排上一条");
        assert_eq!(queued(&pool, DIMS).await?, 1);
        let second = vector_index::request(&pool, Target::Chunks, DIMS).await?;
        assert_eq!(second, None, "队列里已经有一条，不再排");
        assert_eq!(queued(&pool, DIMS).await?, 1);

        let built = vector_index::build(&pool, Target::Chunks, DIMS).await?;
        assert!(built.created);
        assert_eq!(
            vector_index::status(&pool, Target::Chunks, DIMS).await?,
            Some(true)
        );
        // 任务跑完那条会被标 done；这里模拟一下，好让下一问只靠「进程里记住了」
        sqlx::query("UPDATE jobs SET status = 'done' WHERE kind = ? AND (CAST(JSON_UNQUOTE(JSON_EXTRACT(payload, '$.dims')) AS CHAR) COLLATE utf8mb4_0900_as_cs) = ?")
            .bind(JOB_KIND)
            .bind(DIMS.to_string())
            .execute(&pool)
            .await?;
        let third = vector_index::request(&pool, Target::Chunks, DIMS).await?;
        assert_eq!(third, None, "建好了：什么都不排");
        assert_eq!(queued(&pool, DIMS).await?, 0);

        // 超过上限的维度
        let too_wide = MAX_DIMS + 1;
        assert_eq!(
            vector_index::request(&pool, Target::Chunks, too_wide).await?,
            None,
            "建不了的不排"
        );
        assert_eq!(queued(&pool, too_wide).await?, 0);
        let err = vector_index::build(&pool, Target::Chunks, too_wide)
            .await
            .expect_err("HNSW on vector holds up to 2000 dims");
        assert!(
            matches!(err, utopia_core::AppError::Validation(_)),
            "是 Validation，分发层据此判 Terminal：{err:?}"
        );
        Ok::<_, anyhow::Error>(())
    }
    .await;

    let _ = vector_index::drop(&pool, Target::Chunks, DIMS).await;
    sqlx::query("DELETE FROM jobs WHERE kind = ? AND (CAST(JSON_UNQUOTE(JSON_EXTRACT(payload, '$.dims')) AS CHAR) COLLATE utf8mb4_0900_as_cs) = ?")
        .bind(JOB_KIND)
        .bind(DIMS.to_string())
        .execute(&pool)
        .await?;
    run
}

/// 两个维度同时建，旁边还有事务在碰 `chunks`。
///
/// OB 一列只容一条向量索引（`CREATE VECTOR INDEX` 第二条报 1235），所以两个维度
/// 的任务不是「各建一条」，而是**先到的那条建、后到的那条复用**——两条都不能报错，
/// 也不能把对方的 DDL 撞死。`build` 里的进程内互斥让后到的那条等前一条建完再看，
/// 相邻事务（摄取还在往 `chunks` 写）照旧并发。连做八轮
#[tokio::test]
async fn two_dimensions_built_at_once_take_turns() -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let _serial = serial().lock().await;
    let pool = utopia_store::test_db::pool(&url).await?;
    // 这个测试独占的两个维度
    const A: usize = 11;
    const B: usize = 13;
    let mut outcome = Ok(());
    for round in 0..8 {
        for dims in [A, B] {
            vector_index::drop(&pool, Target::Chunks, dims).await?;
        }
        // 摄取还在往 chunks 写：建索引的 DDL 要跟这些事务共处
        let writer = async {
            for _ in 0..20 {
                let mut tx = pool.begin().await?;
                sqlx::query("SELECT count(*) FROM chunks")
                    .execute(&mut *tx)
                    .await?;
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                tx.commit().await?;
            }
            Ok::<_, anyhow::Error>(())
        };
        let (a, b, w) = tokio::join!(
            vector_index::build(&pool, Target::Chunks, A),
            vector_index::build(&pool, Target::Chunks, B),
            writer
        );
        w?;
        match (a, b) {
            (Ok(a), Ok(b)) => {
                assert!(
                    a.created || b.created,
                    "第 {round} 轮至少要建成一条：{a:?} {b:?}"
                );
                // 同一列只有一条索引，另一个维度的构建要认出来并复用
                assert_eq!(
                    vector_index::status(&pool, Target::Chunks, A).await?,
                    Some(true),
                    "第 {round} 轮建完索引在列上可见"
                );
            }
            (a, b) => {
                outcome = Err(anyhow::anyhow!("第 {round} 轮：{a:?} / {b:?}"));
                break;
            }
        }
    }
    for dims in [A, B] {
        let _ = vector_index::drop(&pool, Target::Chunks, dims).await;
    }
    outcome
}