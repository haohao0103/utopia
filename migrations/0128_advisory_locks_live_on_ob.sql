-- PG 的 pg_advisory_* 咨询锁在 OB 上没有对应物（GET_LOCK/RELEASE_LOCK 报 1235），
-- 用「锁表行锁」替代：一把锁一行，行锁的持有期就是锁的持有期，事务提交/回滚自动放锁。
--
-- 事务级锁（原 pg_advisory_xact_lock）：INSERT ... ON DUPLICATE KEY UPDATE 抢占行、
-- FOR UPDATE 持锁到事务结束，行一旦建出来就不再删——避免并发「删过期行 + 重插」的竞态。
-- 会话级锁（原 pg_try_advisory_lock，跟着连接跨事务持有）：行上多一列租约到期时刻，
-- 抢锁时顺手清掉过期的行；持锁期间由应用层续租，进程崩溃后租约到期自动可抢。
-- lock_key 是 SHA2(命名空间:键, 256)，与 PG 的 hashtext 一样接受极小的碰撞概率
CREATE TABLE advisory_locks (
    lock_key CHAR(64) PRIMARY KEY,
    -- NULL = 事务级锁（行常驻，靠行锁互斥）；非 NULL = 会话级锁的租约到期时刻
    lease_until TIMESTAMP(6) NULL,
    -- 会话级锁的持有者令牌（32 位 hex）：续租/放锁都认它。租约过期被别人抢走后，
    -- 旧持有者的 release 删不掉新持有者的行
    owner CHAR(32) NULL,
    acquired_at TIMESTAMP(6) NOT NULL DEFAULT NOW(6)
)