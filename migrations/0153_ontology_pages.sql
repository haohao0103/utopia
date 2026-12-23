-- Ontology Pages 两态治理（0077 Cut 1.3）。
--
-- 页面承载业务定义、背景、示例与能力问题说明；正文走既有文档/分块检索链路。
-- 草稿可由 editor 或 agent 创建；发布、下线只由域 curator 或 KB admin/owner 执行。
-- 已发布页面被编辑时回到 draft，发布前旧版本继续对检索可见。

CREATE TABLE IF NOT EXISTS ontology_pages (
  id BINARY(16) PRIMARY KEY,
  kb_id BINARY(16) NOT NULL,
  domain_id BINARY(16),
  title VARCHAR(512) NOT NULL,
  slug VARCHAR(255) NOT NULL,
  summary TEXT,
  body MEDIUMTEXT NOT NULL,
  status VARCHAR(64) NOT NULL DEFAULT 'draft'
    CONSTRAINT ontology_pages_status_check CHECK (status IN ('draft', 'published')),
  created_by BINARY(16),
  created_via VARCHAR(64) NOT NULL DEFAULT 'person'
    CONSTRAINT ontology_pages_created_via_check CHECK (created_via IN ('person', 'agent')),
  created_token_id BINARY(16),
  updated_by BINARY(16),
  published_by BINARY(16),
  published_at DATETIME(6),
  deleted_at DATETIME(6),
  created_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
  updated_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
  CONSTRAINT ontology_pages_kb_slug_key UNIQUE (kb_id, slug),
  CONSTRAINT ontology_pages_kb_fk FOREIGN KEY (kb_id) REFERENCES knowledge_bases (id) ON DELETE CASCADE,
  CONSTRAINT ontology_pages_domain_fk FOREIGN KEY (domain_id) REFERENCES ontology_domains (id) ON DELETE SET NULL,
  CONSTRAINT ontology_pages_created_by_fk FOREIGN KEY (created_by) REFERENCES users (id) ON DELETE SET NULL,
  CONSTRAINT ontology_pages_published_by_fk FOREIGN KEY (published_by) REFERENCES users (id) ON DELETE SET NULL
) DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_bin;

CREATE INDEX ontology_pages_kb_status ON ontology_pages (kb_id, status, deleted_at);

CREATE TABLE IF NOT EXISTS ontology_page_links (
  page_id BINARY(16) NOT NULL,
  target_kind VARCHAR(64) NOT NULL
    CONSTRAINT ontology_page_links_kind_check
    CHECK (target_kind IN ('entity_type', 'relation_type', 'attribute_type', 'competency_question', 'snippet')),
  target_id BINARY(16) NOT NULL,
  CONSTRAINT ontology_page_links_pkey PRIMARY KEY (page_id, target_kind, target_id),
  CONSTRAINT ontology_page_links_page_fk FOREIGN KEY (page_id) REFERENCES ontology_pages (id) ON DELETE CASCADE
) DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_bin;