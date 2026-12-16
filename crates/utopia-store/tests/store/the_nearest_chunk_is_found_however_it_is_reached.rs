//! 向量召回的答案不随计划变（0035 / #512），打在真库上。
//!
//! 索引对使用者是看不见的：契约是召回和记录轴。所以这里每一问都问两遍——
//! 没有索引时一遍，`vector_index::build` 之后再一遍——两遍必须一致。走不走索引
//! 由规划器定，这个测试不假装能替它选；它钉的是**答案**，改了答案就红，只改计划就静。
//!
//! OB 的向量列定维（`embedding VECTOR(1024)`），所以这里用列的真实维度；「另一种
//! 维度的分块并存」在定维列上不存在，查询侧靠 [`vector_index::same_dims`] 挡住别的
//! 维度请求（回空，不报错）。
//!
//! 五个问题各自会以不同的方式坏：
//! - 最近的那一条要回来（表达式索引与 `ORDER BY` 写得不一样，索引就悄悄不生效）
//! - 大库旁边的小库 `LIMIT 10` 要回满（HNSW 后置过滤会把小库回成零行）
//! - 不串库（租户，不是性能）
//! - 顶掉的分块不是命中
//! - 带时刻的检索看到的是当时活着的（0019 对着索引再说一遍）

use utopia_core::Vector;
use sqlx::MySqlPool;
use utopia_store::vector_index::{self, Target};
use uuid::Uuid;

/// 列的真实维度（`chunks.embedding VECTOR(1024)`）
const DIMS: usize = 1024;
const CROWD: usize = 2000;

fn t(s: &str) -> chrono::DateTime<chrono::Utc> {
    s.parse().unwrap()
}

/// 可复现的伪随机向量：同一粒种子同一批向量，失败了能重放
fn lcg(seed: &mut u64) -> f32 {
    *seed = seed
        .wrapping_mul(6364136223846793005)
        .wrapping_add(1442695040888963407);
    ((*seed >> 33) as f32 / (1u64 << 31) as f32) - 0.5
}

/// 一粒种子的定维向量
fn vec_of(seed: u64) -> Vec<f32> {
    let mut s = seed;
    (0..DIMS).map(|_| lcg(&mut s)).collect()
}

struct Fixture {
    org: Uuid,
    big: Uuid,
    small: Uuid,
    /// 大库里与查询向量重合的那一条
    planted: Uuid,
    /// 与查询重合但五月被顶掉的
    superseded: Uuid,
    /// 小库里唯一的一条
    only: Uuid,
}

