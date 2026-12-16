use sqlx::mysql::{MySqlConnection, MySqlPoolOptions};
use sqlx::MySqlPool;
use std::time::Duration;

/// 连接池上限的缺省。
///
/// **它不再与 worker 并发相等**（worker 缺省已是 64，见迁移 0011），这是有意的：
/// 后台任务大部分时间在等模型应答，那段时间既不占连接、也被按模型的信号量压在
/// 十来个以内。池子要覆盖的是**真在干活**的那些——每块的 epoch 检查、向量检索、
/// 未匹配统计这类短查询，它们会成串涌来。
///
/// 曾经写死 10，而 worker 默认 32——三倍超发，撞上来会先是请求变慢再是超时，
/// 而不是任何一处报错说"池子不够"。所以这个数的判据是"同时在跑的短查询有多少"，
/// 不是"有多少个任务槽位"；worker 再往上提时该重量的是前者。
const DEFAULT_MAX_CONNECTIONS: u32 = 32;

/// OceanBase 会话的**元数据锁**等待上限（秒）。
///
/// OB 的 `lock_wait_timeout` 默认是 `31536000`（1 年）：DDL 撞上别人未提交的事务
/// 就会按这个值等，漏掉重试等于永久挂起。所以每条连接建立后都显式压短。
///
/// **实测三个坑**（stg OB 4.3.5.6，2026-12-08）：
///
/// 1. 单位是**秒**，不是微秒。设 `2000000` 实测阻塞超过 60 秒未超时。
/// 2. 变量名不是 `innodb_lock_wait_timeout`。后者在 OB 上是只读兼容变量，恒为 50，
///    **`SET` 会被静默忽略**（设 5 读回仍是 50），用它等于没设。
/// 3. **它只管元数据锁，不管行锁。** 把它设成 5 之后，一条被行锁阻塞的 `UPDATE`
///    实测仍等了 65 秒以上未超时；`innodb_lock_wait_timeout` 又是只读的。
///    所以**行锁等待没有任何会话级开关可用**，阶段 3 必须在应用层限时
///    （`tokio::time::timeout`），超时后**丢弃连接**让服务端中止语句并释放锁。
///    行锁超时的错误码仍是 1205（OB 的 `ER_LOCK_WAIT_TIMEOUT`）。
///
/// 设完必须读回校验——OB 会静默忽略无效的 `SET`，不校验就等于没设。
pub const MDL_WAIT_TIMEOUT_SECS: u32 = 5;

/// `GROUP_CONCAT` 的拼接上限。OB 默认只有 **1024 字节且超长静默截断**（实测
/// `LENGTH(GROUP_CONCAT(...))` 恰好停在 1024，不报错），而 `jsonb_agg` / `string_agg`
/// 都转成了 `GROUP_CONCAT`，拼 chunk 正文或 JSON 数组必然被截断丢数据。
pub const GROUP_CONCAT_MAX_LEN: u64 = 64 * 1024 * 1024;

pub async fn connect(database_url: &str, max_connections: Option<u32>) -> anyhow::Result<MySqlPool> {
    let max = max_connections.unwrap_or(DEFAULT_MAX_CONNECTIONS).max(2);
    let pool = MySqlPoolOptions::new()
        .max_connections(max)
        // 取不到连接时早点响亮地失败，而不是把请求悬在默认的 30 秒上——
        // 池子配小了要看得出来是池子的问题
        .acquire_timeout(Duration::from_secs(10))
        .connect(database_url)
        .await?;
    tracing::info!(max_connections = max, "数据库连接池已建立");
    Ok(pool)
}

