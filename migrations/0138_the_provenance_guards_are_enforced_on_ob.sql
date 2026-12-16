-- 出处与规则面的引用不许跨库、库归属不许过户（0070 / 0091 / 0121 的 OB 形态）。
--
-- 0070 与 0091 把「引用边两端必须同库」拆成两层：两端都带 kb_id 的边用复合外键护
-- （那部分迁到 OB 时已经照着建了），**归属不在引用行自己身上**的边只能靠触发器
-- ——父行不存在交给外键报错，触发器只管「都存在、却不在同一个库」。这些边连同
-- 「kb 不可过户」整段留成了 [OB-TODO]，于是写入侧在 OB 上是敞开的：绕过应用层
-- （直连库、脚本、手滑）就能造出越库引用，导出侧的两层校验是最后一道。
--
-- 这里把 28 条触发器一次补齐：11 张引用表的同库守卫（INSERT / UPDATE 各一道，
-- OB 不支持 `BEFORE INSERT OR UPDATE`，也不支持 `UPDATE OF 列清单`，所以按事件
-- 拆开、UPDATE 不带列清单——kb 与引用列之外的 UPDATE 唤醒它也只是白跑一次判定）
-- 加 17 张 kb 表的不可过户。
--
-- 触发器体写成完整的 BEGIN ... END 块：OB 4.3.5.6 实测支持块体里的 IF / SIGNAL
-- （越库写入返回 1644），0137 那种「单语句、串里没有分号」的写法只是保守，块体
-- 在这里完全可用——整份迁移是作为一条多语句批交给服务端的，服务端自己认得
-- CREATE TRIGGER 的 BEGIN ... END，体内分号不会被当成语句边界。
--
-- 幂等：触发器重名会被拒，而迁移要能重放（测试库会跑两遍）。照 0137 / 0099 的
-- 写法，查 information_schema.TRIGGERS 挑出该跑的那条语句，再交给预处理语句
-- 执行——DDL 整段藏在字符串里，谁来切语句都切不坏它。
--
-- 命名：全部以 `kbguard_` 打头。测试要造「0070 之前备份恢复进来的存量坏行」，
-- 而 OB 没有 PG 的 `session_replication_role`，只能按这个前缀把守卫整体摘掉、
-- 造完行再整份重放本文件装回去。

-- =====================================================================
-- §1 引用边的同库守卫：归属按父行的 kb 判
-- =====================================================================

-- 证据行：段落、冗余文档指针必须与所属事实同库
SET @sql := (SELECT IF(COUNT(*) = 0, 'CREATE TRIGGER kbguard_fact_evidence_same_kb_ins BEFORE INSERT ON fact_evidence FOR EACH ROW BEGIN IF EXISTS (SELECT 1 FROM facts own JOIN chunks tgt ON tgt.id = NEW.chunk_id WHERE own.id = NEW.fact_id AND tgt.kb_id <> own.kb_id) THEN SIGNAL SQLSTATE ''45000'' SET MESSAGE_TEXT = ''fact_evidence cannot pair a fact with a chunk across knowledge bases''; END IF; IF NEW.document_id IS NOT NULL AND EXISTS (SELECT 1 FROM facts own JOIN documents tgt ON tgt.id = NEW.document_id WHERE own.id = NEW.fact_id AND tgt.kb_id <> own.kb_id) THEN SIGNAL SQLSTATE ''45000'' SET MESSAGE_TEXT = ''fact_evidence cannot point at a document across knowledge bases''; END IF; END', 'DO 0') FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA = DATABASE() AND TRIGGER_NAME = 'kbguard_fact_evidence_same_kb_ins');
PREPARE guard_stmt FROM @sql;
EXECUTE guard_stmt;
DEALLOCATE PREPARE guard_stmt;

SET @sql := (SELECT IF(COUNT(*) = 0, 'CREATE TRIGGER kbguard_fact_evidence_same_kb_upd BEFORE UPDATE ON fact_evidence FOR EACH ROW BEGIN IF EXISTS (SELECT 1 FROM facts own JOIN chunks tgt ON tgt.id = NEW.chunk_id WHERE own.id = NEW.fact_id AND tgt.kb_id <> own.kb_id) THEN SIGNAL SQLSTATE ''45000'' SET MESSAGE_TEXT = ''fact_evidence cannot pair a fact with a chunk across knowledge bases''; END IF; IF NEW.document_id IS NOT NULL AND EXISTS (SELECT 1 FROM facts own JOIN documents tgt ON tgt.id = NEW.document_id WHERE own.id = NEW.fact_id AND tgt.kb_id <> own.kb_id) THEN SIGNAL SQLSTATE ''45000'' SET MESSAGE_TEXT = ''fact_evidence cannot point at a document across knowledge bases''; END IF; END', 'DO 0') FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA = DATABASE() AND TRIGGER_NAME = 'kbguard_fact_evidence_same_kb_upd');
PREPARE guard_stmt FROM @sql;
EXECUTE guard_stmt;
DEALLOCATE PREPARE guard_stmt;

