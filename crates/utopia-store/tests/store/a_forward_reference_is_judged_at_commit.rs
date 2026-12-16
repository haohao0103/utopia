//! 同表自指：判在提交边界的那个不变量，在 OB 上的落点（0070 §1b）。
//!
//! `facts.supersedes`、`facts.from_statement_id`、`relation_types.inverse_of`、
//! `relation_types.sub_property_of` 都指着同表的行。PG 那边靠
//! `(kb_id, ref)` 复合外键把「存在且同库」并成一条约束，再加
//! `DEFERRABLE INITIALLY DEFERRED` 让它在提交时重估——于是恢复/批量装载里
//! 「引用行在前、目标行在后」是合法的，跨库的到提交才被拦。
//!
//! OB 上这三样都没有，而且缺得互相关联：
//!   * 建不了自引用的复合外键（1215），只剩单列外键管「目标在不在」；
//!   * 没有 DEFERRABLE，判断时机由引擎定；
//!   * 这两张表**必须**挂 AFTER 行触发器——0140/0141 的影子索引就是靠它维护的，
//!     而影子索引是绕 1442 的唯一办法（temporal.rs 那三条
//!     `INSERT INTO facts .. SELECT .. FROM facts` 作废链靠它才活）。
//!
//! 第三条决定了前两条的落点：**表上一旦有行触发器，OB 就把外键从语句末改成
//! 逐行即时**（探针隔离验证：同一张表、同样的 CASCADE/SET NULL，有没有 AFTER
//! 触发器是唯一变量；普通表上前向引用是放行的）。所以在 OB 上「先引用、后目标」
//! 当场就被外键挡下，同库也一样。
//!
//! 这不是放宽，而是把墙从提交边界挪到了语句边界：越库引用一个也进不来。本文件
//! 把这条边界钉死，每种写入形状都验两遍——
//!   - 前向顺序（引用行在前）：语句级就报，同库跨库都一样；
//!   - 目标行在前：同库合法落库，别库被 `kbguard_*` 守卫（读影子索引）以 45000 拒。
//!
//! 装载侧的对应形状（`SET FOREIGN_KEY_CHECKS = 0` + 摘掉守卫造存量坏行）不在这里，
//! 那是导出预检与 `exported_references_never_cross_a_kb` 的地盘。

use sqlx::{Acquire, MySqlPool};
use uuid::Uuid;

struct Fixture {
    org: Uuid,
    a: Uuid,
    b: Uuid,
    ent_a: Uuid,
    ent_b: Uuid,
}

/// 两个库各一件最小零件：实体——supersedes 的合法写法也要它们
async fn seed(pool: &MySqlPool) -> anyhow::Result<Fixture> {
    let (org, ws, a, b) = (
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
    );
    sqlx::query("INSERT INTO organizations (id, name) VALUES (?, 'fwdref-test')")
        .bind(org)
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO workspaces (id, org_id, name) VALUES (?, ?, 'fwdref-test')")
        .bind(ws)
        .bind(org)
        .execute(pool)
        .await?;
    for kb in [a, b] {
        sqlx::query(
            "INSERT INTO knowledge_bases (id, workspace_id, name) VALUES (?, ?, 'fwdref-test')",
        )
        .bind(kb)
        .bind(ws)
        .execute(pool)
        .await?;
    }
    let (ent_a, ent_b) = (Uuid::now_v7(), Uuid::now_v7());
    for (id, kb) in [(ent_a, a), (ent_b, b)] {
        sqlx::query("INSERT INTO entities (id, kb_id, canonical_name) VALUES (?, ?, 'e')")
            .bind(id)
            .bind(kb)
            .execute(pool)
            .await?;
    }
    Ok(Fixture {
        org,
        a,
        b,
        ent_a,
        ent_b,
    })
}

