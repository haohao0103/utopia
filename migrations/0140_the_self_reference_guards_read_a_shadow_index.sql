-- facts 的两条自引用守卫改读影子索引（OB 的 1442）。
--
-- 0139 的 `kbguard_facts_self_same_kb_ins/upd` 在触发器体里直接 SELECT facts 自己。
-- OB 的 1442 比 MySQL 更严：只要调用语句也用了 facts，守卫里这次读就当场报
--   1442 Can't update table 'facts' in stored function/trigger because it is
--   already used by statement which invoked this stored function/trigger
-- ——连只读都算「update」。而 temporal.rs 里三条「作废旧行、生成带新 id 的修正副本」
-- 正是 `INSERT INTO facts ... SELECT ... FROM facts`，修一条事实的区间就炸一条。
--
-- 实测的边界（全部在 OB 4.3.5.6 上跑过）：
--   * INSERT..SELECT 源表 = 触发器自读表 → 炸；经视图、经派生表同样炸；
--     AFTER 触发器、自读包进存储函数都绕不开；
--   * UPDATE 自读同表 → 不炸；跨表读 → 不炸；VALUES 里的标量子查询 → 不炸。
--
-- 绕法：把「这行事实属于哪个库」抄一份到 fact_kb_index，守卫只读这张影子表，
-- 不再碰 facts——调用语句用没用 facts 就不相干了。守卫的触发时机、名字与报错文案
-- 一字不改，所以按 `kbguard_` 前缀摘/重放守卫的测试照旧。
--
-- 为什么不走复合外键：PG 那边这四条约束本来是 `(kb_id, 列) REFERENCES 同表 (kb_id, id)`，
-- 可 OB 拒绝建自引用的复合外键（1215，单列自引用可以）。
-- 为什么不改应用侧：`INSERT..SELECT` 自读 facts 的语句不止 temporal.rs 三条，
-- utopia-server 的测试 SQL 里还有四处，DB 侧一次改完。
--
-- 影子索引由三条 AFTER 触发器跟着 facts 维护（插入 / 改库 / 删除），应用侧从不写它。
-- 这三条**不以 `kbguard_` 打头**：测试造存量坏行时按该前缀整体摘守卫，影子索引必须留着。
-- 摘掉这三条维护触发器后守卫会退化——目标行不在索引里就不比对库归属，只剩外键管
-- 「目标在不在」；与 0138/0139 一样，它挡不住先 DROP TRIGGER 再改的人。
--
-- 幂等：表用 IF NOT EXISTS，回填用 REPLACE INTO，触发器照 0138/0139 藏在字符串里
-- 先查 information_schema；0139 那两条同名守卫先摘掉再按新定义装回。
-- relation_types 的两条自引用守卫不动：没有 `INSERT INTO relation_types ... SELECT
-- ... FROM relation_types` 这种语句，守卫读自己那张表不触发 1442。

CREATE TABLE IF NOT EXISTS fact_kb_index (
    row_id BINARY(16) NOT NULL PRIMARY KEY,
    kb_id  BINARY(16) NOT NULL
);

-- 影子索引：新增事实
SET @sql := (SELECT IF(COUNT(*) = 0, 'CREATE TRIGGER fact_kb_index_after_insert AFTER INSERT ON facts FOR EACH ROW BEGIN INSERT INTO fact_kb_index (row_id, kb_id) VALUES (NEW.id, NEW.kb_id) ON DUPLICATE KEY UPDATE kb_id = NEW.kb_id; END', 'DO 0') FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA = DATABASE() AND TRIGGER_NAME = 'fact_kb_index_after_insert');
PREPARE index_stmt FROM @sql;
EXECUTE index_stmt;
DEALLOCATE PREPARE index_stmt;

