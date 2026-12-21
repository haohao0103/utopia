-- OB 平替 PG 收尾（O-4 / O-7 / O-8 / O-9）。
--
-- 本迁移不改任何表、索引、触发器或权限，只做一次只读自检并返回当前部署的收口状态，
-- 可重放。所有结构性守卫已在前序迁移落地：0137（审计台账 append-only）、
-- 0138–0142/0144（跨库与自引用守卫）、0139–0141（影子索引）、0149（向量级联删除 4016）。
--
-- O-4 历史注释保留清单：
--   sqlx::migrate! 内嵌迁移全文并计算 SHA384 校验和；已应用迁移改一个注释字节也会在
--   存量部署启动时触发 VersionMismatch。因此不原地修改已应用迁移，[OB-TODO] 原文注释
--   按文件保留：36 个已应用迁移文件、共 1129 处（完整文件与计数清单见
--   docs/plan/OB迁移收尾遗漏清单.md §2 O-4）。每条被注释掉的 PG 写法的 OB 等价结论，
--   都在对应新迁移的注释里（0137 起）或该清单中；PG 原文由 git 历史兜底。
--
-- O-7 / O-8 受限角色与审计 TRUNCATE 敞口：
--   OB 不支持 BEFORE TRUNCATE 触发器；当前应用身份是库级 ALL PRIVILEGES、无 GRANT OPTION，
--   表级 REVOKE 报 1142，也没有 CREATE USER / CREATE ROLE 权限，所以迁移侧无法自行创建
--   0010 的 utopia_app 受限角色。要在 DB 层堵住 TRUNCATE，由 DBA 侧手动完成：
--     1. 以租户管理员创建运行时受限账号（不授予 DROP / ALTER / TRIGGER / GRANT OPTION）；
--     2. 除 audit_events 外，业务表授 SELECT, INSERT, UPDATE, DELETE；
--        audit_events 只授 SELECT, INSERT（UPDATE/DELETE 另有 0137 触发器兜底）；
--     3. 把 UTOPIA_DATABASE_URL 指向该受限账号，迁移身份继续用 UTOPIA_MIGRATION_URL
--        （见 .env.example 与 docker/init-app-role.sh 的本地示例）。
--   本迁移只检查当前执行身份是否具备自行收口的能力，不阻断迁移。
--
-- O-9 自引用边语义：
--   PG 的 DEFERRABLE INITIALLY DEFERRED 在 OB 上降级为「单列 FK + 影子索引触发器」。
--   表上存在 AFTER 行触发器时，OB 会把外键检查从语句末尾降为逐行即时检查，因此 PG 的
--   「先引用、后落目标」在 OB 上自然不成立；合法写入不受影响，边界已由
--   crates/utopia-store/tests/store/a_forward_reference_is_judged_at_commit.rs 的 6 条测试钉死。

SELECT
    CURRENT_USER() AS `current_identity`,
    CASE
        WHEN EXISTS (
            SELECT 1
              FROM information_schema.USER_PRIVILEGES
             WHERE GRANTEE = CONCAT(
                       '''', SUBSTRING_INDEX(CURRENT_USER(), '@', 1),
                       '''@''', SUBSTRING_INDEX(CURRENT_USER(), '@', -1), '''')
               AND PRIVILEGE_TYPE IN ('CREATE USER', 'CREATE ROLE')
        ) THEN 'CAN_CREATE_RESTRICTED_ROLE: create utopia_app and point UTOPIA_DATABASE_URL at it'
        ELSE 'DBA_ACTION_REQUIRED: current identity cannot create utopia_app; see migration 0150 comments'
    END AS `restricted_role_check`,
    CASE
        WHEN EXISTS (
            SELECT 1
              FROM information_schema.SCHEMA_PRIVILEGES
             WHERE GRANTEE = CONCAT(
                       '''', SUBSTRING_INDEX(CURRENT_USER(), '@', 1),
                       '''@''', SUBSTRING_INDEX(CURRENT_USER(), '@', -1), '''')
               AND TABLE_SCHEMA = DATABASE()
               AND PRIVILEGE_TYPE = 'DROP'
        ) THEN 'OPEN: current identity holds DROP on this schema and can TRUNCATE audit_events; move runtime to a DML-only identity'
        ELSE 'CLOSED: current identity has no DROP on this schema; TRUNCATE audit_events is denied'
    END AS `audit_truncate_check`;