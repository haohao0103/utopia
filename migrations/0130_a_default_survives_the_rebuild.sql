-- 0129 重建字符串列时，`MODIFY COLUMN ... NOT NULL` 把三列原有的
-- `DEFAULT ''` 弄丢了：`attribute_rules` / `entity_types` / `relation_types`
-- 的 `description`。PG 的列定义带默认值，写入方少写 description 是合法的；
-- 默认值丢了以后这些 INSERT 一律 1364 "doesn't have a default value"。
--
-- 这里只补得回 VARCHAR 的默认值。JSON / TEXT 列在 OB 上不允许任何 DEFAULT
-- （1101 / 1067，字面量和表达式都不行），那几列只能由写入方显式给值。

ALTER TABLE `attribute_rules`
    MODIFY COLUMN `description` varchar(4096) CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_as_cs NOT NULL DEFAULT '';

ALTER TABLE `entity_types`
    MODIFY COLUMN `description` varchar(4096) CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_as_cs NOT NULL DEFAULT '';

ALTER TABLE `relation_types`
    MODIFY COLUMN `description` varchar(4096) CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_as_cs NOT NULL DEFAULT '';