-- 影子索引：事实换了库归属（0138 的守卫正常时 kb_id 不会动，这里只兜底）
SET @sql := (SELECT IF(COUNT(*) = 0, 'CREATE TRIGGER fact_kb_index_after_update AFTER UPDATE ON facts FOR EACH ROW BEGIN INSERT INTO fact_kb_index (row_id, kb_id) VALUES (NEW.id, NEW.kb_id) ON DUPLICATE KEY UPDATE kb_id = NEW.kb_id; END', 'DO 0') FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA = DATABASE() AND TRIGGER_NAME = 'fact_kb_index_after_update');
PREPARE index_stmt FROM @sql;
EXECUTE index_stmt;
DEALLOCATE PREPARE index_stmt;

-- 影子索引：事实没了
SET @sql := (SELECT IF(COUNT(*) = 0, 'CREATE TRIGGER fact_kb_index_after_delete AFTER DELETE ON facts FOR EACH ROW BEGIN DELETE FROM fact_kb_index WHERE row_id = OLD.id; END', 'DO 0') FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA = DATABASE() AND TRIGGER_NAME = 'fact_kb_index_after_delete');
PREPARE index_stmt FROM @sql;
EXECUTE index_stmt;
DEALLOCATE PREPARE index_stmt;

-- 回填存量行（幂等：主键冲突就按当前归属覆盖）
REPLACE INTO fact_kb_index (row_id, kb_id) SELECT id, kb_id FROM facts;

-- 事实：取代链与出处陈述都只能指向本库的事实（INSERT）
DROP TRIGGER IF EXISTS kbguard_facts_self_same_kb_ins;
SET @sql := (SELECT IF(COUNT(*) = 0, 'CREATE TRIGGER kbguard_facts_self_same_kb_ins BEFORE INSERT ON facts FOR EACH ROW BEGIN IF NEW.supersedes IS NOT NULL AND EXISTS (SELECT 1 FROM fact_kb_index tgt WHERE tgt.row_id = NEW.supersedes AND tgt.kb_id <> NEW.kb_id) THEN SIGNAL SQLSTATE ''45000'' SET MESSAGE_TEXT = ''a fact cannot supersede a fact from another knowledge base''; END IF; IF NEW.from_statement_id IS NOT NULL AND EXISTS (SELECT 1 FROM fact_kb_index tgt WHERE tgt.row_id = NEW.from_statement_id AND tgt.kb_id <> NEW.kb_id) THEN SIGNAL SQLSTATE ''45000'' SET MESSAGE_TEXT = ''a fact cannot be derived from a statement in another knowledge base''; END IF; END', 'DO 0') FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA = DATABASE() AND TRIGGER_NAME = 'kbguard_facts_self_same_kb_ins');
PREPARE guard_stmt FROM @sql;
EXECUTE guard_stmt;
DEALLOCATE PREPARE guard_stmt;

-- 事实：取代链与出处陈述都只能指向本库的事实（UPDATE）
DROP TRIGGER IF EXISTS kbguard_facts_self_same_kb_upd;
SET @sql := (SELECT IF(COUNT(*) = 0, 'CREATE TRIGGER kbguard_facts_self_same_kb_upd BEFORE UPDATE ON facts FOR EACH ROW BEGIN IF NEW.supersedes IS NOT NULL AND EXISTS (SELECT 1 FROM fact_kb_index tgt WHERE tgt.row_id = NEW.supersedes AND tgt.kb_id <> NEW.kb_id) THEN SIGNAL SQLSTATE ''45000'' SET MESSAGE_TEXT = ''a fact cannot supersede a fact from another knowledge base''; END IF; IF NEW.from_statement_id IS NOT NULL AND EXISTS (SELECT 1 FROM fact_kb_index tgt WHERE tgt.row_id = NEW.from_statement_id AND tgt.kb_id <> NEW.kb_id) THEN SIGNAL SQLSTATE ''45000'' SET MESSAGE_TEXT = ''a fact cannot be derived from a statement in another knowledge base''; END IF; END', 'DO 0') FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA = DATABASE() AND TRIGGER_NAME = 'kbguard_facts_self_same_kb_upd');
PREPARE guard_stmt FROM @sql;
EXECUTE guard_stmt;
DEALLOCATE PREPARE guard_stmt;