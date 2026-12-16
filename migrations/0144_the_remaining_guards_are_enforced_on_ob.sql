-- 剩下三条 [OB-TODO] 触发器的 OB 形态：两条「库归属不可过户」（0080 / 0109）、
-- 一条「一条边作废了，围着它的冲突就无题可裁」（0051）。
--
-- 0138 一次补齐了 28 条守卫，0080 的 name_vectors 与 0109 的
-- ontology_regression_cases 不在当时的清单里：这两张表的 kb_id 至今没人管——复合
-- 外键只管「目标在不在」，管不住 kb_id 被改，绕过应用层就能把一行搬到别库。照 0138
-- 的写法补上，名字同样以 `kbguard_` 打头（测试按该前缀整体摘守卫、整份重放装回）。
--
-- 0051 的冲突退场是另一回事：它不守库归属，守的是「一条边作废了，围着它的冲突就
-- 无题可裁；两边都活过来，冲突重新开着」。PG 那边由 facts 上的 AFTER UPDATE 触发器
-- 做，整段留成 [OB-TODO] 之后，OB 上作废一条事实既不会让开着的冲突退场、撤销作废也
-- 不会让它回来，而记录轴读的是 `status = 'open' OR resolved_at > T`——「T 时刻这道题
-- 还在不在」于是取决于此后有没有人碰过那一行。
--
-- OB 不支持 `UPDATE OF 列清单` 与 `WHEN (...)`：整表 UPDATE 都会唤醒它，判定搬进
-- 触发器体，只有 invalidated_at 真的变了才动手（`<=>` 是 NULL 安全相等）。事实上的
-- 其它更新（改置信度、补结束日期）多得多，这个触发器不该为它们干活。
--
-- 自读 facts 的边界（0140 记的是「UPDATE 自读同表不炸」，这一条在 0144 上重新量过，
-- 结论更严）：**触发器体里只要读主体表就报 1442**，与唤醒语句是不是 UPDATE、触发器
-- 是 BEFORE 还是 AFTER、读法是 `SELECT ... INTO` 还是标量子查询都无关——
--   1442 Can't update table 'facts' in stored function/trigger because it is
--   already used by statement which invoked this stored function/trigger
-- 撤销作废那一支要查「另一边现在还作废着吗」，正是读主体表；作废那一支只写
-- fact_conflicts，不读 facts，所以只有撤销那一支要绕。
--
-- 绕法照 0140 / 0141：把「这条事实作废了吗」抄一份到影子索引 fact_live_index，
-- 触发器只读这张影子表。影子索引由三条 AFTER 触发器跟着 facts 维护（插入 / 改作废
-- 时刻 / 删除），应用侧从不写它；这三条**不以 `kbguard_` 打头**，测试按该前缀整体摘
-- 守卫造存量坏行时它们必须留着。
--
-- 幂等：表用 IF NOT EXISTS，回填用 REPLACE INTO，触发器重名会被拒，按触发器名查过
-- 才建（0137 / 0138 的写法）。

-- =====================================================================
-- §1 名字向量：合并搬名字事实时向量跟着事实走（entity_id 能改），库不能（0080）
-- =====================================================================

SET @sql := (SELECT IF(COUNT(*) = 0, 'CREATE TRIGGER kbguard_name_vectors_keep_their_kb BEFORE UPDATE ON name_vectors FOR EACH ROW BEGIN IF NOT (NEW.kb_id <=> OLD.kb_id) THEN SIGNAL SQLSTATE ''45000'' SET MESSAGE_TEXT = ''the knowledge base of a name vector is not reassigned''; END IF; END', 'DO 0') FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA = DATABASE() AND TRIGGER_NAME = 'kbguard_name_vectors_keep_their_kb');
PREPARE guard_stmt FROM @sql;
EXECUTE guard_stmt;
DEALLOCATE PREPARE guard_stmt;

-- =====================================================================
-- §2 回归用例：例子跟着原陈述与目标属性走，库不能（0109）
-- =====================================================================

SET @sql := (SELECT IF(COUNT(*) = 0, 'CREATE TRIGGER kbguard_ontology_regression_cases_keep_their_kb BEFORE UPDATE ON ontology_regression_cases FOR EACH ROW BEGIN IF NOT (NEW.kb_id <=> OLD.kb_id) THEN SIGNAL SQLSTATE ''45000'' SET MESSAGE_TEXT = ''the knowledge base of a regression case is not reassigned''; END IF; END', 'DO 0') FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA = DATABASE() AND TRIGGER_NAME = 'kbguard_ontology_regression_cases_keep_their_kb');
PREPARE guard_stmt FROM @sql;
EXECUTE guard_stmt;
DEALLOCATE PREPARE guard_stmt;

