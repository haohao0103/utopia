-- OB 4.3.5.6 的级联删除路径上有一个内核缺陷：
-- 删除父表行级联到子表时，若子表同时满足
--   1. 有复合外键（如 `(kb_id, entity_id)`）；
--   2. 存在一条覆盖该外键全部列、且这些列都在索引前导位置的 BTREE 索引；
--   3. 该表上有 VECTOR HNSW 索引且至少有一行数据，
-- 级联删除会稳定报 4016 Internal error（GV$OB_SQL_AUDIT 里 ret_code = -4029），
-- 即使子表里没有任何匹配父键的行。把覆盖索引反序、加列都试过，仍会触发；
-- 只覆盖外键的一部分列（或前导列只含其中一列）时，级联正常且子行确实被删掉。
--
-- 这条迁移把两张带向量索引的表上的复合外键覆盖索引拆开，避免索引同时提供外键
-- 全部列的前导查找。外键本身、ON DELETE CASCADE 与列都不变，级联语义仍由外键保证。
--
-- OB 不允许删除仍被外键占用的索引（5320），所以顺序是：先建替代单列索引，
-- 摘掉对应外键，删旧覆盖索引，再按 0131 的最终语义把外键装回去。外键在 OB 上
-- 不要求子表有对应的复合索引，重建后不会再自动生成覆盖索引。

-- ===== name_vectors =====
-- 原来的 `name_vectors_entity_idx (kb_id, entity_id)` 同时承担按库、按实体查询；
-- 拆成两条单列索引后两种查询都仍能走索引。
CREATE INDEX `name_vectors_kb_idx` ON `name_vectors` (`kb_id`);
CREATE INDEX `name_vectors_entity_only_idx` ON `name_vectors` (`entity_id`);
ALTER TABLE `name_vectors` DROP FOREIGN KEY `name_vectors_entity_same_kb`;
DROP INDEX `name_vectors_entity_idx` ON `name_vectors`;
ALTER TABLE `name_vectors` ADD CONSTRAINT `name_vectors_entity_same_kb`
    FOREIGN KEY (`kb_id`, `entity_id`) REFERENCES `entities` (`kb_id`, `id`)
    ON DELETE CASCADE ON UPDATE RESTRICT;

-- ===== entities =====
-- 类下实例分页（`ontology::entity_instances`）按 `type_id` 过滤、按规范名排序；
-- `type_id` 定位后 `kb_id` 的过滤只是同库校验，不需要再放进前导列。
-- 按库+规范名的查询仍走 `entities_kb_name_idx`。
CREATE INDEX `entities_type_name_idx` ON `entities`
    (`type_id`, (CAST(lower(canonical_name) AS CHAR(512))), `merged_into`);
ALTER TABLE `entities` DROP FOREIGN KEY `entities_type_same_kb`;
DROP INDEX `entities_kb_type_name_idx` ON `entities`;
ALTER TABLE `entities` ADD CONSTRAINT `entities_type_same_kb`
    FOREIGN KEY (`kb_id`, `type_id`) REFERENCES `entity_types` (`kb_id`, `id`)
    ON DELETE CASCADE ON UPDATE RESTRICT;