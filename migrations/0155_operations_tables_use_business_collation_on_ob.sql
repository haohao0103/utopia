-- 0151–0153 建表时用了 utf8mb4_bin；OB 4.3.5.6 在二进制协议里把这些字符串列标成
-- VARBINARY，sqlx 读 String 直接报 4001。业务排序规则 utf8mb4_0900_as_cs 不带该 flag，
-- 且同样大小写/重音敏感（见 0129 / 0136）。已应用脚本校验和保持稳定，这里前向转换。
--
-- 转换前先摘 CHECK 约束：OB 不允许直接 ALTER 带 CHECK 约束的列。

ALTER TABLE snippets DROP CONSTRAINT snippets_kind_check;
ALTER TABLE snippets CONVERT TO CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_as_cs;
ALTER TABLE snippets ADD CONSTRAINT snippets_kind_check
  CHECK (kind IN ('term', 'metric', 'wiki', 'csv_row', 'custom'));

ALTER TABLE ontology_domains CONVERT TO CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_as_cs;

ALTER TABLE ontology_domain_rules DROP CONSTRAINT ontology_domain_rules_match_kind_check;
ALTER TABLE ontology_domain_rules CONVERT TO CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_as_cs;
ALTER TABLE ontology_domain_rules ADD CONSTRAINT ontology_domain_rules_match_kind_check
  CHECK (match_kind IN ('tag_key', 'tag_value', 'table_prefix', 'schema_prefix', 'ontology_key'));

ALTER TABLE ontology_domain_members DROP CONSTRAINT ontology_domain_members_role_check;
ALTER TABLE ontology_domain_members CONVERT TO CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_as_cs;
ALTER TABLE ontology_domain_members ADD CONSTRAINT ontology_domain_members_role_check
  CHECK (role IN ('viewer', 'curator'));

ALTER TABLE ontology_pages DROP CONSTRAINT ontology_pages_status_check;
ALTER TABLE ontology_pages DROP CONSTRAINT ontology_pages_created_via_check;
ALTER TABLE ontology_pages CONVERT TO CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_as_cs;
ALTER TABLE ontology_pages ADD CONSTRAINT ontology_pages_status_check
  CHECK (status IN ('draft', 'published'));
ALTER TABLE ontology_pages ADD CONSTRAINT ontology_pages_created_via_check
  CHECK (created_via IN ('person', 'agent'));

ALTER TABLE ontology_page_links DROP CONSTRAINT ontology_page_links_kind_check;
ALTER TABLE ontology_page_links CONVERT TO CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_as_cs;
ALTER TABLE ontology_page_links ADD CONSTRAINT ontology_page_links_kind_check
  CHECK (target_kind IN ('entity_type', 'relation_type', 'attribute_type', 'competency_question', 'snippet'));