async fn cleanup(pool: &MySqlPool, f: &Fixture) -> anyhow::Result<()> {
    for kb in [f.a, f.b] {
        sqlx::query("DELETE FROM knowledge_bases WHERE id = ?")
            .bind(kb)
            .execute(pool)
            .await?;
    }
    sqlx::query("DELETE FROM organizations WHERE id = ?")
        .bind(f.org)
        .execute(pool)
        .await?;
    Ok(())
}

/// 多行 INSERT：引用行在前、目标行在后在 OB 上当场被外键挡下（facts 上有 0140 的
/// AFTER 行触发器，外键逐行即时）；目标行在前才是能落库的形状——同库放行，
/// 别库被守卫拒
#[tokio::test]
async fn a_multi_row_insert_is_judged_at_commit() -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = utopia_store::test_db::pool(&url).await?;
    utopia_store::db::migrate_mysql(&pool).await?;
    let f = seed(&pool).await?;

    // 前向顺序，同库：PG 那边靠递延约束放行，OB 上目标还没落就被外键挡下
    let (newer, older) = (Uuid::now_v7(), Uuid::now_v7());
    let r = sqlx::query(
        "INSERT INTO facts (id, kb_id, subject_id, object_id, confidence, supersedes)
         VALUES (?, ?, ?, ?, 0.9, ?), (?, ?, ?, ?, 0.9, NULL)",
    )
    .bind(newer).bind(f.a).bind(f.ent_a).bind(f.ent_a).bind(older)
    .bind(older).bind(f.a).bind(f.ent_a).bind(f.ent_a)
    .execute(&pool)
    .await;
    assert!(r.is_err(), "前向引用（引用行在前）在 OB 上当场被外键挡下，同库也一样");

    // 目标行在前、引用行在后，同库：合法落库
    let (older2, newer2) = (Uuid::now_v7(), Uuid::now_v7());
    sqlx::query(
        "INSERT INTO facts (id, kb_id, subject_id, object_id, confidence, supersedes)
         VALUES (?, ?, ?, ?, 0.9, NULL), (?, ?, ?, ?, 0.9, ?)",
    )
    .bind(older2).bind(f.a).bind(f.ent_a).bind(f.ent_a)
    .bind(newer2).bind(f.a).bind(f.ent_a).bind(f.ent_a).bind(older2)
    .execute(&pool)
    .await?;

    // 同样的形状、目标行在别库：守卫读影子索引，越库拒绝
    let (older3, newer3) = (Uuid::now_v7(), Uuid::now_v7());
    let r = sqlx::query(
        "INSERT INTO facts (id, kb_id, subject_id, object_id, confidence, supersedes)
         VALUES (?, ?, ?, ?, 0.9, NULL), (?, ?, ?, ?, 0.9, ?)",
    )
    .bind(older3).bind(f.b).bind(f.ent_b).bind(f.ent_b)
    .bind(newer3).bind(f.a).bind(f.ent_a).bind(f.ent_a).bind(older3)
    .execute(&pool)
    .await;
    assert!(r.is_err(), "目标行在前的跨库 supersedes 必须被守卫拒");

    cleanup(&pool, &f).await
}