-- 证明树：前提（断言或派生）必须与结论同库
SET @sql := (SELECT IF(COUNT(*) = 0, 'CREATE TRIGGER kbguard_fact_derivations_same_kb_ins BEFORE INSERT ON fact_derivations FOR EACH ROW BEGIN IF NEW.premise_fact_id IS NOT NULL AND EXISTS (SELECT 1 FROM derived_facts own JOIN facts tgt ON tgt.id = NEW.premise_fact_id WHERE own.id = NEW.derived_fact_id AND tgt.kb_id <> own.kb_id) THEN SIGNAL SQLSTATE ''45000'' SET MESSAGE_TEXT = ''derivation premise fact cannot live outside the knowledge base of its derived fact''; END IF; IF NEW.premise_derived_id IS NOT NULL AND EXISTS (SELECT 1 FROM derived_facts own JOIN derived_facts tgt ON tgt.id = NEW.premise_derived_id WHERE own.id = NEW.derived_fact_id AND tgt.kb_id <> own.kb_id) THEN SIGNAL SQLSTATE ''45000'' SET MESSAGE_TEXT = ''derivation premise cannot live outside the knowledge base of its derived fact''; END IF; END', 'DO 0') FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA = DATABASE() AND TRIGGER_NAME = 'kbguard_fact_derivations_same_kb_ins');
PREPARE guard_stmt FROM @sql;
EXECUTE guard_stmt;
DEALLOCATE PREPARE guard_stmt;

SET @sql := (SELECT IF(COUNT(*) = 0, 'CREATE TRIGGER kbguard_fact_derivations_same_kb_upd BEFORE UPDATE ON fact_derivations FOR EACH ROW BEGIN IF NEW.premise_fact_id IS NOT NULL AND EXISTS (SELECT 1 FROM derived_facts own JOIN facts tgt ON tgt.id = NEW.premise_fact_id WHERE own.id = NEW.derived_fact_id AND tgt.kb_id <> own.kb_id) THEN SIGNAL SQLSTATE ''45000'' SET MESSAGE_TEXT = ''derivation premise fact cannot live outside the knowledge base of its derived fact''; END IF; IF NEW.premise_derived_id IS NOT NULL AND EXISTS (SELECT 1 FROM derived_facts own JOIN derived_facts tgt ON tgt.id = NEW.premise_derived_id WHERE own.id = NEW.derived_fact_id AND tgt.kb_id <> own.kb_id) THEN SIGNAL SQLSTATE ''45000'' SET MESSAGE_TEXT = ''derivation premise cannot live outside the knowledge base of its derived fact''; END IF; END', 'DO 0') FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA = DATABASE() AND TRIGGER_NAME = 'kbguard_fact_derivations_same_kb_upd');
PREPARE guard_stmt FROM @sql;
EXECUTE guard_stmt;
DEALLOCATE PREPARE guard_stmt;

-- 边上的属性：属性类型与实体值都必须与所属事实同库
SET @sql := (SELECT IF(COUNT(*) = 0, 'CREATE TRIGGER kbguard_fact_qualifiers_same_kb_ins BEFORE INSERT ON fact_qualifiers FOR EACH ROW BEGIN IF EXISTS (SELECT 1 FROM facts own JOIN relation_types tgt ON tgt.id = NEW.qualifier_type_id WHERE own.id = NEW.fact_id AND tgt.kb_id <> own.kb_id) THEN SIGNAL SQLSTATE ''45000'' SET MESSAGE_TEXT = ''qualifier type cannot live outside the knowledge base of its fact''; END IF; IF NEW.entity_id IS NOT NULL AND EXISTS (SELECT 1 FROM facts own JOIN entities tgt ON tgt.id = NEW.entity_id WHERE own.id = NEW.fact_id AND tgt.kb_id <> own.kb_id) THEN SIGNAL SQLSTATE ''45000'' SET MESSAGE_TEXT = ''qualifier entity cannot live outside the knowledge base of its fact''; END IF; END', 'DO 0') FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA = DATABASE() AND TRIGGER_NAME = 'kbguard_fact_qualifiers_same_kb_ins');
PREPARE guard_stmt FROM @sql;
EXECUTE guard_stmt;
DEALLOCATE PREPARE guard_stmt;

SET @sql := (SELECT IF(COUNT(*) = 0, 'CREATE TRIGGER kbguard_fact_qualifiers_same_kb_upd BEFORE UPDATE ON fact_qualifiers FOR EACH ROW BEGIN IF EXISTS (SELECT 1 FROM facts own JOIN relation_types tgt ON tgt.id = NEW.qualifier_type_id WHERE own.id = NEW.fact_id AND tgt.kb_id <> own.kb_id) THEN SIGNAL SQLSTATE ''45000'' SET MESSAGE_TEXT = ''qualifier type cannot live outside the knowledge base of its fact''; END IF; IF NEW.entity_id IS NOT NULL AND EXISTS (SELECT 1 FROM facts own JOIN entities tgt ON tgt.id = NEW.entity_id WHERE own.id = NEW.fact_id AND tgt.kb_id <> own.kb_id) THEN SIGNAL SQLSTATE ''45000'' SET MESSAGE_TEXT = ''qualifier entity cannot live outside the knowledge base of its fact''; END IF; END', 'DO 0') FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA = DATABASE() AND TRIGGER_NAME = 'kbguard_fact_qualifiers_same_kb_upd');
PREPARE guard_stmt FROM @sql;
EXECUTE guard_stmt;
DEALLOCATE PREPARE guard_stmt;

