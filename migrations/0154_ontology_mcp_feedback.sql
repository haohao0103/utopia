-- 本体 MCP 反馈来路（0077 Cut 2）。
--
-- ontology_misses 增加来源、令牌与证据；旧行默认 extraction，语义不变。
-- ontology_proposals 的 proposed_by 增加 mcp_agent。
-- 当前约束取值为 ('suggest', 'agent')（0076 的 exploration 尚未合入），
-- 按真实取值重建，只新增 mcp_agent。

ALTER TABLE ontology_misses ADD COLUMN origin VARCHAR(64) NOT NULL DEFAULT 'extraction';
ALTER TABLE ontology_misses ADD COLUMN via_token BINARY(16);
ALTER TABLE ontology_misses ADD COLUMN evidence JSON;

ALTER TABLE ontology_proposals DROP CONSTRAINT ontology_proposals_proposed_by_check;
ALTER TABLE ontology_proposals ADD CONSTRAINT ontology_proposals_proposed_by_check
  CHECK (proposed_by IN ('suggest', 'agent', 'mcp_agent'));