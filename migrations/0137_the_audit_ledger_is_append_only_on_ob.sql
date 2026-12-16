-- 审计台账只增不改（0007 的 OB 形态）。
--
-- 0007 在 PG 上给 audit_events 挂了三道触发器：UPDATE、DELETE 一律 SIGNAL，TRUNCATE 也拦。
-- 迁到 OB 时整段留成了 [OB-TODO] 注释，于是台账在库里成了「谁都能改」：应用层本来就只写
-- INSERT，但绕过应用的那条路（直连库、脚本、手滑）没有任何东西挡着。
--
-- OB 4.3.5.6 的行级 BEFORE UPDATE / BEFORE DELETE 触发器加 SIGNAL 可用（实测返回 1644，
-- 仓库里 review_conflict_tests 早就在用这个组合），所以前两道在这里补上。触发器体故意写成
-- 单语句（不带 BEGIN/END、串里没有分号）：迁移文件是整段交给服务端执行的，体内有分号会被
-- 当成语句边界拆开。
--
-- TRUNCATE 这一道补不了，边界如实记在这里：
--   * OB 不支持 BEFORE TRUNCATE 语句级触发器（CREATE TRIGGER ... BEFORE TRUNCATE 报 1064），
--     TRUNCATE 会静默执行成功，行级触发器也不触发；
--   * MySQL 语系里 TRUNCATE 要的是 DROP 权限，而当前部署的应用身份是库级 ALL PRIVILEGES、
--     没有 GRANT OPTION（表级 REVOKE 报 1142），迁移里改不动权限面。
-- 要在 DB 层堵住 TRUNCATE，只能由 DBA 侧换一个对 audit_events 没有 DROP 权限的身份（0010 的
-- 受限角色在 OB 上至今仍是 [OB-TODO]）。在那之前 TRUNCATE 靠运维纪律，不靠库。
--
-- 幂等：触发器重名会被拒，而迁移要能重放（测试库会跑两遍）。照 0099 的写法，查
-- information_schema.TRIGGERS 挑出该跑的那条语句，再交给预处理语句执行。
SET @sql := (SELECT IF(COUNT(*) = 0,
                      'CREATE TRIGGER audit_events_no_update BEFORE UPDATE ON audit_events FOR EACH ROW SIGNAL SQLSTATE ''45000'' SET MESSAGE_TEXT = ''audit_events is append-only (attempted UPDATE)''',
                      'DO 0')
               FROM information_schema.TRIGGERS
              WHERE TRIGGER_SCHEMA = DATABASE() AND TRIGGER_NAME = 'audit_events_no_update');
PREPARE audit_events_no_update_stmt FROM @sql;
EXECUTE audit_events_no_update_stmt;
DEALLOCATE PREPARE audit_events_no_update_stmt;

SET @sql := (SELECT IF(COUNT(*) = 0,
                      'CREATE TRIGGER audit_events_no_delete BEFORE DELETE ON audit_events FOR EACH ROW SIGNAL SQLSTATE ''45000'' SET MESSAGE_TEXT = ''audit_events is append-only (attempted DELETE)''',
                      'DO 0')
               FROM information_schema.TRIGGERS
              WHERE TRIGGER_SCHEMA = DATABASE() AND TRIGGER_NAME = 'audit_events_no_delete');
PREPARE audit_events_no_delete_stmt FROM @sql;
EXECUTE audit_events_no_delete_stmt;
DEALLOCATE PREPARE audit_events_no_delete_stmt;