async fn seed(pool: &MySqlPool) -> anyhow::Result<Fixture> {
    let (org, ws, big, small) = (
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
    );
    let (doc_big, doc_small) = (Uuid::now_v7(), Uuid::now_v7());
    let (planted, superseded, only) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
    let tag = Uuid::now_v7();

    sqlx::query("INSERT INTO organizations (id, name) VALUES (?, 'plan-test')")
        .bind(org)
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO workspaces (id, org_id, name) VALUES (?, ?, 'plan-test')")
        .bind(ws)
        .bind(org)
        .execute(pool)
        .await?;
    for (kb, name, doc) in [(big, "big", doc_big), (small, "small", doc_small)] {
        sqlx::query("INSERT INTO knowledge_bases (id, workspace_id, name) VALUES (?, ?, ?)")
            .bind(kb)
            .bind(ws)
            .bind(name)
            .execute(pool)
            .await?;
        sqlx::query(
            "INSERT INTO documents (id, kb_id, filename, sha256, status, created_at)
             VALUES (?, ?, ?, ?, 'ready', ?)",
        )
        .bind(doc)
        .bind(kb)
        .bind(format!("{name}.md"))
        .bind(format!("sha-{tag}-{name}"))
        .bind(t("2026-02-01T00:00:00Z"))
        .execute(pool)
        .await?;
    }

    let mut tx = pool.begin().await?;
    for i in 0..CROWD {
        let v = vec_of(0x5eed_u64.wrapping_add(i as u64));
        sqlx::query(
            "INSERT INTO chunks (id, kb_id, document_id, seq, text, embedding, created_at)
             VALUES (?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(Uuid::now_v7())
        .bind(big)
        .bind(doc_big)
        .bind(i as i32)
        .bind(format!("crowd {i}"))
        .bind(Vector::from(v))
        .bind(t("2026-02-01T00:00:00Z"))
        .execute(&mut *tx)
        .await?;
    }
    // 与查询重合的一条：活着的、五月被顶掉的各一
    for (id, seq, text, superseded_at) in [
        (planted, CROWD as i32, "the planted one", None),
        (
            superseded,
            CROWD as i32 + 1,
            "the one a reparse displaced",
            Some("2026-05-01T00:00:00Z"),
        ),
    ] {
        sqlx::query(
            "INSERT INTO chunks (id, kb_id, document_id, seq, text, embedding, created_at,
                                 superseded_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(id)
        .bind(big)
        .bind(doc_big)
        .bind(seq)
        .bind(text)
        .bind(Vector::from(query()))
        .bind(t("2026-02-01T00:00:00Z"))
        .bind(superseded_at.map(t))
        .execute(&mut *tx)
        .await?;
    }
    // 小库：一条，离查询不近不远
    sqlx::query(
        "INSERT INTO chunks (id, kb_id, document_id, seq, text, embedding, created_at)
         VALUES (?, ?, ?, 0, 'the only one', ?, ?)",
    )
    .bind(only)
    .bind(small)
    .bind(doc_small)
    .bind(Vector::from(vec_of(0x0f1e)))
    .bind(t("2026-02-01T00:00:00Z"))
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;

    Ok(Fixture {
        org,
        big,
        small,
        planted,
        superseded,
        only,
    })
}

fn query() -> Vec<f32> {
    vec_of(0xbeef)
}

/// 五个问题的答案，一次问完；两种计划下各取一份来比
#[derive(Debug, PartialEq)]
struct Answers {
    nearest_in_big: Option<Uuid>,
    small_limit_10: Vec<Uuid>,
    big_top_10_has_superseded: bool,
    as_of_march_first: Option<Uuid>,
}

async fn ask(pool: &MySqlPool, f: &Fixture) -> anyhow::Result<Answers> {
    use utopia_store::documents::vector_search;
    let big_now = vector_search(pool, f.big, &query(), 10, None, None).await?;
    let small_now = vector_search(pool, f.small, &query(), 10, None, None).await?;
    let big_then = vector_search(
        pool,
        f.big,
        &query(),
        10,
        Some(t("2026-03-01T00:00:00Z")),
        None,
    )
    .await?;
    Ok(Answers {
        nearest_in_big: big_now.first().copied(),
        small_limit_10: small_now,
        big_top_10_has_superseded: big_now.contains(&f.superseded),
        as_of_march_first: big_then.first().copied(),
    })
}

#[tokio::test]
async fn the_answers_agree_with_and_without_the_index() -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = utopia_store::test_db::pool(&url).await?;
    let f = seed(&pool).await?;

    let run = async {
        // ---- 一、没有索引：精确路径给出的答案
        vector_index::drop(&pool, Target::Chunks, DIMS).await?;
        assert_eq!(
            vector_index::status(&pool, Target::Chunks, DIMS).await?,
            None
        );
        let exact = ask(&pool, &f).await?;
        assert_eq!(exact.nearest_in_big, Some(f.planted), "重合的那一条最近");
        assert_eq!(
            exact.small_limit_10,
            vec![f.only],
            "小库只有一条，LIMIT 10 就回这一条——不多不少，也不串大库"
        );
        assert!(!exact.big_top_10_has_superseded, "顶掉的不是命中");
        // 三月一日：顶掉的那条还活着，它与查询重合——两条向量一样，距离并列，由 id 定。
        // 不定的话精确路径和 HNSW 各排各的，下面「索引改了答案」就会时红时绿（#652）
        assert_eq!(
            exact.as_of_march_first,
            Some(f.planted.min(f.superseded)),
            "距离并列由 id 定"
        );
        let then = utopia_store::documents::vector_search(
            &pool,
            f.big,
            &query(),
            2,
            Some(t("2026-03-01T00:00:00Z")),
            None,
        )
        .await?;
        assert!(
            then.contains(&f.superseded),
            "三月一日它还活着，带时刻的检索该看见它"
        );

        // ---- 二、建索引：任务本体，事务外，两次幂等
        let built = vector_index::build(&pool, Target::Chunks, DIMS).await?;
        assert!(built.created, "第一次建");
        assert_eq!(built.name, "chunks_embedding_hnsw_1024");
        assert_eq!(
            vector_index::status(&pool, Target::Chunks, DIMS).await?,
            Some(true)
        );
        let again = vector_index::build(&pool, Target::Chunks, DIMS).await?;
        assert!(!again.created, "第二次是空操作");

        // ---- 三、有索引：同样五问，答案必须一样
        let indexed = ask(&pool, &f).await?;
        assert_eq!(indexed, exact, "索引改了答案");
        Ok::<_, anyhow::Error>(())
    }
    .await;

    let _ = vector_index::drop(&pool, Target::Chunks, DIMS).await;
    sqlx::query("DELETE FROM knowledge_bases WHERE id IN (SELECT UUID_TO_BIN(_j.v) FROM JSON_TABLE(CAST(? AS JSON), '$[*]' COLUMNS (v VARCHAR(36) PATH '$')) _j)")
        .bind(utopia_store::json_array(&vec![f.big, f.small]))
        .execute(&pool)
        .await?;
    sqlx::query("DELETE FROM organizations WHERE id = ?")
        .bind(f.org)
        .execute(&pool)
        .await?;
    run
}