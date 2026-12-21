//! PG 咨询锁（`pg_advisory_*`）在 OB 上的替代：**锁表行锁 + 租约**（0128）。
//!
//! OB 没有 `GET_LOCK`/`RELEASE_LOCK`（报 1235），会话级咨询锁不能用。一把锁 = `advisory_locks`
//! 里的一行，行锁的持有期就是锁的持有期：
//!
//! - **事务级排他**（原 `pg_advisory_xact_lock`）：`INSERT ... ON DUPLICATE KEY UPDATE` 抢占行
//!   （实测撞已存在的锁定行会**阻塞等行锁**、持锁者提交后接上），再 `FOR UPDATE` 持到事务结束。
//!   行建出来就不再删，没有「删过期行 + 重插」的竞态。
//! - **事务级非阻塞**（原 `pg_try_advisory_xact_lock`）：`LIMIT 1 FOR UPDATE SKIP LOCKED`，
//!   被别人锁着立即回空行（实测）。行还不存在时先用极短的 `ob_trx_lock_timeout` 走一次
//!   阻塞抢占——撞未提交插入会 1205，按「没抢到」答，超时上限压到百毫秒级，不抱连接排队。
//! - **会话级非阻塞**（原 `pg_try_advisory_lock`）：行上带租约到期时刻。抢锁 = 清过期行 +
//!   `INSERT` 新租约（autocommit，立即提交）；放锁 = `DELETE` 行。持锁期间由 [`Lease::renew`]
//!   续租；进程崩溃后租约到期，别人清掉就能抢——替代 PG「连接断开自动放锁」。
//!
//! 等锁有界：OB 的 `ob_trx_lock_timeout`（微秒）实测管行锁等待，等待语句前设短、语句后恢复。
//! 等超时是 1205（语句失败、事务可回滚复用，实测），由调用方映射成可重试的忙答复。

use sqlx::{MySql, MySqlPool, Transaction};
use utopia_core::{AppError, AppResult};
use uuid::Uuid;

/// 阻塞等锁的上限：等的是同库的另一次重算/治理，超过它就答忙，不抱连接无限排。
/// 远端 OB 下一笔带多步查询的事务可能超过 10 秒，排在其后的等待要留够窗口
const WAIT_TIMEOUT_US: i64 = 30_000_000;
/// try 锁里补建行时的等待上限：撞未提交插入立即让路（1205 → None），不是给人等的
const TRY_INSERT_TIMEOUT_US: i64 = 200_000;

/// MySQL/OB 错误号：行锁等待超时（PG 的 55P03）。sqlx-mysql 的 `e.code()` 给的是
/// SQLSTATE（"HY000"），数字错误号要走 `MySqlDatabaseError::number()`（实测）
pub const LOCK_WAIT_TIMEOUT: u16 = 1205;
/// MySQL/OB 错误号：死锁（PG 的 40P01）
pub const DEADLOCK: u16 = 1213;

fn mysql_number(error: &AppError) -> Option<u16> {
    match error {
        AppError::Db(sqlx::Error::Database(e)) => e
            .try_downcast_ref::<sqlx::mysql::MySqlDatabaseError>()
            .map(|e| e.number()),
        _ => None,
    }
}

/// 数据库错误是不是锁等待超时（1205）
pub fn is_lock_timeout(error: &AppError) -> bool {
    mysql_number(error) == Some(LOCK_WAIT_TIMEOUT)
}

/// 数据库错误是不是死锁（1213）
pub fn is_deadlock(error: &AppError) -> bool {
    mysql_number(error) == Some(DEADLOCK)
}

fn key(namespace: &str, id: &str) -> String {
    format!("{namespace}:{id}")
}

/// 设行锁等待上限（微秒），返回原值。OB 没有 PG 的 `SET LOCAL lock_timeout`，
/// `ob_trx_lock_timeout` 是会话级的，用完必须恢复（[`restore_lock_timeout`]），
/// 否则连接回池后把上限带给下一个借用者。返回原值而不是写死 -1：调用方
/// （如人工判定的 2 秒预算）可能已经设过自己的上限，恢复要恢复成它
pub async fn set_lock_timeout(conn: &mut sqlx::MySqlConnection, us: i64) -> AppResult<i64> {
    let (old,): (i64,) = sqlx::query_as("SELECT @@ob_trx_lock_timeout")
        .fetch_one(&mut *conn)
        .await?;
    sqlx::query(&format!("SET SESSION ob_trx_lock_timeout = {us}"))
        .execute(&mut *conn)
        .await?;
    Ok(old)
}