-- =====================================================================
-- §3 冲突退场：作废让开着的冲突 withdrawn，撤销作废让两边都活着的冲突重新开着（0051）
-- =====================================================================

CREATE TABLE IF NOT EXISTS fact_live_index (
    row_id         BINARY(16) NOT NULL PRIMARY KEY,
    invalidated_at DATETIME(6) NULL
);

-- 影子索引：新增事实
SET @sql := (SELECT IF(COUNT(*) = 0, 'CREATE TRIGGER fact_live_index_after_insert AFTER INSERT ON facts FOR EACH ROW BEGIN INSERT INTO fact_live_index (row_id, invalidated_at) VALUES (NEW.id, NEW.invalidated_at) ON DUPLICATE KEY UPDATE invalidated_at = NEW.invalidated_at; END', 'DO 0') FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA = DATABASE() AND TRIGGER_NAME = 'fact_live_index_after_insert');
PREPARE index_stmt FROM @sql;
EXECUTE index_stmt;
DEALLOCATE PREPARE index_stmt;

-- 影子索引：事实的作废时刻变了
SET @sql := (SELECT IF(COUNT(*) = 0, 'CREATE TRIGGER fact_live_index_after_update AFTER UPDATE ON facts FOR EACH ROW BEGIN INSERT INTO fact_live_index (row_id, invalidated_at) VALUES (NEW.id, NEW.invalidated_at) ON DUPLICATE KEY UPDATE invalidated_at = NEW.invalidated_at; END', 'DO 0') FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA = DATABASE() AND TRIGGER_NAME = 'fact_live_index_after_update');
PREPARE index_stmt FROM @sql;
EXECUTE index_stmt;
DEALLOCATE PREPARE index_stmt;

-- 影子索引：事实没了
SET @sql := (SELECT IF(COUNT(*) = 0, 'CREATE TRIGGER fact_live_index_after_delete AFTER DELETE ON facts FOR EACH ROW BEGIN DELETE FROM fact_live_index WHERE row_id = OLD.id; END', 'DO 0') FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA = DATABASE() AND TRIGGER_NAME = 'fact_live_index_after_delete');
PREPARE index_stmt FROM @sql;
EXECUTE index_stmt;
DEALLOCATE PREPARE index_stmt;

-- 回填存量行（幂等：主键冲突就按当前作废时刻覆盖）
REPLACE INTO fact_live_index (row_id, invalidated_at) SELECT id, invalidated_at FROM facts;

-- 退场触发器：撤销那一支只读影子索引，并且把 NEW.id 自己排除在外——这一行的作废
-- 时刻就在 NEW 里，影子表里它新不新取决于两条 AFTER 触发器谁先醒，排除掉就不依赖
-- 唤醒顺序。
SET @sql := (SELECT IF(COUNT(*) = 0, 'CREATE TRIGGER facts_invalidation_follows_through_to_conflicts AFTER UPDATE ON facts FOR EACH ROW BEGIN IF NOT (NEW.invalidated_at <=> OLD.invalidated_at) THEN IF NEW.invalidated_at IS NOT NULL THEN UPDATE fact_conflicts SET status = ''withdrawn'', resolution = NULL, resolved_at = NEW.invalidated_at WHERE status = ''open'' AND (old_fact_id = NEW.id OR new_fact_id = NEW.id); ELSE UPDATE fact_conflicts SET status = ''open'', resolved_at = NULL WHERE status = ''withdrawn'' AND (old_fact_id = NEW.id OR new_fact_id = NEW.id) AND NOT EXISTS (SELECT 1 FROM fact_live_index f WHERE f.row_id IN (fact_conflicts.old_fact_id, fact_conflicts.new_fact_id) AND f.row_id <> NEW.id AND f.invalidated_at IS NOT NULL); END IF; END IF; END', 'DO 0') FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA = DATABASE() AND TRIGGER_NAME = 'facts_invalidation_follows_through_to_conflicts');
PREPARE guard_stmt FROM @sql;
EXECUTE guard_stmt;
DEALLOCATE PREPARE guard_stmt;