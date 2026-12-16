-- PG 里 `rss_full_content_entries` 的 `article_url` 与 `embedded_html` 都是无界 `text`：
-- 前者约束到 8192 字节，后者到 2MB。0032 的 OB 建表把它们落成了 `varchar(255)`，
-- 于是超过 255 字符的嵌入正文写进去就被截断/拒绝，水合时总是判成非实质内容。
-- 与 0135 一致升到 `longtext`，并显式保留业务列用的 collation。
--
-- OB 不允许直接 MODIFY 被 CHECK 引用的列（1235 "Alter column with check
-- constraint not supported"），先摘掉引用这两列的两条 CHECK，改完再装回。

ALTER TABLE `rss_full_content_entries` DROP CONSTRAINT `rss_full_content_entries_check2`;
ALTER TABLE `rss_full_content_entries` DROP CONSTRAINT `rss_full_content_entries_check4`;

ALTER TABLE `rss_full_content_entries` MODIFY COLUMN `article_url` longtext CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_as_cs NULL;
ALTER TABLE `rss_full_content_entries` MODIFY COLUMN `embedded_html` longtext CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_as_cs NULL;

ALTER TABLE `rss_full_content_entries` ADD CONSTRAINT `rss_full_content_entries_check2` CHECK (((`article_url` is null) or (octet_length(`article_url`) <= 8192)));
ALTER TABLE `rss_full_content_entries` ADD CONSTRAINT `rss_full_content_entries_check4` CHECK (((`embedded_html` is null) or (octet_length(`embedded_html`) <= 2097152)));