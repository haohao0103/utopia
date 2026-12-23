-- Snippets 同步层与 fail-safe（0077 Cut 1.1）。
--
-- 每个 snippet 物化为 1 条 documents（external_key = snippet 键）与 1 条 snippets 元数据行；
-- 正文仍走既有分块 / embedding / 检索链路，不另建独立索引。
-- 删除一律写 documents.missing_since 墓碑，不做物理删除。

CREATE TABLE IF NOT EXISTS snippets (
  id BINARY(16) PRIMARY KEY,
  kb_id BINARY(16) NOT NULL,
  source_id BINARY(16) NOT NULL,
  document_id BINARY(16) NOT NULL,
  external_key VARCHAR(512) NOT NULL,
  kind VARCHAR(64) NOT NULL
    CONSTRAINT snippets_kind_check CHECK (kind IN ('term', 'metric', 'wiki', 'csv_row', 'custom')),
  title VARCHAR(512) NOT NULL,
  aliases JSON,
  tags JSON,
  definition TEXT,
  formula TEXT,
  unit VARCHAR(128),
  owner VARCHAR(255),
  domain_id BINARY(16),
  created_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
  updated_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
  CONSTRAINT snippets_source_external_key_key UNIQUE (source_id, external_key),
  CONSTRAINT snippets_kb_fk FOREIGN KEY (kb_id) REFERENCES knowledge_bases (id) ON DELETE CASCADE,
  CONSTRAINT snippets_source_fk FOREIGN KEY (source_id) REFERENCES sources (id) ON DELETE CASCADE,
  CONSTRAINT snippets_document_fk FOREIGN KEY (document_id) REFERENCES documents (id) ON DELETE CASCADE,
  CONSTRAINT snippets_domain_fk FOREIGN KEY (domain_id) REFERENCES ontology_domains (id) ON DELETE SET NULL
) DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_bin;

CREATE INDEX snippets_kb_domain ON snippets (kb_id, domain_id);

-- 同步运行记录扩展：本次同步各分类计数、拒绝原因与 refused 状态。
-- OB 不允许直接 MODIFY 被 CHECK 引用的列，先摘旧约束，再装回扩展后的取值集合。
ALTER TABLE source_sync_runs ADD COLUMN summary JSON;
ALTER TABLE source_sync_runs ADD COLUMN refused_reason VARCHAR(255);
ALTER TABLE source_sync_runs DROP CONSTRAINT source_sync_runs_status_check;
ALTER TABLE source_sync_runs ADD CONSTRAINT source_sync_runs_status_check
  CHECK (status IN ('running', 'ok', 'failed', 'refused'));