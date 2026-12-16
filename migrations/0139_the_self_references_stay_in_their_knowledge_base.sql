-- 同表自指的四列不许跨库（0070 的 OB 形态补完）。
--
-- 0070 里同表自指（facts.supersedes / facts.from_statement_id /
-- relation_types.inverse_of / relation_types.sub_property_of）原本靠
-- `(kb_id, 列) REFERENCES 同表 (kb_id, id)` 的复合外键护，声明成 DEFERRABLE
-- INITIALLY DEFERRED——目标行可能在本事务后面才落。迁到 OB 时这一段只能降级：
-- OB 既没有 DEFERRABLE，也没有 `ON DELETE SET NULL (列清单)`（复合键的 SET NULL
-- 会把 kb_id 一起置空，撞上 NOT NULL 变成「删目标行直接报错」），于是四条约束
-- 都只剩单列外键 `(列) REFERENCES 同表 (id)`，**只管目标在不在，不管在哪个库**。
--
-- 结果是写入侧这四列在 OB 上是敞开的：直连库、脚本、手滑就能造出「本库的事实
-- 取代/出自别库的事实」「本库的关系把别库的关系当逆关系/子属性」。0138 补的
-- 28 条守卫按 0070 的触发器清单走，自指这四条不在清单里（PG 那边它们归外键），
-- 所以留到了这里。
--
-- 触发器只管「两端都在、却不在同一个库」；目标行根本不存在仍交给外键报错，
-- 与 0138 的分工一致。OB 的单列外键是立即检查的，所以本事务里「先引用、后落
-- 目标」的写法在 OB 上本来就不成立，这里不会额外收紧任何合法写入。
--
-- 幂等与命名照 0138：整份迁移作为一条多语句批提交，DDL 藏在字符串里交给预处理
-- 语句执行；触发器名以 `kbguard_` 打头，测试造存量坏行时按前缀整体摘掉再重放。

-- 事实：取代链与出处陈述都只能指向本库的事实（INSERT）
SET @sql := (SELECT IF(COUNT(*) = 0, 'CREATE TRIGGER kbguard_facts_self_same_kb_ins BEFORE INSERT ON facts FOR EACH ROW BEGIN IF NEW.supersedes IS NOT NULL AND EXISTS (SELECT 1 FROM facts tgt WHERE tgt.id = NEW.supersedes AND tgt.kb_id <> NEW.kb_id) THEN SIGNAL SQLSTATE ''45000'' SET MESSAGE_TEXT = ''a fact cannot supersede a fact from another knowledge base''; END IF; IF NEW.from_statement_id IS NOT NULL AND EXISTS (SELECT 1 FROM facts tgt WHERE tgt.id = NEW.from_statement_id AND tgt.kb_id <> NEW.kb_id) THEN SIGNAL SQLSTATE ''45000'' SET MESSAGE_TEXT = ''a fact cannot be derived from a statement in another knowledge base''; END IF; END', 'DO 0') FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA = DATABASE() AND TRIGGER_NAME = 'kbguard_facts_self_same_kb_ins');
PREPARE guard_stmt FROM @sql;
EXECUTE guard_stmt;
DEALLOCATE PREPARE guard_stmt;

-- 事实：取代链与出处陈述都只能指向本库的事实（UPDATE）
SET @sql := (SELECT IF(COUNT(*) = 0, 'CREATE TRIGGER kbguard_facts_self_same_kb_upd BEFORE UPDATE ON facts FOR EACH ROW BEGIN IF NEW.supersedes IS NOT NULL AND EXISTS (SELECT 1 FROM facts tgt WHERE tgt.id = NEW.supersedes AND tgt.kb_id <> NEW.kb_id) THEN SIGNAL SQLSTATE ''45000'' SET MESSAGE_TEXT = ''a fact cannot supersede a fact from another knowledge base''; END IF; IF NEW.from_statement_id IS NOT NULL AND EXISTS (SELECT 1 FROM facts tgt WHERE tgt.id = NEW.from_statement_id AND tgt.kb_id <> NEW.kb_id) THEN SIGNAL SQLSTATE ''45000'' SET MESSAGE_TEXT = ''a fact cannot be derived from a statement in another knowledge base''; END IF; END', 'DO 0') FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA = DATABASE() AND TRIGGER_NAME = 'kbguard_facts_self_same_kb_upd');
PREPARE guard_stmt FROM @sql;
EXECUTE guard_stmt;
DEALLOCATE PREPARE guard_stmt;

-- 关系：owl:inverseOf 与 rdfs:subPropertyOf 指向的关系必须同库（INSERT）
SET @sql := (SELECT IF(COUNT(*) = 0, 'CREATE TRIGGER kbguard_relation_types_self_same_kb_ins BEFORE INSERT ON relation_types FOR EACH ROW BEGIN IF NEW.inverse_of IS NOT NULL AND EXISTS (SELECT 1 FROM relation_types tgt WHERE tgt.id = NEW.inverse_of AND tgt.kb_id <> NEW.kb_id) THEN SIGNAL SQLSTATE ''45000'' SET MESSAGE_TEXT = ''a relation cannot take its inverse from another knowledge base''; END IF; IF NEW.sub_property_of IS NOT NULL AND EXISTS (SELECT 1 FROM relation_types tgt WHERE tgt.id = NEW.sub_property_of AND tgt.kb_id <> NEW.kb_id) THEN SIGNAL SQLSTATE ''45000'' SET MESSAGE_TEXT = ''a relation cannot take its super property from another knowledge base''; END IF; END', 'DO 0') FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA = DATABASE() AND TRIGGER_NAME = 'kbguard_relation_types_self_same_kb_ins');
PREPARE guard_stmt FROM @sql;
EXECUTE guard_stmt;
DEALLOCATE PREPARE guard_stmt;

-- 关系：owl:inverseOf 与 rdfs:subPropertyOf 指向的关系必须同库（UPDATE）
SET @sql := (SELECT IF(COUNT(*) = 0, 'CREATE TRIGGER kbguard_relation_types_self_same_kb_upd BEFORE UPDATE ON relation_types FOR EACH ROW BEGIN IF NEW.inverse_of IS NOT NULL AND EXISTS (SELECT 1 FROM relation_types tgt WHERE tgt.id = NEW.inverse_of AND tgt.kb_id <> NEW.kb_id) THEN SIGNAL SQLSTATE ''45000'' SET MESSAGE_TEXT = ''a relation cannot take its inverse from another knowledge base''; END IF; IF NEW.sub_property_of IS NOT NULL AND EXISTS (SELECT 1 FROM relation_types tgt WHERE tgt.id = NEW.sub_property_of AND tgt.kb_id <> NEW.kb_id) THEN SIGNAL SQLSTATE ''45000'' SET MESSAGE_TEXT = ''a relation cannot take its super property from another knowledge base''; END IF; END', 'DO 0') FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA = DATABASE() AND TRIGGER_NAME = 'kbguard_relation_types_self_same_kb_upd');
PREPARE guard_stmt FROM @sql;
EXECUTE guard_stmt;
DEALLOCATE PREPARE guard_stmt;
