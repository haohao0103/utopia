-- 0061 · The ontology is proposed from the open graph and judged by its questions (cut 1).
--
-- 一个库该回答什么问题，从前没有地方写；本体的一个元素值不值得批，也就无从判断。
-- 能力问题成为库里的行、成为判据；本体代理从开放图谱里对不上本体的签名和类别词出发，
-- 对着这些问题提案。提案落在 0003 的 `ontology_proposals` 里，多带三样东西：谁提的、
-- 它服务哪些问题、它会绑上哪些签名；被拒时记下理由，下一轮不再提同一条。
CREATE TABLE competency_questions (
    id BINARY(16) PRIMARY KEY,
    kb_id BINARY(16) NOT NULL,
    -- 人的原话
    question VARCHAR(255) NOT NULL,
    -- 期望的答案（可空）；或答案要走的形状：{"classes": [...], "properties": [...]}
    expected_answer VARCHAR(255),
    needs JSON,
    -- person 写的，或 agent 从开放图谱里提的（proposed，等人认）
    origin VARCHAR(255) NOT NULL DEFAULT 'person' CONSTRAINT competency_questions_origin_check CHECK (origin IN ('person', 'agent')),
    status VARCHAR(64) NOT NULL DEFAULT 'accepted'
 CONSTRAINT competency_questions_status_check CHECK (status IN ('accepted', 'proposed', 'rejected', 'retired')),
    created_by BINARY(16),
    created_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
    updated_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
    -- 上次按它检查本体的时间与结果（cut 3 的度量写这里）
    last_checked_at DATETIME(6),
    last_result JSON,
    CONSTRAINT competency_questions_kb_id_fkey FOREIGN KEY (kb_id) REFERENCES knowledge_bases (id) ON DELETE CASCADE,
    CONSTRAINT competency_questions_created_by_fkey FOREIGN KEY (created_by) REFERENCES users (id) ON DELETE SET NULL
) DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_bin;

CREATE INDEX competency_questions_kb ON competency_questions (kb_id, status);

ALTER TABLE ontology_proposals ADD COLUMN proposed_by VARCHAR(255) NOT NULL DEFAULT 'suggest';

ALTER TABLE ontology_proposals ADD COLUMN reason TEXT ;

ALTER TABLE ontology_proposals ADD COLUMN serves JSON NOT NULL;

ALTER TABLE ontology_proposals ADD COLUMN signatures JSON NOT NULL;

ALTER TABLE ontology_proposals ADD CONSTRAINT ontology_proposals_proposed_by_check CHECK (proposed_by IN ('suggest', 'agent'));