-- 类层级：父类必须与子类同库
SET @sql := (SELECT IF(COUNT(*) = 0, 'CREATE TRIGGER kbguard_entity_type_parents_same_kb_ins BEFORE INSERT ON entity_type_parents FOR EACH ROW BEGIN IF EXISTS (SELECT 1 FROM entity_types own JOIN entity_types tgt ON tgt.id = NEW.parent_id WHERE own.id = NEW.child_id AND tgt.kb_id <> own.kb_id) THEN SIGNAL SQLSTATE ''45000'' SET MESSAGE_TEXT = ''class cannot parent a class across knowledge bases''; END IF; END', 'DO 0') FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA = DATABASE() AND TRIGGER_NAME = 'kbguard_entity_type_parents_same_kb_ins');
PREPARE guard_stmt FROM @sql;
EXECUTE guard_stmt;
DEALLOCATE PREPARE guard_stmt;

SET @sql := (SELECT IF(COUNT(*) = 0, 'CREATE TRIGGER kbguard_entity_type_parents_same_kb_upd BEFORE UPDATE ON entity_type_parents FOR EACH ROW BEGIN IF EXISTS (SELECT 1 FROM entity_types own JOIN entity_types tgt ON tgt.id = NEW.parent_id WHERE own.id = NEW.child_id AND tgt.kb_id <> own.kb_id) THEN SIGNAL SQLSTATE ''45000'' SET MESSAGE_TEXT = ''class cannot parent a class across knowledge bases''; END IF; END', 'DO 0') FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA = DATABASE() AND TRIGGER_NAME = 'kbguard_entity_type_parents_same_kb_upd');
PREPARE guard_stmt FROM @sql;
EXECUTE guard_stmt;
DEALLOCATE PREPARE guard_stmt;

-- 关系的 domain / range：类必须与关系同库
SET @sql := (SELECT IF(COUNT(*) = 0, 'CREATE TRIGGER kbguard_relation_type_domains_same_kb_ins BEFORE INSERT ON relation_type_domains FOR EACH ROW BEGIN IF EXISTS (SELECT 1 FROM relation_types own JOIN entity_types tgt ON tgt.id = NEW.entity_type_id WHERE own.id = NEW.relation_type_id AND tgt.kb_id <> own.kb_id) THEN SIGNAL SQLSTATE ''45000'' SET MESSAGE_TEXT = ''relation domain cannot name a class outside the knowledge base of the relation''; END IF; END', 'DO 0') FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA = DATABASE() AND TRIGGER_NAME = 'kbguard_relation_type_domains_same_kb_ins');
PREPARE guard_stmt FROM @sql;
EXECUTE guard_stmt;
DEALLOCATE PREPARE guard_stmt;

SET @sql := (SELECT IF(COUNT(*) = 0, 'CREATE TRIGGER kbguard_relation_type_domains_same_kb_upd BEFORE UPDATE ON relation_type_domains FOR EACH ROW BEGIN IF EXISTS (SELECT 1 FROM relation_types own JOIN entity_types tgt ON tgt.id = NEW.entity_type_id WHERE own.id = NEW.relation_type_id AND tgt.kb_id <> own.kb_id) THEN SIGNAL SQLSTATE ''45000'' SET MESSAGE_TEXT = ''relation domain cannot name a class outside the knowledge base of the relation''; END IF; END', 'DO 0') FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA = DATABASE() AND TRIGGER_NAME = 'kbguard_relation_type_domains_same_kb_upd');
PREPARE guard_stmt FROM @sql;
EXECUTE guard_stmt;
DEALLOCATE PREPARE guard_stmt;

SET @sql := (SELECT IF(COUNT(*) = 0, 'CREATE TRIGGER kbguard_relation_type_ranges_same_kb_ins BEFORE INSERT ON relation_type_ranges FOR EACH ROW BEGIN IF EXISTS (SELECT 1 FROM relation_types own JOIN entity_types tgt ON tgt.id = NEW.entity_type_id WHERE own.id = NEW.relation_type_id AND tgt.kb_id <> own.kb_id) THEN SIGNAL SQLSTATE ''45000'' SET MESSAGE_TEXT = ''relation range cannot name a class outside the knowledge base of the relation''; END IF; END', 'DO 0') FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA = DATABASE() AND TRIGGER_NAME = 'kbguard_relation_type_ranges_same_kb_ins');
PREPARE guard_stmt FROM @sql;
EXECUTE guard_stmt;
DEALLOCATE PREPARE guard_stmt;