/// 恢复调用方原来的等待上限。失败只记日志：调用方拿到的是原错误，不该被恢复错误盖掉
pub async fn restore_lock_timeout(conn: &mut sqlx::MySqlConnection, old: i64) {
    if let Err(e) = sqlx::query(&format!("SET SESSION ob_trx_lock_timeout = {old}"))
        .execute(conn)
        .await
    {
        tracing::warn!(error = %e, "恢复 ob_trx_lock_timeout 失败，这条连接的等待上限可能残留");
    }
}

/// 死锁重试次数上限。用完还撞上就把 1213 交回调用方（答忙），不无限重放
pub const DEADLOCK_RETRIES: usize = 3;
/// 第 n 次重试前的退避（毫秒）：错开对方的事务窗口，而不是原地震荡
const DEADLOCK_BACKOFF_MS: [u64; DEADLOCK_RETRIES] = [15, 40, 90];

/// 撞上死锁（OB 1213）时**整笔事务**重放。OB 的死锁检测会回滚其中一方、什么都不留下，
/// 所以重放是安全的：每次都重新开事务、重新加锁，不是接着半截事务往下走。
///
/// `operation` 必须是「开事务 → 做完整件事 → 提交」的整体，重放才有意义；
/// 拿锁顺序仍按全局规范（表 → 主键升序），重试才不会换个姿势再死一次
pub async fn retry_on_deadlock<T, F, Fut>(mut operation: F) -> AppResult<T>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = AppResult<T>>,
{
    let mut attempt = 0;
    loop {
        match operation().await {
            Ok(value) => return Ok(value),
            Err(error) if is_deadlock(&error) && attempt < DEADLOCK_RETRIES => {
                let wait = DEADLOCK_BACKOFF_MS[attempt];
                attempt += 1;
                tracing::warn!(attempt, wait_ms = wait, "死锁（OB 1213），退避后重放整笔事务");
                tokio::time::sleep(std::time::Duration::from_millis(wait)).await;
            }
            Err(error) => return Err(error),
        }
    }
}

/// 阻塞抢一把事务级排他锁（原 `pg_advisory_xact_lock`），持到事务提交/回滚。
/// 等待上限 [`WAIT_TIMEOUT_US`]，超时抛 1205，由调用方答忙或重试
pub async fn xact_lock(
    tx: &mut Transaction<'_, MySql>,
    namespace: &str,
    id: &str,
) -> AppResult<()> {
    xact_lock_many(tx, &[key(namespace, id)]).await
}

/// 一次锁几把（原按排序循环 `pg_advisory_xact_lock`）。**调用方保证 keys 已排序去重**：
/// 大家按同一顺序排队才不成死锁
pub async fn xact_lock_many(tx: &mut Transaction<'_, MySql>, keys: &[String]) -> AppResult<()> {
    if keys.is_empty() {
        return Ok(());
    }
    let old = set_lock_timeout(&mut *tx, WAIT_TIMEOUT_US).await?;
    let result = async {
        for key in keys {
            acquire_row(&mut *tx, key).await?;
        }
        Ok(())
    }
    .await;
    restore_lock_timeout(&mut *tx, old).await;
    result
}

/// 抢占一行并 FOR UPDATE 持到事务结束。ODKU 撞已存在的锁定行阻塞等行锁（实测），
/// 撞未提交插入也阻塞；等到后 UPDATE 接上，行锁一直持有到本事务结束
async fn acquire_row(conn: &mut sqlx::MySqlConnection, key: &str) -> AppResult<()> {
    sqlx::query(
        "INSERT INTO advisory_locks (lock_key, acquired_at) VALUES (SHA2(?, 256), NOW(6))
         ON DUPLICATE KEY UPDATE acquired_at = advisory_locks.acquired_at",
    )
    .bind(key)
    .execute(&mut *conn)
    .await?;
    sqlx::query("SELECT lock_key FROM advisory_locks WHERE lock_key = SHA2(?, 256) FOR UPDATE")
        .bind(key)
        .fetch_one(&mut *conn)
        .await?;
    Ok(())
}

