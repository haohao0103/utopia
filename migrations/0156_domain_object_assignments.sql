-- 业务域对象归属与标签（0077 Cut 1.2 补充）。
--
-- snippets 的归属直接写 snippets.domain_id（0152 已建列），ontology_pages 写 ontology_pages.domain_id。
-- 表（table）、模式（schema）与本体元素（entity_type / relation_type / attribute_type）在主表上没有
-- domain_id 列（graph.rs 用 SELECT t.* 映射结构体，不往主表加列以免破坏查询），统一落在本表。
-- 域归档只改 ontology_domains.archived_at：本表与 snippets.domain_id 的原归属一律保留、可查询。

CREATE TABLE IF NOT EXISTS ontology_domain_objects (
  kb_id BINARY(16) NOT NULL,
  target_kind VARCHAR(32) NOT NULL
    CONSTRAINT domain_objects_kind_check
    CHECK (target_kind IN ('table', 'schema', 'entity_type', 'relation_type', 'attribute_type')),
  target_key VARCHAR(512) NOT NULL,
  domain_id BINARY(16),
  tags JSON,
  assigned_by VARCHAR(32) NOT NULL DEFAULT 'rule'
    CONSTRAINT domain_objects_assigned_by_check CHECK (assigned_by IN ('rule', 'person')),
  updated_by BINARY(16),
  created_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
  updated_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
  CONSTRAINT ontology_domain_objects_pkey PRIMARY KEY (kb_id, target_kind, target_key),
  CONSTRAINT domain_objects_kb_fk FOREIGN KEY (kb_id) REFERENCES knowledge_bases (id) ON DELETE CASCADE,
  CONSTRAINT domain_objects_domain_fk FOREIGN KEY (domain_id) REFERENCES ontology_domains (id) ON DELETE CASCADE
) DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_0900_as_cs;

CREATE INDEX domain_objects_kb_domain ON ontology_domain_objects (kb_id, domain_id);