SET @sql := (SELECT IF(COUNT(*) = 0, 'CREATE TRIGGER kbguard_relation_type_ranges_same_kb_upd BEFORE UPDATE ON relation_type_ranges FOR EACH ROW BEGIN IF EXISTS (SELECT 1 FROM relation_types own JOIN entity_types tgt ON tgt.id = NEW.entity_type_id WHERE own.id = NEW.relation_type_id AND tgt.kb_id <> own.kb_id) THEN SIGNAL SQLSTATE ''45000'' SET MESSAGE_TEXT = ''relation range cannot name a class outside the knowledge base of the relation''; END IF; END', 'DO 0') FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA = DATABASE() AND TRIGGER_NAME = 'kbguard_relation_type_ranges_same_kb_upd');
PREPARE guard_stmt FROM @sql;
EXECUTE guard_stmt;
DEALLOCATE PREPARE guard_stmt;

-- 关系挂的边属性声明：qualifier 必须是同一个库里的关系
SET @sql := (SELECT IF(COUNT(*) = 0, 'CREATE TRIGGER kbguard_relation_type_qualifiers_same_kb_ins BEFORE INSERT ON relation_type_qualifiers FOR EACH ROW BEGIN IF EXISTS (SELECT 1 FROM relation_types own JOIN relation_types tgt ON tgt.id = NEW.qualifier_type_id WHERE own.id = NEW.relation_type_id AND tgt.kb_id <> own.kb_id) THEN SIGNAL SQLSTATE ''45000'' SET MESSAGE_TEXT = ''relation qualifier cannot live outside the knowledge base of the relation''; END IF; END', 'DO 0') FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA = DATABASE() AND TRIGGER_NAME = 'kbguard_relation_type_qualifiers_same_kb_ins');
PREPARE guard_stmt FROM @sql;
EXECUTE guard_stmt;
DEALLOCATE PREPARE guard_stmt;

SET @sql := (SELECT IF(COUNT(*) = 0, 'CREATE TRIGGER kbguard_relation_type_qualifiers_same_kb_upd BEFORE UPDATE ON relation_type_qualifiers FOR EACH ROW BEGIN IF EXISTS (SELECT 1 FROM relation_types own JOIN relation_types tgt ON tgt.id = NEW.qualifier_type_id WHERE own.id = NEW.relation_type_id AND tgt.kb_id <> own.kb_id) THEN SIGNAL SQLSTATE ''45000'' SET MESSAGE_TEXT = ''relation qualifier cannot live outside the knowledge base of the relation''; END IF; END', 'DO 0') FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA = DATABASE() AND TRIGGER_NAME = 'kbguard_relation_type_qualifiers_same_kb_upd');
PREPARE guard_stmt FROM @sql;
EXECUTE guard_stmt;
DEALLOCATE PREPARE guard_stmt;

-- 规则条件读的谓词：条件行自己没有 kb 列，归属按所属规则的库判
SET @sql := (SELECT IF(COUNT(*) = 0, 'CREATE TRIGGER kbguard_attribute_rule_conditions_same_kb_ins BEFORE INSERT ON attribute_rule_conditions FOR EACH ROW BEGIN IF EXISTS (SELECT 1 FROM attribute_rules own JOIN relation_types tgt ON tgt.id = NEW.predicate_id WHERE own.id = NEW.rule_id AND tgt.kb_id <> own.kb_id) THEN SIGNAL SQLSTATE ''45000'' SET MESSAGE_TEXT = ''rule condition predicate cannot live outside the knowledge base of its rule''; END IF; END', 'DO 0') FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA = DATABASE() AND TRIGGER_NAME = 'kbguard_attribute_rule_conditions_same_kb_ins');
PREPARE guard_stmt FROM @sql;
EXECUTE guard_stmt;
DEALLOCATE PREPARE guard_stmt;

SET @sql := (SELECT IF(COUNT(*) = 0, 'CREATE TRIGGER kbguard_attribute_rule_conditions_same_kb_upd BEFORE UPDATE ON attribute_rule_conditions FOR EACH ROW BEGIN IF EXISTS (SELECT 1 FROM attribute_rules own JOIN relation_types tgt ON tgt.id = NEW.predicate_id WHERE own.id = NEW.rule_id AND tgt.kb_id <> own.kb_id) THEN SIGNAL SQLSTATE ''45000'' SET MESSAGE_TEXT = ''rule condition predicate cannot live outside the knowledge base of its rule''; END IF; END', 'DO 0') FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA = DATABASE() AND TRIGGER_NAME = 'kbguard_attribute_rule_conditions_same_kb_upd');
PREPARE guard_stmt FROM @sql;
EXECUTE guard_stmt;
DEALLOCATE PREPARE guard_stmt;

