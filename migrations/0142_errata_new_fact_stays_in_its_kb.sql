-- 勘误动作指向的那条新事实也必须同库（0091 在 OB 上漏掉的唯一一条边）。
--
-- 0091 把 errata_actions 的六条引用列全换成了带 kb_id 的复合外键，只有
-- new_fact_id 例外：它要 `ON DELETE SET NULL`，而 OB 没有 PG15 的「SET NULL
-- 限定到引用列」语法——复合外键上挂 SET NULL 会把 kb_id 一起置空，而 kb_id 是
-- NOT NULL。于是这条边在 OB 上只剩单列外键管「目标在不在」，「目标是不是同库」
-- 没人管：别库的事实 id 可以直接写进 new_fact_id，导出时铸成一条指向别库事实的
-- IRI。体检文件里 `errata.new_fact` 那一支一直在查它，写入侧却从没拦住过。
--
-- 补一条读影子索引的守卫。读 fact_kb_index 而不是 facts：勘误的写入路径会碰
-- facts（INSERT ... SELECT 取事实），触发器里再读 facts 就是 1442。fact_kb_index
-- 由 0140 的三条 AFTER 触发器实时维护，这里只读不写。
--
-- 与 0138/0139/0140/0141 一样：摘掉维护触发器后守卫会退化（目标不在索引里就不
-- 比对库归属，只剩单列外键管「目标在不在」），挡不住先 DROP TRIGGER 再改的人。
--
-- 幂等：按触发器名查过才建。

SET @sql := (SELECT IF(COUNT(*) = 0, 'CREATE TRIGGER kbguard_errata_actions_new_fact_ins BEFORE INSERT ON errata_actions FOR EACH ROW BEGIN IF NEW.new_fact_id IS NOT NULL AND EXISTS (SELECT 1 FROM fact_kb_index tgt WHERE tgt.row_id = NEW.new_fact_id AND tgt.kb_id <> NEW.kb_id) THEN SIGNAL SQLSTATE ''45000'' SET MESSAGE_TEXT = ''an errata action cannot point at a fact from another knowledge base''; END IF; END', 'DO 0') FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA = DATABASE() AND TRIGGER_NAME = 'kbguard_errata_actions_new_fact_ins');
PREPARE guard_stmt FROM @sql;
EXECUTE guard_stmt;
DEALLOCATE PREPARE guard_stmt;

SET @sql := (SELECT IF(COUNT(*) = 0, 'CREATE TRIGGER kbguard_errata_actions_new_fact_upd BEFORE UPDATE ON errata_actions FOR EACH ROW BEGIN IF NEW.new_fact_id IS NOT NULL AND EXISTS (SELECT 1 FROM fact_kb_index tgt WHERE tgt.row_id = NEW.new_fact_id AND tgt.kb_id <> NEW.kb_id) THEN SIGNAL SQLSTATE ''45000'' SET MESSAGE_TEXT = ''an errata action cannot point at a fact from another knowledge base''; END IF; END', 'DO 0') FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA = DATABASE() AND TRIGGER_NAME = 'kbguard_errata_actions_new_fact_upd');
PREPARE guard_stmt FROM @sql;
EXECUTE guard_stmt;
DEALLOCATE PREPARE guard_stmt;