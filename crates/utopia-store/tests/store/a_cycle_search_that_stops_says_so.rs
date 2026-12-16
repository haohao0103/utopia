//! 环没搜完要说出来，而且没搜到的不算没了（#642），打在真库上。
//!
//! 一团稠密的强连通分量里，深度 12 以内的简单环是天文数字，找环撞上
//! `MAX_CYCLES_PER_PREDICATE` / `MAX_CYCLE_STEPS` 就停。钉三样：
//!
//! 1. **报告里说出来**：`cycles_capped` 数到这个谓词；落库的环不超过上限；同一份数据
//!    重跑不插不清——停在哪儿只取决于数据
//! 2. **没搜完的谓词，上一轮的 open 环不清**：先有一个环，后来同一谓词上长出一团
//!    稠密的，搜索在够到那个环之前就停了。那一行留着——搜不到不等于不存在
//! 3. **没截断的谓词照常清**：另一个谓词上的环，撤掉一条边，那一行照样被清掉
//!
//! 没有 `UTOPIA_DATABASE_URL` 时跳过而不是失败。自建自拆，绝不碰已有的库。

use sqlx::MySqlPool;
use utopia_reason::MAX_CYCLES_PER_PREDICATE;
use utopia_store::reasoning;
use uuid::Uuid;

struct Fixture {
    org: Uuid,
    kb: Uuid,
    etype: Uuid,
    /// eternal + transitive：稠密的那一团长在它上面
    part_of: Uuid,
    /// eternal + transitive：只有一个小环，从不截断
    located_in: Uuid,
}

async fn seed(pool: &MySqlPool) -> anyhow::Result<Fixture> {
    let (org, ws, kb) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
    let (etype, part_of, located_in) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
    sqlx::query("INSERT INTO organizations (id, name) VALUES (?, 'cycle-cap-test')")
        .bind(org)
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO workspaces (id, org_id, name) VALUES (?, ?, 'cycle-cap-test')")
        .bind(ws)
        .bind(org)
        .execute(pool)
        .await?;
    sqlx::query(
        "INSERT INTO knowledge_bases (id, workspace_id, name) VALUES (?, ?, 'cycle-cap-test')",
    )
    .bind(kb)
    .bind(ws)
    .execute(pool)
    .await?;
    sqlx::query(
        "INSERT INTO entity_types (id, kb_id, `key`, label) VALUES (?, ?, 'thing', 'Thing')",
    )
    .bind(etype)
    .bind(kb)
    .execute(pool)
    .await?;
    sqlx::query(
        "INSERT INTO relation_types (id, kb_id, `key`, label, temporal, is_transitive)
         VALUES (?, ?, 'part_of', 'part_of', 'eternal', TRUE),
                (?, ?, 'located_in', 'located_in', 'eternal', TRUE)",
    )
    .bind(part_of).bind((kb).clone()).bind(located_in).bind((kb).clone())
    .execute(pool)
    .await?;
    Ok(Fixture {
        org,
        kb,
        etype,
        part_of,
        located_in,
    })
}

/// 一批实体：一条 INSERT 插完，id 仍按取号的次序发。
///
/// 逐条插是 132 + 16 次往返，跨 AZ 上每次 50ms 起步——这个测试慢得看着像挂死，
/// 大头在这里而不在推理。建表次序不能动：搜索从 id 最小的节点起步，
/// 「稠密那一团先建」靠的就是这个次序。
async fn entities(pool: &MySqlPool, f: &Fixture, names: &[String]) -> anyhow::Result<Vec<Uuid>> {
    let ids: Vec<Uuid> = names.iter().map(|_| Uuid::now_v7()).collect();
    let values = vec!["(?, ?, ?, ?)"; ids.len()].join(", ");
    let sql = format!(
        "INSERT INTO entities (id, kb_id, type_id, canonical_name) VALUES {values}"
    );
    let mut q = sqlx::query(&sql);
    for (id, name) in ids.iter().zip(names) {
        q = q.bind(*id).bind(f.kb).bind(f.etype).bind(name);
    }
    q.execute(pool).await?;
    Ok(ids)
}