-- 陈述→类型化事实的来源边：statement 必须与行主同库
SET @sql := (SELECT IF(COUNT(*) = 0, 'CREATE TRIGGER kbguard_typed_fact_sources_same_kb_ins BEFORE INSERT ON typed_fact_sources FOR EACH ROW BEGIN IF EXISTS (SELECT 1 FROM facts own JOIN facts tgt ON tgt.id = NEW.statement_id WHERE own.id = NEW.fact_id AND tgt.kb_id <> own.kb_id) THEN SIGNAL SQLSTATE ''45000'' SET MESSAGE_TEXT = ''typed fact source cannot live outside the knowledge base of its fact''; END IF; END', 'DO 0') FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA = DATABASE() AND TRIGGER_NAME = 'kbguard_typed_fact_sources_same_kb_ins');
PREPARE guard_stmt FROM @sql;
EXECUTE guard_stmt;
DEALLOCATE PREPARE guard_stmt;

SET @sql := (SELECT IF(COUNT(*) = 0, 'CREATE TRIGGER kbguard_typed_fact_sources_same_kb_upd BEFORE UPDATE ON typed_fact_sources FOR EACH ROW BEGIN IF EXISTS (SELECT 1 FROM facts own JOIN facts tgt ON tgt.id = NEW.statement_id WHERE own.id = NEW.fact_id AND tgt.kb_id <> own.kb_id) THEN SIGNAL SQLSTATE ''45000'' SET MESSAGE_TEXT = ''typed fact source cannot live outside the knowledge base of its fact''; END IF; END', 'DO 0') FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA = DATABASE() AND TRIGGER_NAME = 'kbguard_typed_fact_sources_same_kb_upd');
PREPARE guard_stmt FROM @sql;
EXECUTE guard_stmt;
DEALLOCATE PREPARE guard_stmt;

-- 开放陈述的属性：实体值、角色词记着的块都必须与所属事实同库（0121 的列形）
SET @sql := (SELECT IF(COUNT(*) = 0, 'CREATE TRIGGER kbguard_statement_qualifiers_same_kb_ins BEFORE INSERT ON statement_qualifiers FOR EACH ROW BEGIN IF EXISTS (SELECT 1 FROM facts own JOIN chunks tgt ON tgt.id = NEW.chunk_id WHERE own.id = NEW.fact_id AND tgt.kb_id <> own.kb_id) THEN SIGNAL SQLSTATE ''45000'' SET MESSAGE_TEXT = ''statement qualifier chunk cannot live outside the knowledge base of its fact''; END IF; IF NEW.entity_id IS NOT NULL AND EXISTS (SELECT 1 FROM facts own JOIN entities tgt ON tgt.id = NEW.entity_id WHERE own.id = NEW.fact_id AND tgt.kb_id <> own.kb_id) THEN SIGNAL SQLSTATE ''45000'' SET MESSAGE_TEXT = ''statement qualifier entity cannot live outside the knowledge base of its fact''; END IF; END', 'DO 0') FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA = DATABASE() AND TRIGGER_NAME = 'kbguard_statement_qualifiers_same_kb_ins');
PREPARE guard_stmt FROM @sql;
EXECUTE guard_stmt;
DEALLOCATE PREPARE guard_stmt;

SET @sql := (SELECT IF(COUNT(*) = 0, 'CREATE TRIGGER kbguard_statement_qualifiers_same_kb_upd BEFORE UPDATE ON statement_qualifiers FOR EACH ROW BEGIN IF EXISTS (SELECT 1 FROM facts own JOIN chunks tgt ON tgt.id = NEW.chunk_id WHERE own.id = NEW.fact_id AND tgt.kb_id <> own.kb_id) THEN SIGNAL SQLSTATE ''45000'' SET MESSAGE_TEXT = ''statement qualifier chunk cannot live outside the knowledge base of its fact''; END IF; IF NEW.entity_id IS NOT NULL AND EXISTS (SELECT 1 FROM facts own JOIN entities tgt ON tgt.id = NEW.entity_id WHERE own.id = NEW.fact_id AND tgt.kb_id <> own.kb_id) THEN SIGNAL SQLSTATE ''45000'' SET MESSAGE_TEXT = ''statement qualifier entity cannot live outside the knowledge base of its fact''; END IF; END', 'DO 0') FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA = DATABASE() AND TRIGGER_NAME = 'kbguard_statement_qualifiers_same_kb_upd');
PREPARE guard_stmt FROM @sql;
EXECUTE guard_stmt;
DEALLOCATE PREPARE guard_stmt;

