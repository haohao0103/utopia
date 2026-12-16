-- relation_types 的两条同表自指守卫也改读影子索引（OB 的 1442）。
--
-- 0139 装的 `kbguard_relation_types_self_same_kb_ins/upd` 在触发器体里直接 SELECT
-- relation_types 自己。0140 只把 facts 那两条搬上了影子索引，理由写的是「没有
-- `INSERT INTO relation_types ... SELECT ... FROM relation_types` 这种语句」——
-- 漏了两种：多行 `INSERT ... VALUES` 里后面的行引用前面的行，以及任何带
-- inverse_of / sub_property_of 的 UPDATE。触发语句只要用了 relation_types，
-- 守卫里那次读就当场报 1442（OB 连只读都算「update」），本该 45000 的越库拒绝
-- 变成了一个假阳性：越库没挡住多少，合法写入先炸一片。
--
-- 沿用 0140 的规矩：影子索引 relation_type_kb_index 只存 `(row_id, kb_id)`，由三条
-- AFTER 触发器跟着 relation_types 实时维护（同样**不以 `kbguard_` 打头**——测试造
-- 存量坏行时按该前缀整体摘守卫，索引必须留着），守卫只读它，应用侧从不写它。
--
-- 摘掉维护触发器后守卫会退化：目标行不在索引里就不比对库归属，只剩单列外键管
-- 「目标在不在」；与 0138/0139/0140 一样，它挡不住先 DROP TRIGGER 再改的人。
--
-- 幂等：表用 IF NOT EXISTS，回填用 REPLACE INTO；0139 那两条同名守卫先摘掉，
-- 再按读影子索引的新定义装回。

CREATE TABLE IF NOT EXISTS relation_type_kb_index (
    row_id BINARY(16) NOT NULL PRIMARY KEY,
    kb_id  BINARY(16) NOT NULL
);

-- 影子索引：新增关系
SET @sql := (SELECT IF(COUNT(*) = 0, 'CREATE TRIGGER relation_type_kb_index_after_insert AFTER INSERT ON relation_types FOR EACH ROW BEGIN INSERT INTO relation_type_kb_index (row_id, kb_id) VALUES (NEW.id, NEW.kb_id) ON DUPLICATE KEY UPDATE kb_id = NEW.kb_id; END', 'DO 0') FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA = DATABASE() AND TRIGGER_NAME = 'relation_type_kb_index_after_insert');
PREPARE index_stmt FROM @sql;
EXECUTE index_stmt;
DEALLOCATE PREPARE index_stmt;

-- 影子索引：关系换了库归属（0138 的守卫正常时 kb_id 不会动，这里只兜底）
SET @sql := (SELECT IF(COUNT(*) = 0, 'CREATE TRIGGER relation_type_kb_index_after_update AFTER UPDATE ON relation_types FOR EACH ROW BEGIN INSERT INTO relation_type_kb_index (row_id, kb_id) VALUES (NEW.id, NEW.kb_id) ON DUPLICATE KEY UPDATE kb_id = NEW.kb_id; END', 'DO 0') FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA = DATABASE() AND TRIGGER_NAME = 'relation_type_kb_index_after_update');
PREPARE index_stmt FROM @sql;
EXECUTE index_stmt;
DEALLOCATE PREPARE index_stmt;

-- 影子索引：关系没了
SET @sql := (SELECT IF(COUNT(*) = 0, 'CREATE TRIGGER relation_type_kb_index_after_delete AFTER DELETE ON relation_types FOR EACH ROW BEGIN DELETE FROM relation_type_kb_index WHERE row_id = OLD.id; END', 'DO 0') FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA = DATABASE() AND TRIGGER_NAME = 'relation_type_kb_index_after_delete');
PREPARE index_stmt FROM @sql;
EXECUTE index_stmt;
DEALLOCATE PREPARE index_stmt;

-- 回填存量行（幂等：主键冲突就按当前归属覆盖）
REPLACE INTO relation_type_kb_index (row_id, kb_id) SELECT id, kb_id FROM relation_types;

-- 关系：owl:inverseOf 与 rdfs:subPropertyOf 指向的关系必须同库（INSERT）
DROP TRIGGER IF EXISTS kbguard_relation_types_self_same_kb_ins;
SET @sql := (SELECT IF(COUNT(*) = 0, 'CREATE TRIGGER kbguard_relation_types_self_same_kb_ins BEFORE INSERT ON relation_types FOR EACH ROW BEGIN IF NEW.inverse_of IS NOT NULL AND EXISTS (SELECT 1 FROM relation_type_kb_index tgt WHERE tgt.row_id = NEW.inverse_of AND tgt.kb_id <> NEW.kb_id) THEN SIGNAL SQLSTATE ''45000'' SET MESSAGE_TEXT = ''a relation cannot take its inverse from another knowledge base''; END IF; IF NEW.sub_property_of IS NOT NULL AND EXISTS (SELECT 1 FROM relation_type_kb_index tgt WHERE tgt.row_id = NEW.sub_property_of AND tgt.kb_id <> NEW.kb_id) THEN SIGNAL SQLSTATE ''45000'' SET MESSAGE_TEXT = ''a relation cannot take its super property from another knowledge base''; END IF; END', 'DO 0') FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA = DATABASE() AND TRIGGER_NAME = 'kbguard_relation_types_self_same_kb_ins');
PREPARE guard_stmt FROM @sql;
EXECUTE guard_stmt;
DEALLOCATE PREPARE guard_stmt;

-- 关系：owl:inverseOf 与 rdfs:subPropertyOf 指向的关系必须同库（UPDATE）
DROP TRIGGER IF EXISTS kbguard_relation_types_self_same_kb_upd;
SET @sql := (SELECT IF(COUNT(*) = 0, 'CREATE TRIGGER kbguard_relation_types_self_same_kb_upd BEFORE UPDATE ON relation_types FOR EACH ROW BEGIN IF NEW.inverse_of IS NOT NULL AND EXISTS (SELECT 1 FROM relation_type_kb_index tgt WHERE tgt.row_id = NEW.inverse_of AND tgt.kb_id <> NEW.kb_id) THEN SIGNAL SQLSTATE ''45000'' SET MESSAGE_TEXT = ''a relation cannot take its inverse from another knowledge base''; END IF; IF NEW.sub_property_of IS NOT NULL AND EXISTS (SELECT 1 FROM relation_type_kb_index tgt WHERE tgt.row_id = NEW.sub_property_of AND tgt.kb_id <> NEW.kb_id) THEN SIGNAL SQLSTATE ''45000'' SET MESSAGE_TEXT = ''a relation cannot take its super property from another knowledge base''; END IF; END', 'DO 0') FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA = DATABASE() AND TRIGGER_NAME = 'kbguard_relation_types_self_same_kb_upd');
PREPARE guard_stmt FROM @sql;
EXECUTE guard_stmt;
DEALLOCATE PREPARE guard_stmt;