/// 非阻塞抢一把事务级排他锁（原 `pg_try_advisory_xact_lock`）。
/// `false` = 别人正拿着（或正建这一行），调用方稍后再来，不占连接排队
pub async fn try_xact_lock(
    tx: &mut Transaction<'_, MySql>,
    namespace: &str,
    id: &str,
) -> AppResult<bool> {
    let key = key(namespace, id);
    // 行锁等待不计进 ob_query_timeout（实测默认 1 天），SET 也可能被代理路由吞掉：
    // 每一步都加应用层限时兜底。超时/1205 都说明有人正拿着（或正建）这一行——
    // 按没抢到答；语句被丢弃后这条连接不再可信，rollback 的 Drop 会把连接关掉
    let budget = std::time::Duration::from_micros(TRY_INSERT_TIMEOUT_US as u64 * 4);
    match tokio::time::timeout(budget, skip_locked_row(&mut *tx, &key)).await {
        Ok(Ok(true)) => return Ok(true),
        Ok(Ok(false)) => {}
        Ok(Err(e)) if is_lock_timeout(&e) => return Ok(false),
        Ok(Err(e)) => return Err(e),
        Err(_) => return Ok(false),
    }
    // SKIP 回空有两种：行被别人锁着（不该等），或行还没建出来（要建）。
    // 用极短等待走一次阻塞抢占来区分：抢到就是后者；1205 就是前者，按没抢到答
    let old = match tokio::time::timeout(budget, set_lock_timeout(&mut *tx, TRY_INSERT_TIMEOUT_US))
        .await
    {
        Ok(Ok(old)) => old,
        Ok(Err(e)) if is_lock_timeout(&e) => return Ok(false),
        Ok(Err(e)) => return Err(e),
        Err(_) => return Ok(false),
    };
    let result = tokio::time::timeout(budget, acquire_row(&mut *tx, &key)).await;
    match &result {
        Err(_) => {} // 连接不可信，不再发恢复语句
        _ => restore_lock_timeout(&mut *tx, old).await,
    }
    match result {
        Ok(Ok(())) => Ok(true),
        Ok(Err(e)) if is_lock_timeout(&e) => Ok(false),
        Ok(Err(e)) => Err(e),
        Err(_) => Ok(false),
    }
}

/// 行存在且没被锁着才拿：SKIP LOCKED 立即返回（实测），不等
async fn skip_locked_row(conn: &mut sqlx::MySqlConnection, key: &str) -> AppResult<bool> {
    let row: Option<(String,)> = sqlx::query_as(
        "SELECT lock_key FROM advisory_locks WHERE lock_key = SHA2(?, 256)
         LIMIT 1 FOR UPDATE SKIP LOCKED",
    )
    .bind(key)
    .fetch_optional(conn)
    .await?;
    Ok(row.is_some())
}

/// 会话级租约锁（原 `pg_try_advisory_lock`）：跟着持有者走、跨事务持有，
/// 放掉要显式 [`Lease::release`]。进程崩溃留下的行租约到期后别人能抢。
///
/// 拿锁/续租/放锁都在这一条连接上以 autocommit 执行（行锁即刻释放，互斥靠行的存在 + 租约），
/// 持有期间这条连接不得再开事务——调用方把它整个借走，别的工作用池里其他连接
pub struct Lease {
    conn: sqlx::pool::PoolConnection<MySql>,
    key: String,
    owner: String,
    lease_minutes: i64,
}

impl Lease {
    /// 续租。长任务（对齐、治理）每轮调一次；续不上（租约过期、行被别人清了）说明
    /// 租约已丢，调用方应当停下——两个持有者并行正是要防的事。
    /// 不检查 `lease_until > NOW(6)`：续租是持有者自救，只要行还是自己的就续上
    pub async fn renew(&mut self) -> AppResult<bool> {
        let res = sqlx::query(&format!(
            "UPDATE advisory_locks
                SET lease_until = NOW(6) + INTERVAL {} MINUTE
              WHERE lock_key = SHA2(?, 256) AND owner = ?",
            self.lease_minutes
        ))
        .bind(&self.key)
        .bind(&self.owner)
        .execute(&mut *self.conn)
        .await?;
        Ok(res.rows_affected() > 0)
    }

