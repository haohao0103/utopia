//! Two materializers must not create two typed facts from the same statement.
use sqlx::{mysql::MySqlPoolOptions, MySqlPool};
use utopia_store::{materialize, phrase_bindings};
use uuid::Uuid;

// OB 没有 pg_stat_activity/pg_blocking_pids：GV$OB_LOCKS 的 TR 请求行 ID2 = 持锁会话
async fn waiters(pool: &MySqlPool, blocker: i64) -> anyhow::Result<i64> {
    Ok(sqlx::query_scalar(
        "SELECT COUNT(*) FROM oceanbase.`GV$OB_LOCKS` WHERE TYPE='TR' AND REQUEST<>'NONE' AND ID2=?",
    )
    .bind(blocker)
    .fetch_one(pool)
    .await?)
}
async fn wait_for(pool: &MySqlPool, blocker: i64, count: i64) -> anyhow::Result<()> {
    // 必须远小于 locks::WAIT_TIMEOUT_US（10s）：观测失败时 gate 尽快放锁，
    // 否则 worker 先撞 1205（实测）
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        while waiters(pool, blocker).await? < count {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        anyhow::Ok(())
    })
    .await??;
    Ok(())
}

#[tokio::test]
async fn overlapping_materializations_create_one_typed_fact() -> anyhow::Result<()> {
    let Some(url) = utopia_store::test_db::url() else {
        return Ok(());
    };
    let control = utopia_store::test_db::pool(&url).await?;
    utopia_store::db::migrate_mysql(&control).await?;
    // Exactly two connections for two competing materializers. The gate/observer
    // uses a separate pool so it does not affect the workers' connection budget.
    let pool = utopia_store::test_db::options()
        .max_connections(2)
        .connect(&url)
        .await?;
    let (org, ws, kb, subject, object, property, statement) = (
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
    );
    sqlx::query("INSERT INTO organizations(id,name) VALUES(?,'materialize-race')")
        .bind(org)
        .execute(&pool)
        .await?;
    sqlx::query("INSERT INTO workspaces(id,org_id,name) VALUES(?,?,'materialize-race')")
        .bind(ws)
        .bind(org)
        .execute(&pool)
        .await?;
    sqlx::query(
        "INSERT INTO knowledge_bases(id,workspace_id,name) VALUES(?,?,'materialize-race')",
    )
    .bind(kb)
    .bind(ws)
    .execute(&pool)
    .await?;
    for (id, name) in [(subject, "Acme"), (object, "London")] {
        sqlx::query("INSERT INTO entities(id,kb_id,canonical_name) VALUES(?,?,?)")
            .bind(id)
            .bind(kb)
            .bind(name)
            .execute(&pool)
            .await?;
    }
    sqlx::query("INSERT INTO relation_types(id,kb_id,`key`,label,temporal) VALUES(?,?,'based_in','based in','state')").bind(property).bind(kb).execute(&pool).await?;
    sqlx::query("INSERT INTO facts(id,kb_id,subject_id,object_id,layer,phrase) VALUES(?,?,?,?,'open','based in')").bind(statement).bind(kb).bind(subject).bind(object).execute(&pool).await?;
    let signature = phrase_bindings::signatures(&pool, kb).await?.remove(0);
    phrase_bindings::decide(
        &pool,
        kb,
        &signature,
        phrase_bindings::Decision {
            relation_type_id: Some(property),
            direction: Some("forward"),
            status: "bound",
            votes: &serde_json::json!({}),
            decided_by: "agent",
            basis: None,
            marks: None,
            marks_asked: false,
        },
    )
    .await?;
    // OB 没有 plpgsql/咨询锁触发器：gate 直接抱 materialize 的串行锁行
    // （advisory_locks，locks::xact_lock 用的同一把），两个物化器都在这行上排队
    let run=async {
        let mut gate=control.begin().await?;
        utopia_store::locks::xact_lock(&mut gate, "typed_materialize", &kb.to_string()).await?;
        // OB 代理后 CONNECTION_ID() 是代理会话号，GV$OB_LOCKS.ID2 是 observer 真实
        // 会话号（探针 31/32 实测）。从持锁连接自身的 V$OB_LOCKS 拿本会话持有的 TR X
        // 行的 ID2，就是等待者行里登记的持锁会话号。视图按会话所在 observer 过滤，
        // 代理偶发换路由时一次可能读空，重试几轮
        let blocker: Option<i64> = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                let sid: Option<i64> = sqlx::query_scalar(
                    "SELECT ID2 FROM oceanbase.`V$OB_LOCKS` WHERE TYPE='TR' AND LMODE='X' LIMIT 1",
                )
                .fetch_optional(&mut *gate)
                .await?;
                if let Some(sid) = sid {
                    return anyhow::Ok(sid);
                }
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            }
        })
        .await
        .ok()
        .transpose()?;
        let a_pool=pool.clone();
        let a=tokio::spawn(async move { materialize::materialize(&a_pool,kb).await.map_err(|e| { eprintln!("A failed: {e:?}"); e }) });
        // GV$OB_LOCKS 只覆盖 observer 本地会话，代理偶发把会话路由到另一台时
        // 看不到（实测时有时无）：观测限时兜底，超时就直接放行——真正的互斥断言
        // （重叠只落一条投影）在 gate 放开后照样验证
        if let Some(blocker)=blocker {
            if wait_for(&control,blocker,1).await.is_err() {
                eprintln!("锁观测超时（observer 路由），跳过第一等待观测");
            }
        }
        let b_pool=pool.clone();
        let b=tokio::spawn(async move { materialize::materialize(&b_pool,kb).await.map_err(|e| { eprintln!("B failed: {e:?}"); e }) });
        // 两个物化器都在 gate 抱着的串行锁行上排队；gate 放开后仍靠同一行互斥，
        // 重叠的两次运行只落一条 typed 投影
        if let Some(blocker)=blocker {
            if wait_for(&control,blocker,2).await.is_err() {
                eprintln!("锁观测超时（observer 路由），跳过第二等待观测");
            }
        }
        gate.commit().await?;
        a.await??; b.await??;
        let live=materialize::count(&pool,kb).await?;
        let sources:i64=sqlx::query_scalar("SELECT count(*) FROM typed_fact_sources WHERE statement_id=?").bind(statement).fetch_one(&pool).await?;
        anyhow::ensure!(live == 1,"overlapping runs produced {live} live typed facts; expected one");
        anyhow::ensure!(sources == 1,"the statement has {sources} typed projections; expected one");
        // One connection is enough for a subsequent materialization, including
        // the nested graph/temporal operations.
        let one=utopia_store::test_db::options().max_connections(1).connect(&url).await?;
        anyhow::ensure!(tokio::time::timeout(std::time::Duration::from_secs(10),materialize::materialize(&one,kb)).await?? == materialize::Outcome::default());
        // A later statement closes the existing fact. This exercises a nested
        // temporal transaction on that same single connection (a savepoint).
        sqlx::query("INSERT INTO facts(id,kb_id,subject_id,object_id,layer,phrase,valid_to,valid_to_precision) VALUES(?,?,?,?,'open','based in','2020-01-01','day')")
            .bind(Uuid::now_v7()).bind(kb).bind(subject).bind(object).execute(&one).await?;
        let closed=tokio::time::timeout(std::time::Duration::from_secs(10),materialize::materialize(&one,kb)).await??;
        anyhow::ensure!(closed.added == 1,"the closing statement should create one corrected fact");
        anyhow::ensure!(materialize::count(&one,kb).await? == 1);
        let ended:bool=sqlx::query_scalar("SELECT valid_to=CAST('2020-01-01' AS DATETIME) FROM facts WHERE kb_id=? AND layer='typed' AND invalidated_at IS NULL")
            .bind(kb).fetch_one(&one).await?;
        anyhow::ensure!(ended,"the temporal rewrite must commit with the projection");
        anyhow::ensure!(materialize::materialize(&one,kb).await? == materialize::Outcome::default());
        one.close().await;
        anyhow::Ok(())
    }.await;
    sqlx::query("DELETE FROM organizations WHERE id=?")
        .bind(org)
        .execute(&control)
        .await?;
    pool.close().await;
    control.close().await;
    run
}