-- 隐含事实的出处：规则、触发的陈述、触发的实体都按所属 fact 的库判
SET @sql := (SELECT IF(COUNT(*) = 0, 'CREATE TRIGGER kbguard_implied_fact_sources_same_kb_ins BEFORE INSERT ON implied_fact_sources FOR EACH ROW BEGIN IF EXISTS (SELECT 1 FROM facts own JOIN implication_rules tgt ON tgt.id = NEW.rule_id WHERE own.id = NEW.fact_id AND tgt.kb_id <> own.kb_id) THEN SIGNAL SQLSTATE ''45000'' SET MESSAGE_TEXT = ''implied fact source cannot name a rule in another knowledge base''; END IF; IF NEW.statement_id IS NOT NULL AND EXISTS (SELECT 1 FROM facts own JOIN facts tgt ON tgt.id = NEW.statement_id WHERE own.id = NEW.fact_id AND tgt.kb_id <> own.kb_id) THEN SIGNAL SQLSTATE ''45000'' SET MESSAGE_TEXT = ''implied fact source cannot name a statement in another knowledge base''; END IF; IF NEW.entity_id IS NOT NULL AND EXISTS (SELECT 1 FROM facts own JOIN entities tgt ON tgt.id = NEW.entity_id WHERE own.id = NEW.fact_id AND tgt.kb_id <> own.kb_id) THEN SIGNAL SQLSTATE ''45000'' SET MESSAGE_TEXT = ''implied fact source cannot name an entity in another knowledge base''; END IF; END', 'DO 0') FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA = DATABASE() AND TRIGGER_NAME = 'kbguard_implied_fact_sources_same_kb_ins');
PREPARE guard_stmt FROM @sql;
EXECUTE guard_stmt;
DEALLOCATE PREPARE guard_stmt;

SET @sql := (SELECT IF(COUNT(*) = 0, 'CREATE TRIGGER kbguard_implied_fact_sources_same_kb_upd BEFORE UPDATE ON implied_fact_sources FOR EACH ROW BEGIN IF EXISTS (SELECT 1 FROM facts own JOIN implication_rules tgt ON tgt.id = NEW.rule_id WHERE own.id = NEW.fact_id AND tgt.kb_id <> own.kb_id) THEN SIGNAL SQLSTATE ''45000'' SET MESSAGE_TEXT = ''implied fact source cannot name a rule in another knowledge base''; END IF; IF NEW.statement_id IS NOT NULL AND EXISTS (SELECT 1 FROM facts own JOIN facts tgt ON tgt.id = NEW.statement_id WHERE own.id = NEW.fact_id AND tgt.kb_id <> own.kb_id) THEN SIGNAL SQLSTATE ''45000'' SET MESSAGE_TEXT = ''implied fact source cannot name a statement in another knowledge base''; END IF; IF NEW.entity_id IS NOT NULL AND EXISTS (SELECT 1 FROM facts own JOIN entities tgt ON tgt.id = NEW.entity_id WHERE own.id = NEW.fact_id AND tgt.kb_id <> own.kb_id) THEN SIGNAL SQLSTATE ''45000'' SET MESSAGE_TEXT = ''implied fact source cannot name an entity in another knowledge base''; END IF; END', 'DO 0') FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA = DATABASE() AND TRIGGER_NAME = 'kbguard_implied_fact_sources_same_kb_upd');
PREPARE guard_stmt FROM @sql;
EXECUTE guard_stmt;
DEALLOCATE PREPARE guard_stmt;

-- =====================================================================
-- §2 库归属不可过户：被引行的 kb_id 一动，指着它的行一次全脱锚
-- =====================================================================
-- name_vectors 出生就带着这条（0080），这里不重复装。

SET @sql := (SELECT IF(COUNT(*) = 0, 'CREATE TRIGGER kbguard_facts_keep_their_kb BEFORE UPDATE ON facts FOR EACH ROW BEGIN IF NOT (NEW.kb_id <=> OLD.kb_id) THEN SIGNAL SQLSTATE ''45000'' SET MESSAGE_TEXT = ''kb ownership of facts is immutable''; END IF; END', 'DO 0') FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA = DATABASE() AND TRIGGER_NAME = 'kbguard_facts_keep_their_kb');
PREPARE guard_stmt FROM @sql;
EXECUTE guard_stmt;
DEALLOCATE PREPARE guard_stmt;

SET @sql := (SELECT IF(COUNT(*) = 0, 'CREATE TRIGGER kbguard_derived_facts_keep_their_kb BEFORE UPDATE ON derived_facts FOR EACH ROW BEGIN IF NOT (NEW.kb_id <=> OLD.kb_id) THEN SIGNAL SQLSTATE ''45000'' SET MESSAGE_TEXT = ''kb ownership of derived_facts is immutable''; END IF; END', 'DO 0') FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA = DATABASE() AND TRIGGER_NAME = 'kbguard_derived_facts_keep_their_kb');
PREPARE guard_stmt FROM @sql;
EXECUTE guard_stmt;
DEALLOCATE PREPARE guard_stmt;

SET @sql := (SELECT IF(COUNT(*) = 0, 'CREATE TRIGGER kbguard_documents_keep_their_kb BEFORE UPDATE ON documents FOR EACH ROW BEGIN IF NOT (NEW.kb_id <=> OLD.kb_id) THEN SIGNAL SQLSTATE ''45000'' SET MESSAGE_TEXT = ''kb ownership of documents is immutable''; END IF; END', 'DO 0') FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA = DATABASE() AND TRIGGER_NAME = 'kbguard_documents_keep_their_kb');
PREPARE guard_stmt FROM @sql;
EXECUTE guard_stmt;
DEALLOCATE PREPARE guard_stmt;