/// 批量灌库的形状在 OB 上是多行 INSERT 批（MySQL 模式没有 COPY FROM stdin）：
/// 整批在语句边界上判，前向顺序当场被挡，轮不到提交；目标行在前的批按库归属放行或拒
#[tokio::test]
async fn a_copy_batch_is_judged_at_commit() -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = utopia_store::test_db::pool(&url).await?;
    utopia_store::db::migrate_mysql(&pool).await?;
    let f = seed(&pool).await?;

    let mut conn = pool.acquire().await?;

    // 前向顺序（引用行在前、别库目标在后）：语句级就被外键挡下
    let (newer, older) = (Uuid::now_v7(), Uuid::now_v7());
    let mut tx = conn.begin().await?;
    let r = sqlx::query(
        "INSERT INTO facts (id, kb_id, subject_id, object_id, confidence, supersedes)
         VALUES (?, ?, ?, ?, 0.9, ?), (?, ?, ?, ?, 0.9, NULL)",
    )
    .bind(newer).bind(f.a).bind(f.ent_a).bind(f.ent_a).bind(older)
    .bind(older).bind(f.b).bind(f.ent_b).bind(f.ent_b)
    .execute(&mut *tx)
    .await;
    assert!(r.is_err(), "批量 INSERT 里的前向引用当场被拒，提交边界上看不到它");
    tx.rollback().await?;

    // 目标行在前、整批同库：提交成功
    let (older2, newer2) = (Uuid::now_v7(), Uuid::now_v7());
    let mut tx = conn.begin().await?;
    sqlx::query(
        "INSERT INTO facts (id, kb_id, subject_id, object_id, confidence, supersedes)
         VALUES (?, ?, ?, ?, 0.9, NULL), (?, ?, ?, ?, 0.9, ?)",
    )
    .bind(older2).bind(f.a).bind(f.ent_a).bind(f.ent_a)
    .bind(newer2).bind(f.a).bind(f.ent_a).bind(f.ent_a).bind(older2)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;

    // 目标行在前、别库目标：守卫当场拒，事务里什么也没留下
    let (older3, newer3) = (Uuid::now_v7(), Uuid::now_v7());
    let mut tx = conn.begin().await?;
    let r = sqlx::query(
        "INSERT INTO facts (id, kb_id, subject_id, object_id, confidence, supersedes)
         VALUES (?, ?, ?, ?, 0.9, NULL), (?, ?, ?, ?, 0.9, ?)",
    )
    .bind(older3).bind(f.b).bind(f.ent_b).bind(f.ent_b)
    .bind(newer3).bind(f.a).bind(f.ent_a).bind(f.ent_a).bind(older3)
    .execute(&mut *tx)
    .await;
    assert!(r.is_err(), "批量里目标行在前的跨库 supersedes 必须被守卫拒");
    tx.rollback().await?;
    drop(conn);

    cleanup(&pool, &f).await
}

/// 顺序写同样归到语句边界：目标始终不到、以及同事务里「先插引用、后插目标」，
/// 都在引用那一条语句上就报；目标先到、引用后到才是一条完整的链
#[tokio::test]
async fn a_sequential_forward_reference_is_judged_at_commit() -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = utopia_store::test_db::pool(&url).await?;
    utopia_store::db::migrate_mysql(&pool).await?;
    let f = seed(&pool).await?;

    let mut conn = pool.acquire().await?;

    // 目标始终不到：语句级就报，轮不到提交
    let (newer, older) = (Uuid::now_v7(), Uuid::now_v7());
    let mut tx = conn.begin().await?;
    let r = sqlx::query(
        "INSERT INTO facts (id, kb_id, subject_id, object_id, confidence, supersedes)
         VALUES (?, ?, ?, ?, 0.9, ?)",
    )
    .bind(newer).bind(f.a).bind(f.ent_a).bind(f.ent_a).bind(older)
    .execute(&mut *tx)
    .await;
    assert!(r.is_err(), "目标不存在的 supersedes 在语句级就必须报");
    tx.rollback().await?;

    // 同事务里「先插引用、后插目标」：OB 判在语句边界，后面那条语句救不了前面那条
    let (newer2, older2) = (Uuid::now_v7(), Uuid::now_v7());
    let mut tx = conn.begin().await?;
    let r = sqlx::query(
        "INSERT INTO facts (id, kb_id, subject_id, object_id, confidence, supersedes)
         VALUES (?, ?, ?, ?, 0.9, ?)",
    )
    .bind(newer2).bind(f.a).bind(f.ent_a).bind(f.ent_a).bind(older2)
    .execute(&mut *tx)
    .await;
    assert!(r.is_err(), "同事务里先插引用、后插目标在 OB 上当场被拒");
    tx.rollback().await?;

    // 目标先到、引用后到：整条链在提交时齐了——合法
    let mut tx = conn.begin().await?;
    sqlx::query(
        "INSERT INTO facts (id, kb_id, subject_id, object_id, confidence)
         VALUES (?, ?, ?, ?, 0.9)",
    )
    .bind(older2).bind(f.a).bind(f.ent_a).bind(f.ent_a)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO facts (id, kb_id, subject_id, object_id, confidence, supersedes)
         VALUES (?, ?, ?, ?, 0.9, ?)",
    )
    .bind(newer2).bind(f.a).bind(f.ent_a).bind(f.ent_a).bind(older2)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    drop(conn);

    cleanup(&pool, &f).await
}

