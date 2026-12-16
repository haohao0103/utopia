-- [OB] 向量列：PG 的不定维 vector 在 OB 上必须定维（不定维报 1064）。
-- [OB] 本文件按 OB_VECTOR_DIM=1024 生成；换嵌入模型（维度不同）必须重建这些列。
-- 实体消解：同名≠同人。
-- 设计见 docs/DESIGN.md §4：名字只是候选召回线索，身份由上下文（画像向量 + 关系兼容性）决定；
-- 宁分勿合，灰区先落审核队列，LLM 攒批裁决在后台跑，人工终审兜底。

-- 消解审核队列：疑似同一实体的灰区对。
-- stage: adjudicating = 等 LLM 攒批裁决；human = LLM 不确定/未配模型，等人工终审。
-- status: pending → merged / kept。
CREATE TABLE resolution_reviews (
    id BINARY(16) PRIMARY KEY,
    kb_id BINARY(16) NOT NULL,
    left_id BINARY(16) NOT NULL,
    right_id BINARY(16) NOT NULL,
    score FLOAT NOT NULL DEFAULT 0,
    reason TEXT,
    stage VARCHAR(255) NOT NULL DEFAULT 'adjudicating' CONSTRAINT resolution_reviews_stage_check CHECK (stage IN ('adjudicating', 'human')),
    status VARCHAR(64) NOT NULL DEFAULT 'pending' CONSTRAINT resolution_reviews_status_check CHECK (status IN ('pending', 'merged', 'kept')),
    created_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
    decided_at DATETIME(6),
    decided_by BINARY(16),
    CONSTRAINT resolution_reviews_kb_id_fkey FOREIGN KEY (kb_id) REFERENCES knowledge_bases (id) ON DELETE CASCADE,
    CONSTRAINT resolution_reviews_left_id_fkey FOREIGN KEY (left_id) REFERENCES entities (id) ON DELETE CASCADE,
    CONSTRAINT resolution_reviews_right_id_fkey FOREIGN KEY (right_id) REFERENCES entities (id) ON DELETE CASCADE,
    CONSTRAINT resolution_reviews_decided_by_fkey FOREIGN KEY (decided_by) REFERENCES users (id)
) DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_bin;

ALTER TABLE resolution_reviews ADD COLUMN live_resolution_reviews_pair_idx TINYINT AS (IF(status = 'pending', 1, NULL)) STORED;

CREATE UNIQUE INDEX resolution_reviews_pair_idx ON resolution_reviews (kb_id, (least(left_id, right_id)), (greatest(left_id, right_id)), live_resolution_reviews_pair_idx);

CREATE INDEX resolution_reviews_kb_pending_idx ON resolution_reviews (status, kb_id, created_at);

-- LLM 裁决缓存：同一对（名字 + 上下文摘要哈希）不重复付费；same 为 NULL 表示模型也不确定
CREATE TABLE resolution_verdicts (
    kb_id BINARY(16) NOT NULL,
    pair_key VARCHAR(255) NOT NULL,
    same TINYINT(1),
    confidence FLOAT NOT NULL DEFAULT 0,
    model VARCHAR(255),
    created_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
    CONSTRAINT resolution_verdicts_pkey PRIMARY KEY (kb_id, pair_key),
    CONSTRAINT resolution_verdicts_kb_id_fkey FOREIGN KEY (kb_id) REFERENCES knowledge_bases (id) ON DELETE CASCADE
) DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_bin;

-- 合并日志：记录被移动/作废的事实与目标实体画像快照，支持精确回滚
CREATE TABLE entity_merges (
    id BINARY(16) PRIMARY KEY,
    kb_id BINARY(16) NOT NULL,
    source_id BINARY(16) NOT NULL,
    target_id BINARY(16) NOT NULL,
    moved_subject_facts JSON NOT NULL,
    moved_object_facts JSON NOT NULL,
    invalidated_facts JSON NOT NULL,
    -- 合并后时态对账产生的修正行（成因是合并本身，回滚时随之撤销）
    temporal_corrections JSON NOT NULL,
    target_profile_before VECTOR(1024),
    target_profile_n_before INTEGER NOT NULL DEFAULT 0,
    -- 类型调和（concept 目标被具体类型升格）的回滚快照
    target_type_before BINARY(16),
    -- NULL = 自动合并（LLM 裁决高置信）
    merged_by BINARY(16),
    reason TEXT,
    created_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
    reverted_at DATETIME(6),
    CONSTRAINT entity_merges_kb_id_fkey FOREIGN KEY (kb_id) REFERENCES knowledge_bases (id) ON DELETE CASCADE,
    CONSTRAINT entity_merges_source_id_fkey FOREIGN KEY (source_id) REFERENCES entities (id) ON DELETE CASCADE,
    CONSTRAINT entity_merges_target_id_fkey FOREIGN KEY (target_id) REFERENCES entities (id) ON DELETE CASCADE,
    CONSTRAINT entity_merges_target_type_before_fkey FOREIGN KEY (target_type_before) REFERENCES entity_types (id),
    CONSTRAINT entity_merges_merged_by_fkey FOREIGN KEY (merged_by) REFERENCES users (id)
) DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_bin;

CREATE INDEX entity_merges_kb_idx ON entity_merges (kb_id, created_at);