/// 一批事实：一条 INSERT 插完，返回的 id 与传入的三元组一一对应。
async fn facts(
    pool: &MySqlPool,
    f: &Fixture,
    triples: &[(Uuid, Uuid, Uuid)],
) -> anyhow::Result<Vec<Uuid>> {
    let ids: Vec<Uuid> = triples.iter().map(|_| Uuid::now_v7()).collect();
    let values = vec!["(?, ?, ?, ?, ?)"; ids.len()].join(", ");
    let sql = format!(
        "INSERT INTO facts (id, kb_id, subject_id, predicate_id, object_id) VALUES {values}"
    );
    let mut q = sqlx::query(&sql);
    for (id, (s, p, o)) in ids.iter().zip(triples) {
        q = q.bind(*id).bind(f.kb).bind(*s).bind(*p).bind(*o);
    }
    q.execute(pool).await?;
    Ok(ids)
}

/// open 的环行，按谓词分
async fn open_cycles(pool: &MySqlPool, f: &Fixture, predicate: Uuid) -> anyhow::Result<Vec<Uuid>> {
    Ok(sqlx::query_scalar(
        "SELECT v.id FROM axiom_violations v JOIN facts lf ON lf.id = v.left_fact
          WHERE v.kb_id = ? AND v.kind = 'cycle' AND v.status = 'open'
            AND lf.predicate_id = ?
          ORDER BY v.id",
    )
    .bind(f.kb)
    .bind(predicate)
    .fetch_all(pool)
    .await?)
}

#[tokio::test]
async fn a_cycle_search_that_stops_says_so_and_keeps_what_it_did_not_reach() -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let pool = utopia_store::test_db::pool(&url).await?;
    let f = seed(&pool).await?;

    let result = async {
        // 稠密那一团的节点先建：id 更小，搜索从它们起步，先撞上上限
        let clique = entities(
            &pool,
            &f,
            &(0..12).map(|i| format!("C{i}")).collect::<Vec<_>>(),
        )
        .await?;
        // ---- 一、先只有一个小环（两个 id 更大的节点）；另一个谓词上也有一个
        let xy = entities(&pool, &f, &["X".to_string(), "Y".to_string()]).await?;
        let (x, y) = (xy[0], xy[1]);
        let pq_nodes = entities(&pool, &f, &["P".to_string(), "Q".to_string()]).await?;
        let (p, q) = (pq_nodes[0], pq_nodes[1]);
        let first = facts(
            &pool,
            &f,
            &[
                (x, f.part_of, y),
                (y, f.part_of, x),
                (p, f.located_in, q),
                (q, f.located_in, p),
            ],
        )
        .await?;
        let pq = first[2];

        let r = reasoning::run(&pool, f.kb).await?;
        assert_eq!((r.found, r.cycles_capped), (2, 0));
        let small = open_cycles(&pool, &f, f.part_of).await?;
        assert_eq!(small.len(), 1);

        // ---- 二、part_of 上长出一团 12 个节点两两互指的
        let mut dense = Vec::new();
        for &s in &clique {
            for &o in &clique {
                if s != o {
                    dense.push((s, f.part_of, o));
                }
            }
        }
        facts(&pool, &f, &dense).await?;
        let r = reasoning::run(&pool, f.kb).await?;
        assert_eq!(r.cycles_capped, 1, "part_of 的环没搜完，要说出来");
        let open = open_cycles(&pool, &f, f.part_of).await?;
        assert!(
            open.contains(&small[0]),
            "搜索在够到 X↔Y 之前就停了——那一行留着，搜不到不等于不存在"
        );
        assert!(
            open.len() <= MAX_CYCLES_PER_PREDICATE + 1,
            "落库的环不超过上限（加上留着的那一行）：{}",
            open.len()
        );
        assert_eq!(r.cleared, 0);

        // 同一份数据重跑：停在同一处，不插不清
        for _ in 0..2 {
            let again = reasoning::run(&pool, f.kb).await?;
            assert_eq!(
                (again.inserted, again.cleared, again.cycles_capped),
                (0, 0, 1)
            );
            assert_eq!(open_cycles(&pool, &f, f.part_of).await?, open);
        }

        // ---- 三、没截断的谓词照常清
        sqlx::query("UPDATE facts SET invalidated_at = now(6) WHERE id = ?")
            .bind(pq)
            .execute(&pool)
            .await?;
        let r = reasoning::run(&pool, f.kb).await?;
        assert_eq!(
            r.cleared, 1,
            "located_in 没截断，撤掉一条边，那个环的行被清"
        );
        assert!(open_cycles(&pool, &f, f.located_in).await?.is_empty());
        assert_eq!(open_cycles(&pool, &f, f.part_of).await?, open);
        Ok::<_, anyhow::Error>(())
    }
    .await;
    sqlx::query("DELETE FROM organizations WHERE id = ?")
        .bind(f.org)
        .execute(&pool)
        .await?;
    result
}