    /// 放锁。认持有者令牌：租约过期被别人抢走后，这里删不掉新持有者的行。
    /// 删不掉（超时、断连）就关连接：行还在，但租约到期后能抢，不会永久卡死
    pub async fn release(mut self) {
        let deleted = sqlx::query(
            "DELETE FROM advisory_locks WHERE lock_key = SHA2(?, 256) AND owner = ?",
        )
        .bind(&self.key)
        .bind(&self.owner)
        .execute(&mut *self.conn)
        .await;
        if deleted.is_err() {
            let _ = self.conn.close().await;
        }
    }
}

/// 非阻塞抢一把会话级租约锁。`None` = 别人正拿着且租约没过期。
///
/// `lease_minutes` 要盖过两次续租之间最长的间隔（一轮模型调用的时长），
/// 太短会让还在干活的持有者被误抢
pub async fn try_lease(
    pool: &MySqlPool,
    namespace: &str,
    id: &str,
    lease_minutes: i64,
) -> AppResult<Option<Lease>> {
    let mut conn = pool.acquire().await?;
    let key = key(namespace, id);
    // 过期的行清掉（崩溃残留），再插自己的租约。两步之间别人可能先插——主键挡住，
    // INSERT 撞唯一键报错按没抢到答
    sqlx::query(
        "DELETE FROM advisory_locks
          WHERE lock_key = SHA2(?, 256) AND lease_until IS NOT NULL AND lease_until <= NOW(6)",
    )
    .bind(&key)
    .execute(&mut *conn)
    .await?;
    let owner = Uuid::now_v7().simple().to_string();
    let inserted = sqlx::query(&format!(
        "INSERT INTO advisory_locks (lock_key, lease_until, owner, acquired_at)
         VALUES (SHA2(?, 256), NOW(6) + INTERVAL {lease_minutes} MINUTE, ?, NOW(6))"
    ))
    .bind(&key)
    .bind(&owner)
    .execute(&mut *conn)
    .await;
    match inserted {
        Ok(_) => Ok(Some(Lease {
            conn,
            key,
            owner,
            lease_minutes,
        })),
        Err(sqlx::Error::Database(e)) if e.is_unique_violation() => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// 让租约在后台一直续着的把手。[`KeepAlive::release`] 停续租并放锁；
/// 直接丢掉的话续租任务和锁行都留着，租约到期后可抢（进程崩溃兜底）
pub struct KeepAlive {
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    task: tokio::task::JoinHandle<()>,
}

impl KeepAlive {
    pub async fn release(mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        let _ = self.task.await;
    }
}

/// 拿着租约跑一件长活（对齐、治理、本体提案这类一轮轮调模型的任务）：
/// 后台按租约的三分之一周期续租，活干完（或出错）停续租、放锁。
/// `Ok(None)` = 别人正拿着，调用方跳过这次
pub async fn with_lease<T>(
    pool: &MySqlPool,
    namespace: &str,
    id: &str,
    lease_minutes: i64,
    work: impl std::future::Future<Output = T>,
) -> AppResult<Option<T>> {
    let Some(lease) = try_lease(pool, namespace, id, lease_minutes).await? else {
        return Ok(None);
    };
    let keeper = spawn_keeper(lease);
    let out = work.await;
    keeper.release().await;
    Ok(Some(out))
}

fn spawn_keeper(mut lease: Lease) -> KeepAlive {
    let (stop, mut rx) = tokio::sync::oneshot::channel::<()>();
    let period =
        std::time::Duration::from_secs((lease.lease_minutes.max(1) as u64 * 60 / 3).max(1));
    let task = tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = &mut rx => break,
                _ = tokio::time::sleep(period) => match lease.renew().await {
                    Ok(true) => {}
                    Ok(false) => tracing::warn!(key = %lease.key, "租约丢了（行被清或被抢），这次任务的互斥已失效"),
                    Err(e) => tracing::warn!(key = %lease.key, error = %e, "续租失败"),
                },
            }
        }
        lease.release().await;
    });
    KeepAlive {
        stop: Some(stop),
        task,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn pool() -> Option<MySqlPool> {
        let url = crate::test_db::url()?;
        let pool = crate::test_db::pool(&url).await.ok()?;
        crate::db::migrate_mysql(&pool).await.ok()?;
        Some(pool)
    }

    #[tokio::test]
    async fn xact_lock_serializes_and_try_declines() -> anyhow::Result<()> {
        let Some(pool) = pool().await else {
            return Ok(());
        };
        let id = Uuid::now_v7().to_string();
        let mut holder = pool.begin().await?;
        xact_lock(&mut holder, "test:locks", &id).await?;
        // 同一事务里重复拿同一把无妨（PG 咨询锁也如此）
        xact_lock(&mut holder, "test:locks", &id).await?;
        let mut trier = pool.begin().await?;
        let started = std::time::Instant::now();
        assert!(!try_xact_lock(&mut trier, "test:locks", &id).await?);
        assert!(started.elapsed() < std::time::Duration::from_secs(2));
        trier.rollback().await?;
        holder.commit().await?;
        // 放掉之后 try 能拿到（行已存在，走 SKIP LOCKED）
        let mut second = pool.begin().await?;
        assert!(try_xact_lock(&mut second, "test:locks", &id).await?);
        second.commit().await?;
        Ok(())
    }

    #[tokio::test]
    async fn a_fresh_key_try_races_have_exactly_one_winner() -> anyhow::Result<()> {
        let Some(pool) = pool().await else {
            return Ok(());
        };
        let id = Uuid::now_v7().to_string();
        let barrier = std::sync::Arc::new(tokio::sync::Barrier::new(8));
        let mut tasks = Vec::new();
        for _ in 0..8 {
            let (pool, id, barrier) = (pool.clone(), id.clone(), barrier.clone());
            tasks.push(tokio::spawn(async move {
                barrier.wait().await;
                let mut tx = pool.begin().await?;
                let got = try_xact_lock(&mut tx, "test:race", &id).await?;
                if got {
                    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
                }
                tx.commit().await?;
                anyhow::Ok(got)
            }));
        }
        let mut winners = 0;
        for t in tasks {
            if t.await?? {
                winners += 1;
            }
        }
        assert_eq!(winners, 1, "8 个并发 try 恰一个拿到锁");
        Ok(())
    }

    #[tokio::test]
    async fn lease_excludes_until_released_or_expired() -> anyhow::Result<()> {
        let Some(pool) = pool().await else {
            return Ok(());
        };
        let id = Uuid::now_v7().to_string();
        let lease = try_lease(&pool, "test:lease", &id, 10)
            .await?
            .expect("first lease");
        assert!(try_lease(&pool, "test:lease", &id, 10).await?.is_none());
        let mut lease = lease;
        assert!(lease.renew().await?);
        lease.release().await;
        let second = try_lease(&pool, "test:lease", &id, 10)
            .await?
            .expect("released lease is acquirable");
        // 模拟崩溃残留：租约写成过去，别人清得掉、抢得到
        sqlx::query(
            "UPDATE advisory_locks SET lease_until = NOW(6) - INTERVAL 1 MINUTE
              WHERE lock_key = SHA2(?, 256)",
        )
        .bind(format!("test:lease:{id}"))
        .execute(&pool)
        .await?;
        drop(second); // 不 release，模拟崩溃
        let third = try_lease(&pool, "test:lease", &id, 10)
            .await?
            .expect("expired lease is acquirable");
        third.release().await;
        Ok(())
    }

    #[tokio::test]
    async fn blocked_wait_times_out_and_connection_survives() -> anyhow::Result<()> {
        let Some(pool) = pool().await else {
            return Ok(());
        };
        let id = Uuid::now_v7().to_string();
        let mut holder = pool.begin().await?;
        xact_lock(&mut holder, "test:timeout", &id).await?;
        let mut waiter = pool.begin().await?;
        let old = set_lock_timeout(&mut *waiter, 300_000).await?;
        let started = std::time::Instant::now();
        let err = acquire_row(&mut *waiter, &key("test:timeout", &id))
            .await
            .unwrap_err();
        assert!(is_lock_timeout(&err));
        assert!(started.elapsed() < std::time::Duration::from_secs(2));
        restore_lock_timeout(&mut *waiter, old).await;
        waiter.rollback().await?;
        holder.commit().await?;
        // 超时的连接回池后照常工作，等待上限没残留
        let mut after = pool.begin().await?;
        xact_lock(&mut after, "test:timeout", &id).await?;
        after.commit().await?;
        let (timeout,): (i64,) = sqlx::query_as("SELECT @@ob_trx_lock_timeout")
            .fetch_one(&pool)
            .await?;
        assert_eq!(timeout, -1);
        Ok(())
    }

    /// 两笔事务交叉更新两行 → 互相等 → OB 回滚其中一方（1213）。被回滚的那方整笔重放，
    /// 重放时按全局规范升序加锁，不会换个姿势再死一次
    #[tokio::test]
    async fn a_deadlock_is_replayed_until_it_goes_through() -> anyhow::Result<()> {
        let Some(pool) = pool().await else {
            return Ok(());
        };
        let table = format!("deadlock_probe_{}", Uuid::now_v7().simple());
        sqlx::query(&format!(
            "CREATE TABLE `{table}` (id INT PRIMARY KEY, n INT NOT NULL) ENGINE=InnoDB"
        ))
        .execute(&pool)
        .await?;
        sqlx::query(&format!("INSERT INTO `{table}` (id, n) VALUES (1, 0), (2, 0)"))
            .execute(&pool)
            .await?;

        // 第一轮两边各先拿自己那一行，barrier 放行后再交叉要对方的行 → 必然死锁
        let barrier = std::sync::Arc::new(tokio::sync::Barrier::new(2));
        let deadlocks = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut tasks = Vec::new();
        for (first, second) in [(1, 2), (2, 1)] {
            let (pool, table, barrier, deadlocks) =
                (pool.clone(), table.clone(), barrier.clone(), deadlocks.clone());
            tasks.push(tokio::spawn(async move {
                let rounds = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
                retry_on_deadlock(|| {
                    let (pool, table, barrier, deadlocks, rounds) = (
                        pool.clone(),
                        table.clone(),
                        barrier.clone(),
                        deadlocks.clone(),
                        rounds.clone(),
                    );
                    async move {
                        let round = rounds.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        let (a, b) = if round == 0 { (first, second) } else { (1, 2) };
                        let mut tx = pool.begin().await?;
                        let result = async {
                            sqlx::query(&format!(
                                "UPDATE `{table}` SET n = n + 1 WHERE id = {a}"
                            ))
                            .execute(&mut *tx)
                            .await?;
                            if round == 0 {
                                // 两边都持锁了再交叉；加超时兜底，测试不许挂死
                                let _ = tokio::time::timeout(
                                    std::time::Duration::from_secs(5),
                                    barrier.wait(),
                                )
                                .await;
                            }
                            sqlx::query(&format!(
                                "UPDATE `{table}` SET n = n + 1 WHERE id = {b}"
                            ))
                            .execute(&mut *tx)
                            .await?;
                            Ok::<_, AppError>(())
                        }
                        .await;
                        match result {
                            Ok(()) => {
                                tx.commit().await?;
                                Ok(())
                            }
                            Err(error) => {
                                let _ = tx.rollback().await;
                                if is_deadlock(&error) {
                                    deadlocks.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                                }
                                Err(error)
                            }
                        }
                    }
                })
                .await
            }));
        }
        for task in tasks {
            task.await??;
        }

        let rows: Vec<(i32, i32)> =
            sqlx::query_as(&format!("SELECT id, n FROM `{table}` ORDER BY id"))
                .fetch_all(&pool)
                .await?;
        sqlx::query(&format!("DROP TABLE `{table}`"))
            .execute(&pool)
            .await?;
        assert_eq!(rows, vec![(1, 2), (2, 2)], "两笔事务各更新一次，总数对得上");
        assert!(
            deadlocks.load(std::sync::atomic::Ordering::SeqCst) >= 1,
            "交叉加锁必然撞上 1213，否则这个用例没验到重放"
        );
        Ok(())
    }
}