SET @sql := (SELECT IF(COUNT(*) = 0, 'CREATE TRIGGER kbguard_entities_keep_their_kb BEFORE UPDATE ON entities FOR EACH ROW BEGIN IF NOT (NEW.kb_id <=> OLD.kb_id) THEN SIGNAL SQLSTATE ''45000'' SET MESSAGE_TEXT = ''kb ownership of entities is immutable''; END IF; END', 'DO 0') FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA = DATABASE() AND TRIGGER_NAME = 'kbguard_entities_keep_their_kb');
PREPARE guard_stmt FROM @sql;
EXECUTE guard_stmt;
DEALLOCATE PREPARE guard_stmt;

SET @sql := (SELECT IF(COUNT(*) = 0, 'CREATE TRIGGER kbguard_entity_types_keep_their_kb BEFORE UPDATE ON entity_types FOR EACH ROW BEGIN IF NOT (NEW.kb_id <=> OLD.kb_id) THEN SIGNAL SQLSTATE ''45000'' SET MESSAGE_TEXT = ''kb ownership of entity_types is immutable''; END IF; END', 'DO 0') FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA = DATABASE() AND TRIGGER_NAME = 'kbguard_entity_types_keep_their_kb');
PREPARE guard_stmt FROM @sql;
EXECUTE guard_stmt;
DEALLOCATE PREPARE guard_stmt;

SET @sql := (SELECT IF(COUNT(*) = 0, 'CREATE TRIGGER kbguard_relation_types_keep_their_kb BEFORE UPDATE ON relation_types FOR EACH ROW BEGIN IF NOT (NEW.kb_id <=> OLD.kb_id) THEN SIGNAL SQLSTATE ''45000'' SET MESSAGE_TEXT = ''kb ownership of relation_types is immutable''; END IF; END', 'DO 0') FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA = DATABASE() AND TRIGGER_NAME = 'kbguard_relation_types_keep_their_kb');
PREPARE guard_stmt FROM @sql;
EXECUTE guard_stmt;
DEALLOCATE PREPARE guard_stmt;

SET @sql := (SELECT IF(COUNT(*) = 0, 'CREATE TRIGGER kbguard_rules_keep_their_kb BEFORE UPDATE ON rules FOR EACH ROW BEGIN IF NOT (NEW.kb_id <=> OLD.kb_id) THEN SIGNAL SQLSTATE ''45000'' SET MESSAGE_TEXT = ''kb ownership of rules is immutable''; END IF; END', 'DO 0') FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA = DATABASE() AND TRIGGER_NAME = 'kbguard_rules_keep_their_kb');
PREPARE guard_stmt FROM @sql;
EXECUTE guard_stmt;
DEALLOCATE PREPARE guard_stmt;

SET @sql := (SELECT IF(COUNT(*) = 0, 'CREATE TRIGGER kbguard_attribute_rules_keep_their_kb BEFORE UPDATE ON attribute_rules FOR EACH ROW BEGIN IF NOT (NEW.kb_id <=> OLD.kb_id) THEN SIGNAL SQLSTATE ''45000'' SET MESSAGE_TEXT = ''kb ownership of attribute_rules is immutable''; END IF; END', 'DO 0') FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA = DATABASE() AND TRIGGER_NAME = 'kbguard_attribute_rules_keep_their_kb');
PREPARE guard_stmt FROM @sql;
EXECUTE guard_stmt;
DEALLOCATE PREPARE guard_stmt;

SET @sql := (SELECT IF(COUNT(*) = 0, 'CREATE TRIGGER kbguard_entity_type_disjoint_keep_their_kb BEFORE UPDATE ON entity_type_disjoint FOR EACH ROW BEGIN IF NOT (NEW.kb_id <=> OLD.kb_id) THEN SIGNAL SQLSTATE ''45000'' SET MESSAGE_TEXT = ''kb ownership of entity_type_disjoint is immutable''; END IF; END', 'DO 0') FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA = DATABASE() AND TRIGGER_NAME = 'kbguard_entity_type_disjoint_keep_their_kb');
PREPARE guard_stmt FROM @sql;
EXECUTE guard_stmt;
DEALLOCATE PREPARE guard_stmt;

SET @sql := (SELECT IF(COUNT(*) = 0, 'CREATE TRIGGER kbguard_time_mentions_keep_their_kb BEFORE UPDATE ON time_mentions FOR EACH ROW BEGIN IF NOT (NEW.kb_id <=> OLD.kb_id) THEN SIGNAL SQLSTATE ''45000'' SET MESSAGE_TEXT = ''kb ownership of time_mentions is immutable''; END IF; END', 'DO 0') FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA = DATABASE() AND TRIGGER_NAME = 'kbguard_time_mentions_keep_their_kb');
PREPARE guard_stmt FROM @sql;
EXECUTE guard_stmt;
DEALLOCATE PREPARE guard_stmt;

