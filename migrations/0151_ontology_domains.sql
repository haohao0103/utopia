-- 业务域（0077 Cut 1.2）：KB 内的业务分组、导航、检索过滤与域内审批授权。
-- Domain 不替代 KB / Workspace 的准入与角色模型；KB 角色守卫始终先执行。
--
-- 归档使用 archived_at（软删除）：归档后规则不再自动归档新对象，原归属保留可查。

CREATE TABLE IF NOT EXISTS ontology_domains (
  id BINARY(16) PRIMARY KEY,
  kb_id BINARY(16) NOT NULL,
  name VARCHAR(255) NOT NULL,
  slug VARCHAR(255) NOT NULL,
  description TEXT,
  color VARCHAR(32),
  created_by BINARY(16),
  archived_at DATETIME(6),
  created_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
  updated_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
  CONSTRAINT ontology_domains_kb_slug_key UNIQUE (kb_id, slug),
  CONSTRAINT ontology_domains_kb_fk FOREIGN KEY (kb_id) REFERENCES knowledge_bases (id) ON DELETE CASCADE,
  CONSTRAINT ontology_domains_created_by_fk FOREIGN KEY (created_by) REFERENCES users (id) ON DELETE SET NULL
) DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_bin;

CREATE TABLE IF NOT EXISTS ontology_domain_rules (
  id BINARY(16) PRIMARY KEY,
  domain_id BINARY(16) NOT NULL,
  kb_id BINARY(16) NOT NULL,
  match_kind VARCHAR(64) NOT NULL
    CONSTRAINT ontology_domain_rules_match_kind_check
    CHECK (match_kind IN ('tag_key', 'tag_value', 'table_prefix', 'schema_prefix', 'ontology_key')),
  match_value VARCHAR(512) NOT NULL,
  priority INT NOT NULL DEFAULT 100,
  created_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
  CONSTRAINT ontology_domain_rules_domain_fk FOREIGN KEY (domain_id) REFERENCES ontology_domains (id) ON DELETE CASCADE,
  CONSTRAINT ontology_domain_rules_kb_fk FOREIGN KEY (kb_id) REFERENCES knowledge_bases (id) ON DELETE CASCADE
) DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_bin;

CREATE INDEX ontology_domain_rules_lookup ON ontology_domain_rules (kb_id, priority);

CREATE TABLE IF NOT EXISTS ontology_domain_members (
  domain_id BINARY(16) NOT NULL,
  kb_id BINARY(16) NOT NULL,
  user_id BINARY(16) NOT NULL,
  role VARCHAR(64) NOT NULL DEFAULT 'viewer'
    CONSTRAINT ontology_domain_members_role_check CHECK (role IN ('viewer', 'curator')),
  added_by BINARY(16),
  added_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
  CONSTRAINT ontology_domain_members_pkey PRIMARY KEY (domain_id, user_id),
  CONSTRAINT ontology_domain_members_domain_fk FOREIGN KEY (domain_id) REFERENCES ontology_domains (id) ON DELETE CASCADE,
  CONSTRAINT ontology_domain_members_user_fk FOREIGN KEY (user_id) REFERENCES users (id) ON DELETE CASCADE
) DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_bin;