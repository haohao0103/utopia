-- PG 的 `text` 没有长度上限，OB 的 `text` 只有 64KB。0129 重建字符串列时原样保留了
-- `text`，于是超过 64KB 的内容在写入时报 1406 Data too long——会话内容、分块正文、
-- 错误详情都会走到这一步。把仍然是无界文本语义的列升到 `longtext`。
--
-- rss_full_content_entries 的 `title` / `summary` 例外：建表时就有 CHECK 把它们限制在
-- 2048 / 16384 字节以内（PG 上同样有这两条 CHECK），`text` 已经够用，不动。
--
-- MODIFY 必须显式带 COLLATE：省略会退回表默认 collation，0129 特意换上的
-- utf8mb4_0900_as_cs（不带 BINARY flag，sqlx 才解得出 String）就白费了。
-- 这 17 列都没有索引、没有生成列依赖，OB 允许直接 MODIFY（表上有 CHECK 也一样）。

ALTER TABLE `agent_decisions` MODIFY COLUMN `reason` longtext CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_as_cs NULL;
ALTER TABLE `chunks` MODIFY COLUMN `text` longtext CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_as_cs NOT NULL;
ALTER TABLE `concept_mappings` MODIFY COLUMN `summary` longtext CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_as_cs NULL;
ALTER TABLE `conversations` MODIFY COLUMN `title` longtext CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_as_cs NOT NULL;
ALTER TABLE `conversation_messages` MODIFY COLUMN `content` longtext CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_as_cs NOT NULL;
ALTER TABLE `entities` MODIFY COLUMN `description` longtext CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_as_cs NULL;
ALTER TABLE `entity_merges` MODIFY COLUMN `reason` longtext CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_as_cs NULL;
ALTER TABLE `errata_actions` MODIFY COLUMN `detail` longtext CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_as_cs NULL;
ALTER TABLE `errata_actions` MODIFY COLUMN `reason` longtext CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_as_cs NOT NULL;
ALTER TABLE `extraction_drops` MODIFY COLUMN `example` longtext CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_as_cs NULL;
ALTER TABLE `fact_conflicts` MODIFY COLUMN `reason` longtext CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_as_cs NOT NULL;
ALTER TABLE `jobs` MODIFY COLUMN `last_error` longtext CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_as_cs NULL;
ALTER TABLE `knowledge_bases` MODIFY COLUMN `description` longtext CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_as_cs NULL;
ALTER TABLE `ontology_misses` MODIFY COLUMN `example` longtext CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_as_cs NULL;
ALTER TABLE `ontology_proposals` MODIFY COLUMN `reason` longtext CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_as_cs NULL;
ALTER TABLE `resolution_reviews` MODIFY COLUMN `reason` longtext CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_as_cs NULL;
ALTER TABLE `time_mentions` MODIFY COLUMN `text` longtext CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_as_cs NOT NULL;