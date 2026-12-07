-- 0076 · A schema proposes the ontology and the data verifies it (cut 1).
--
-- 库表这条路从前只提口径（concept_mappings），缺类时还会悄悄建类——一条写本体的
-- agent 路径，0012 不许。现在探索也走提案：类、属性、验证过的关系进 ontology_proposals，
-- 来路多一种 `exploration`，采纳走 0061 同一个 adopt()。
--
-- 列画像是证据，SQL 算的，不是模型说的：采样行数、distinct 比例（≥95% 读作唯一）、
-- 空值比例、低基数枚举值（至多 20 个，高基数列永不采值）、日期格式、数值范围。
-- 它喂提案提示词，也上评审卡片——模型判断，SQL 计数。
CREATE TABLE column_profiles (
    kb_id           UUID NOT NULL REFERENCES knowledge_bases(id) ON DELETE CASCADE,
    data_source_id  UUID NOT NULL REFERENCES data_sources(id) ON DELETE CASCADE,
    schema_name     TEXT NOT NULL,
    table_name      TEXT NOT NULL,
    column_name     TEXT NOT NULL,
    sampled_rows    BIGINT NOT NULL,
    -- 采样内 distinct / 采样行数；1.0 = 采样内全唯一
    distinct_ratio  NUMERIC(6,4) NOT NULL,
    null_ratio      NUMERIC(6,4) NOT NULL,
    -- 低基数列的枚举值（≤20）；高基数列是空数组——值不采，比例照算
    distinct_values JSONB NOT NULL DEFAULT '[]',
    date_format     TEXT,
    num_min         TEXT,
    num_max         TEXT,
    profiled_at     TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (kb_id, data_source_id, schema_name, table_name, column_name)
);
CREATE INDEX column_profiles_table
    ON column_profiles (kb_id, data_source_id, schema_name, table_name);

-- CHECK 是列级的匿名约束，加值要按生成的名字删了重建
ALTER TABLE ontology_proposals
    DROP CONSTRAINT ontology_proposals_proposed_by_check;
ALTER TABLE ontology_proposals
    ADD CONSTRAINT ontology_proposals_proposed_by_check
        CHECK (proposed_by IN ('suggest', 'agent', 'exploration'));

-- 证据：样本值、验证结果、来源表列——评审页要展示的、可查证的东西（0012）
ALTER TABLE ontology_proposals
    ADD COLUMN evidence JSONB NOT NULL DEFAULT '{}';