/// 每条连接建立后要固定下来的会话状态。生产（[`connect_mysql`]）与测试
/// （[`crate::test_db::pool`] / [`crate::test_db::options`]）共用同一份，
/// 免得两边漂移——测试连库如果少了这里任何一条，看到的就是被生产掩盖的假绿。
///
/// 这几件事缺一不可——
///
/// 1. **压短元数据锁等待**：默认 1 年，DDL 撞上未提交事务会永久挂起。
///    注意它**管不到行锁**，行锁等待只能在应用层限时，见 [`MDL_WAIT_TIMEOUT_SECS`]。
/// 2. **固定 UTC**：`TIMESTAMPTZ` 迁到 OB 后是 `TIMESTAMP(6)`，不带时区，
///    不固定 `time_zone` 就会按服务器本地时区解释，跨时区写入静默错位。
/// 3. **会话排序规则对齐业务列**：列全是 `utf8mb4_0900_as_cs`（大小写敏感，对齐
///    PG 的文本语义），而 sqlx 握手带进来的会话排序规则是 `utf8mb4_unicode_ci`。
///    两者都是「隐式」排序规则，放进同一个 COALESCE / CONCAT / 比较里就是
///    1267 Illegal mix of collations，语句直接失败。这一条**没法写在 URL 上**：
///    sqlx 0.8 的排序规则表里没有 `utf8mb4_0900_as_cs`，写了直接连不上
///    （unsupported MySQL collation），而 OB 的 `default_collation_for_utf8mb4`
///    只认 `utf8mb4_general_ci`、改不动。
/// 4. **放开 `GROUP_CONCAT` 长度**：默认 1024 字节且超长静默截断，见
///    [`GROUP_CONCAT_MAX_LEN`]。
/// 5. **断言 autocommit = 1**：sqlx 靠显式发 `BEGIN`/`COMMIT` 控制事务，需要连接
///    层保持自动提交。实测 pymysql 的 `autocommit=False` 在 OBProxy 路径上不生效
///    （语句自动提交、锁立即释放），会让行锁语义**静默失效**——这里反着断言，
///    是为了让"连接层行为与预期不符"在取连接时就响亮地失败。
pub async fn prepare_session(conn: &mut MySqlConnection) -> Result<(), sqlx::Error> {
    sqlx::query(&format!("SET lock_wait_timeout = {MDL_WAIT_TIMEOUT_SECS}"))
        .execute(&mut *conn)
        .await?;
    // OB 会静默忽略无效的 SET（`innodb_lock_wait_timeout` 就是这样），
    // 所以必须读回校验，否则这一行等于没写。
    let (lw,): (i64,) = sqlx::query_as("SELECT @@lock_wait_timeout")
        .fetch_one(&mut *conn)
        .await?;
    if lw != MDL_WAIT_TIMEOUT_SECS as i64 {
        return Err(sqlx::Error::Protocol(
            format!(
                "lock_wait_timeout = {lw}，期望 {MDL_WAIT_TIMEOUT_SECS}：\
                 SET 被静默忽略，元数据锁等待会退回到默认的 1 年"
            )
            .into(),
        ));
    }
    sqlx::query("SET time_zone = '+00:00'")
        .execute(&mut *conn)
        .await?;
    // 参数和字面量也按会话排序规则比较，不统一就等于悄悄换掉大小写敏感语义。
    sqlx::query("SET NAMES utf8mb4 COLLATE utf8mb4_0900_as_cs")
        .execute(&mut *conn)
        .await?;
    let (coll,): (String,) = sqlx::query_as("SELECT @@collation_connection")
        .fetch_one(&mut *conn)
        .await?;
    if coll != "utf8mb4_0900_as_cs" {
        return Err(sqlx::Error::Protocol(
            format!(
                "collation_connection = {coll}，期望 utf8mb4_0900_as_cs：\
                 会话排序规则与列不一致，比较会报 1267 或悄悄变成大小写不敏感"
            )
            .into(),
        ));
    }
    sqlx::query(&format!(
        "SET SESSION group_concat_max_len = {GROUP_CONCAT_MAX_LEN}"
    ))
    .execute(&mut *conn)
    .await?;
    // 同样读回校验：截断是静默的，SET 被忽略也只会表现为"数据少了一截"。
    // OB 把 @@group_concat_max_len 报成 BIGINT UNSIGNED，i64 解不动，用 u64。
    let (gcl,): (u64,) = sqlx::query_as("SELECT @@group_concat_max_len")
        .fetch_one(&mut *conn)
        .await?;
    if gcl != GROUP_CONCAT_MAX_LEN {
        return Err(sqlx::Error::Protocol(
            format!(
                "group_concat_max_len = {gcl}，期望 {GROUP_CONCAT_MAX_LEN}：\
                 SET 被静默忽略，GROUP_CONCAT 会在 1024 字节处静默截断"
            )
            .into(),
        ));
    }
    let (autocommit,): (i64,) = sqlx::query_as("SELECT @@autocommit")
        .fetch_one(&mut *conn)
        .await?;
    if autocommit != 1 {
        return Err(sqlx::Error::Protocol(
            format!(
                "连接 autocommit = {autocommit}，期望 1：事务由 sqlx 显式 BEGIN 控制，\
                 连接层不得自行改变提交行为"
            )
            .into(),
        ));
    }
    Ok(())
}