/// UPDATE 装上的跨库 supersedes：目标已存在，守卫读影子索引看得见它——当场就报，
/// 而且报的必须是越库拒绝，不是别的错
#[tokio::test]
async fn an_update_to_a_foreign_supersedes_fails() -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = utopia_store::test_db::pool(&url).await?;
    utopia_store::db::migrate_mysql(&pool).await?;
    let f = seed(&pool).await?;

    let (fa, fb) = (Uuid::now_v7(), Uuid::now_v7());
    sqlx::query(
        "INSERT INTO facts (id, kb_id, subject_id, object_id, confidence)
         VALUES (?, ?, ?, ?, 0.9), (?, ?, ?, ?, 0.9)",
    )
    .bind(fa).bind(f.a).bind(f.ent_a).bind(f.ent_a)
    .bind(fb).bind(f.b).bind(f.ent_b).bind(f.ent_b)
    .execute(&pool)
    .await?;

    let mut conn = pool.acquire().await?;
    let mut tx = conn.begin().await?;
    let upd = sqlx::query("UPDATE facts SET supersedes = ? WHERE id = ?")
        .bind(fb)
        .bind(fa)
        .execute(&mut *tx)
        .await;
    let err = upd.expect_err("UPDATE 装上的跨库 supersedes 必须当场被拒");
    assert!(
        err.to_string().contains("another knowledge base"),
        "应当是守卫的越库拒绝，实际是：{err}"
    );
    tx.rollback().await?;
    drop(conn);

    cleanup(&pool, &f).await
}

/// from_statement_id 是同一张表上的第二条自指边：陈述行在批尾、类型化事实
/// 在批头在 OB 上当场就被外键挡下；陈述行在前、类型化事实在后才是合法形状，
/// 别库的陈述照样被守卫拒
#[tokio::test]
async fn a_from_statement_is_judged_at_commit() -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = utopia_store::test_db::pool(&url).await?;
    utopia_store::db::migrate_mysql(&pool).await?;
    let f = seed(&pool).await?;

    // 前向顺序：类型化事实在前、同库陈述在后
    let (typed, stmt) = (Uuid::now_v7(), Uuid::now_v7());
    let r = sqlx::query(
        "INSERT INTO facts (id, kb_id, subject_id, object_id, confidence,
                            layer, phrase, from_statement_id)
         VALUES (?, ?, ?, ?, 0.9, 'typed', NULL, ?),
                (?, ?, ?, ?, 0.9, 'open', 'joined', NULL)",
    )
    .bind(typed).bind(f.a).bind(f.ent_a).bind(f.ent_a).bind(stmt)
    .bind(stmt).bind(f.a).bind(f.ent_a).bind(f.ent_a)
    .execute(&pool)
    .await;
    assert!(r.is_err(), "前向顺序的 from_statement_id 当场被外键挡下，同库也一样");

    // 陈述在前、类型化事实在后，同库：合法
    let (stmt2, typed2) = (Uuid::now_v7(), Uuid::now_v7());
    sqlx::query(
        "INSERT INTO facts (id, kb_id, subject_id, object_id, confidence,
                            layer, phrase, from_statement_id)
         VALUES (?, ?, ?, ?, 0.9, 'open', 'joined', NULL),
                (?, ?, ?, ?, 0.9, 'typed', NULL, ?)",
    )
    .bind(stmt2).bind(f.a).bind(f.ent_a).bind(f.ent_a)
    .bind(typed2).bind(f.a).bind(f.ent_a).bind(f.ent_a).bind(stmt2)
    .execute(&pool)
    .await?;

    // 陈述在前、类型化事实在后，陈述在别库：守卫拒
    let (stmt3, typed3) = (Uuid::now_v7(), Uuid::now_v7());
    let r = sqlx::query(
        "INSERT INTO facts (id, kb_id, subject_id, object_id, confidence,
                            layer, phrase, from_statement_id)
         VALUES (?, ?, ?, ?, 0.9, 'open', 'joined', NULL),
                (?, ?, ?, ?, 0.9, 'typed', NULL, ?)",
    )
    .bind(stmt3).bind(f.b).bind(f.ent_b).bind(f.ent_b)
    .bind(typed3).bind(f.a).bind(f.ent_a).bind(f.ent_a).bind(stmt3)
    .execute(&pool)
    .await;
    assert!(r.is_err(), "别库陈述的 from_statement_id 必须被守卫拒");

    cleanup(&pool, &f).await
}