SET @sql := (SELECT IF(COUNT(*) = 0, 'CREATE TRIGGER kbguard_type_bindings_keep_their_kb BEFORE UPDATE ON type_bindings FOR EACH ROW BEGIN IF NOT (NEW.kb_id <=> OLD.kb_id) THEN SIGNAL SQLSTATE ''45000'' SET MESSAGE_TEXT = ''kb ownership of type_bindings is immutable''; END IF; END', 'DO 0') FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA = DATABASE() AND TRIGGER_NAME = 'kbguard_type_bindings_keep_their_kb');
PREPARE guard_stmt FROM @sql;
EXECUTE guard_stmt;
DEALLOCATE PREPARE guard_stmt;

SET @sql := (SELECT IF(COUNT(*) = 0, 'CREATE TRIGGER kbguard_phrase_bindings_keep_their_kb BEFORE UPDATE ON phrase_bindings FOR EACH ROW BEGIN IF NOT (NEW.kb_id <=> OLD.kb_id) THEN SIGNAL SQLSTATE ''45000'' SET MESSAGE_TEXT = ''kb ownership of phrase_bindings is immutable''; END IF; END', 'DO 0') FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA = DATABASE() AND TRIGGER_NAME = 'kbguard_phrase_bindings_keep_their_kb');
PREPARE guard_stmt FROM @sql;
EXECUTE guard_stmt;
DEALLOCATE PREPARE guard_stmt;

SET @sql := (SELECT IF(COUNT(*) = 0, 'CREATE TRIGGER kbguard_implication_rules_keep_their_kb BEFORE UPDATE ON implication_rules FOR EACH ROW BEGIN IF NOT (NEW.kb_id <=> OLD.kb_id) THEN SIGNAL SQLSTATE ''45000'' SET MESSAGE_TEXT = ''kb ownership of implication_rules is immutable''; END IF; END', 'DO 0') FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA = DATABASE() AND TRIGGER_NAME = 'kbguard_implication_rules_keep_their_kb');
PREPARE guard_stmt FROM @sql;
EXECUTE guard_stmt;
DEALLOCATE PREPARE guard_stmt;

SET @sql := (SELECT IF(COUNT(*) = 0, 'CREATE TRIGGER kbguard_phrase_readings_keep_their_kb BEFORE UPDATE ON phrase_readings FOR EACH ROW BEGIN IF NOT (NEW.kb_id <=> OLD.kb_id) THEN SIGNAL SQLSTATE ''45000'' SET MESSAGE_TEXT = ''kb ownership of phrase_readings is immutable''; END IF; END', 'DO 0') FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA = DATABASE() AND TRIGGER_NAME = 'kbguard_phrase_readings_keep_their_kb');
PREPARE guard_stmt FROM @sql;
EXECUTE guard_stmt;
DEALLOCATE PREPARE guard_stmt;

SET @sql := (SELECT IF(COUNT(*) = 0, 'CREATE TRIGGER kbguard_errata_runs_keep_their_kb BEFORE UPDATE ON errata_runs FOR EACH ROW BEGIN IF NOT (NEW.kb_id <=> OLD.kb_id) THEN SIGNAL SQLSTATE ''45000'' SET MESSAGE_TEXT = ''kb ownership of errata_runs is immutable''; END IF; END', 'DO 0') FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA = DATABASE() AND TRIGGER_NAME = 'kbguard_errata_runs_keep_their_kb');
PREPARE guard_stmt FROM @sql;
EXECUTE guard_stmt;
DEALLOCATE PREPARE guard_stmt;

SET @sql := (SELECT IF(COUNT(*) = 0, 'CREATE TRIGGER kbguard_errata_actions_keep_their_kb BEFORE UPDATE ON errata_actions FOR EACH ROW BEGIN IF NOT (NEW.kb_id <=> OLD.kb_id) THEN SIGNAL SQLSTATE ''45000'' SET MESSAGE_TEXT = ''kb ownership of errata_actions is immutable''; END IF; END', 'DO 0') FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA = DATABASE() AND TRIGGER_NAME = 'kbguard_errata_actions_keep_their_kb');
PREPARE guard_stmt FROM @sql;
EXECUTE guard_stmt;
DEALLOCATE PREPARE guard_stmt;

SET @sql := (SELECT IF(COUNT(*) = 0, 'CREATE TRIGGER kbguard_attribute_rule_versions_keep_their_kb BEFORE UPDATE ON attribute_rule_versions FOR EACH ROW BEGIN IF NOT (NEW.kb_id <=> OLD.kb_id) THEN SIGNAL SQLSTATE ''45000'' SET MESSAGE_TEXT = ''kb ownership of attribute_rule_versions is immutable''; END IF; END', 'DO 0') FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA = DATABASE() AND TRIGGER_NAME = 'kbguard_attribute_rule_versions_keep_their_kb');
PREPARE guard_stmt FROM @sql;
EXECUTE guard_stmt;
DEALLOCATE PREPARE guard_stmt;