/// 带会话固定的池选项：每条连接建立后跑一遍 [`prepare_session`]。
///
/// 自己拼池子（连接数、拿连接超时各有各的要求）时从这里起手，别用
/// `MySqlPoolOptions::new()`——那会漏掉排序规则、UTC、`GROUP_CONCAT` 长度。
pub fn options() -> MySqlPoolOptions {
    MySqlPoolOptions::new().after_connect(|conn, _meta| Box::pin(prepare_session(conn)))
}

/// 连 OceanBase（MySQL 模式）。会话状态见 [`prepare_session`]。
pub async fn connect_mysql(
    database_url: &str,
    max_connections: Option<u32>,
) -> anyhow::Result<MySqlPool> {
    let max = max_connections.unwrap_or(DEFAULT_MAX_CONNECTIONS).max(2);
    let pool = options()
        .max_connections(max)
        .acquire_timeout(Duration::from_secs(10))
        .connect(database_url)
        .await?;
    tracing::info!(max_connections = max, "OceanBase 连接池已建立");
    Ok(pool)
}

pub async fn migrate(pool: &MySqlPool) -> anyhow::Result<()> {
    sqlx::migrate!("../../migrations").run(pool).await?;
    Ok(())
}

/// 在 OceanBase 上跑迁移。
///
/// `sqlx::migrate!` 的校验和与 PG 版迁移脚本绑定；迁移脚本重写（阶段 1）完成后
/// 才能真正在 OB 上跑通。
///
/// **sqlx 自带的迁移锁在 OB 上不能用**：MySQL 迁移器的 `lock()` 发的是
/// `SELECT GET_LOCK(?, -1)`，OB 实测报 `1235 Not supported feature or function`
/// （`RELEASE_LOCK` 同样）。所以这里关掉 `Migrator::locking`，换成下面那张抢占锁表。
pub async fn migrate_mysql(pool: &MySqlPool) -> anyhow::Result<()> {
    let mut migrator = sqlx::migrate!("../../migrations");
    migrator.locking = false;

    let mut conn = pool.acquire().await?;
    acquire_migration_lock(&mut conn).await?;
    // 迁移失败也要放锁，否则下一个实例会被自己的锁挡住
    let result = migrator.run_direct(&mut *conn).await;
    release_migration_lock(&mut conn).await.ok();
    result?;
    Ok(())
}

/// 迁移互斥锁：靠 `_sqlx_migrations_lock` 的主键抢占，而不是会话级锁。
///
/// OB 没有 `GET_LOCK`（见 [`migrate_mysql`]），也没有能在 DDL 期间存活的行锁
/// ——OB 的 DDL 会隐式提交，事务里那把行锁当场就丢了。所以退到"至多一个实例能抢到"，
/// 第二个实例等前一个放锁再抢——PG 的 `GET_LOCK` 本来就是阻塞等待，这里保持一致，
/// 否则同一库上的并发测试会把"等一会儿"误报成迁移失败。
///
/// 崩溃会留下陈旧锁行，所以每轮先清掉超过 [`LOCK_STALE_MINUTES`] 的。
const LOCK_STALE_MINUTES: i64 = 10;

/// 抢锁时多久看一次；锁只护住迁移本身，通常几秒内就放
const LOCK_RETRY: std::time::Duration = std::time::Duration::from_millis(100);