/// 关系的同表自指同一条边界：inverse_of / sub_property_of 引用行在前、目标行在后
/// 当场被外键挡下（0141 给 relation_types 挂了 AFTER 行触发器）；目标行在前时
/// 同库放行、别库被守卫拒
#[tokio::test]
async fn relation_self_links_are_judged_at_commit() -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = utopia_store::test_db::pool(&url).await?;
    utopia_store::db::migrate_mysql(&pool).await?;
    let f = seed(&pool).await?;

    // inverse_of 前向顺序：引用行在前、目标行在后
    let (inv, tgt) = (Uuid::now_v7(), Uuid::now_v7());
    let r = sqlx::query(
        "INSERT INTO relation_types (id, kb_id, `key`, label, inverse_of)
         VALUES (?, ?, 'inv', 'inv', ?), (?, ?, 'tgt', 'tgt', NULL)",
    )
    .bind(inv).bind(f.a).bind(tgt).bind(tgt).bind(f.a)
    .execute(&pool)
    .await;
    assert!(r.is_err(), "前向顺序的 inverse_of 当场被外键挡下，同库也一样");

    // 目标行在前、同库：合法
    let (tgt2, inv2) = (Uuid::now_v7(), Uuid::now_v7());
    sqlx::query(
        "INSERT INTO relation_types (id, kb_id, `key`, label, inverse_of)
         VALUES (?, ?, 'tgt2', 'tgt2', NULL), (?, ?, 'inv2', 'inv2', ?)",
    )
    .bind(tgt2).bind(f.a).bind(inv2).bind(f.a).bind(tgt2)
    .execute(&pool)
    .await?;

    // 目标行在前、别库：守卫读影子索引，越库拒绝
    let (tgt3, inv3) = (Uuid::now_v7(), Uuid::now_v7());
    let r = sqlx::query(
        "INSERT INTO relation_types (id, kb_id, `key`, label, inverse_of)
         VALUES (?, ?, 'tgt3', 'tgt3', NULL), (?, ?, 'inv3', 'inv3', ?)",
    )
    .bind(tgt3).bind(f.b).bind(inv3).bind(f.a).bind(tgt3)
    .execute(&pool)
    .await;
    assert!(r.is_err(), "目标行在前的跨库 inverse_of 必须被守卫拒");

    // sub_property_of 同库、目标行在前：合法
    let (parent, child) = (Uuid::now_v7(), Uuid::now_v7());
    sqlx::query(
        "INSERT INTO relation_types (id, kb_id, `key`, label, sub_property_of)
         VALUES (?, ?, 'parent', 'parent', NULL), (?, ?, 'child', 'child', ?)",
    )
    .bind(parent).bind(f.a).bind(child).bind(f.a).bind(parent)
    .execute(&pool)
    .await?;

    cleanup(&pool, &f).await
}