async fn acquire_migration_lock(conn: &mut sqlx::pool::PoolConnection<sqlx::MySql>) -> anyhow::Result<()> {
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS _sqlx_migrations_lock (
             id INT PRIMARY KEY,
             acquired_at DATETIME(6) NOT NULL
         )",
    )
    .execute(&mut **conn)
    .await?;
    loop {
        sqlx::query(&format!(
            "DELETE FROM _sqlx_migrations_lock
              WHERE id = 1 AND acquired_at < NOW(6) - INTERVAL {LOCK_STALE_MINUTES} MINUTE"
        ))
        .execute(&mut **conn)
        .await?;
        match sqlx::query("INSERT INTO _sqlx_migrations_lock (id, acquired_at) VALUES (1, NOW(6))")
            .execute(&mut **conn)
            .await
        {
            Ok(_) => return Ok(()),
            // 1062：主键冲突 = 别的实例正在迁移，等它放锁（或等锁行变陈旧）
            Err(sqlx::Error::Database(e)) if e.code().as_deref() == Some("23000") => {
                tokio::time::sleep(LOCK_RETRY).await;
            }
            Err(e) => {
                return Err(anyhow::anyhow!(
                    "拿不到迁移锁：另一个实例正在迁移，或上次迁移崩溃留下了锁行\
                     （{LOCK_STALE_MINUTES} 分钟后自动视为陈旧）。原始错误：{e}"
                ));
            }
        }
    }
}

async fn release_migration_lock(
    conn: &mut sqlx::pool::PoolConnection<sqlx::MySql>,
) -> anyhow::Result<()> {
    sqlx::query("DELETE FROM _sqlx_migrations_lock WHERE id = 1")
        .execute(&mut **conn)
        .await?;
    Ok(())
}

/// 唯一键冲突（1062）撞的是**哪个键**。
///
/// sqlx-mysql 不实现 `DatabaseError::constraint()`（恒为 `None`，那是 PG 驱动才有的），
/// 而 OB / MySQL 的消息形如
/// `Duplicate entry '…' for key 'oidc_identities_issuer_user_id_key'`，
/// 想按「撞的是哪个唯一键」分流只能自己从消息尾巴上取键名。
pub fn unique_key_name(db: &dyn sqlx::error::DatabaseError) -> Option<&str> {
    const MARKER: &str = "for key '";
    let message = db.message();
    let rest = &message[message.rfind(MARKER)? + MARKER.len()..];
    Some(&rest[..rest.find('\'')?])
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 唯一键里带 binary 列时，OB 的 1062 消息会混进**原始字节**——渲染随值而变：
    /// 有的字节被换成 `?`，有的原样漏出来，漏出来的那批就不是合法 UTF-8。sqlx 读错误包
    /// 必须按 lossy 解（`vendor/sqlx-mysql`），否则整包炸成 `Error::Io`，1062 连同
    /// `is_unique_violation()` 一起丢，去重 / 冲突语义在 OB 上直接失效。
    ///
    /// 键值取实测会漏原始字节的那一个（`c3a9e4b8…`），这样回归时真能撞上解码路径。
    #[tokio::test]
    async fn a_duplicate_on_a_binary_key_stays_a_unique_violation() {
        let Some(url) = crate::test_db::url() else {
            return;
        };
        let pool = crate::test_db::pool(&url).await.unwrap();
        let mut conn = pool.acquire().await.unwrap();
        // obproxy 不让建临时表（1235），只能建普通表，用完自己拆
        sqlx::query("DROP TABLE IF EXISTS _utopia_dup_probe")
            .execute(&mut *conn)
            .await
            .unwrap();
        sqlx::query(
            "CREATE TABLE _utopia_dup_probe (
                 k varbinary(32) NOT NULL,
                 v varchar(64) NOT NULL,
                 UNIQUE KEY uk (k, v)
             )",
        )
        .execute(&mut *conn)
        .await
        .unwrap();
        let key: Vec<u8> = vec![
            0xc3, 0xa9, 0xe4, 0xb8, 0xad, 0x7f, 0x6e, 0x5d, 0x4c, 0x3b, 0x2a, 0x19, 0x08, 0xf7,
            0xe6, 0xd5,
        ];
        let insert = "INSERT INTO _utopia_dup_probe (k, v) VALUES (?, 'sha256hex')";
        sqlx::query(insert)
            .bind(&key)
            .execute(&mut *conn)
            .await
            .unwrap();
        let err = sqlx::query(insert)
            .bind(&key)
            .execute(&mut *conn)
            .await
            .unwrap_err();
        sqlx::query("DROP TABLE _utopia_dup_probe")
            .execute(&mut *conn)
            .await
            .unwrap();
        let sqlx::Error::Database(db) = &err else {
            panic!("期望 1062 的数据库错误，拿到：{err:?}");
        };
        assert!(db.is_unique_violation(), "1062 应认成唯一键冲突：{err:?}");
        assert_eq!(unique_key_name(db.as_ref()), Some("uk"));
    }
}