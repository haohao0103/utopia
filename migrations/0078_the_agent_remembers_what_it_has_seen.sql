-- 0061 · cut 1.1：代理记得自己看过什么。
--
-- 第一次真跑（bench4，100 篇）：送去 120 条形状，35 条进了提案，其余 85 条没有任何记录，
-- 下一轮按陈述数排序又是它们排在最前——每轮七成 token 花在模型已经看过、已经决定不提的
-- 形状上。同一轮里模型答"本体里已经有"的（陈述最多的那些：died in → placeOfDeath、
-- wrote → author）也被丢掉了，而那正是审核队列要的判断。
--
-- 每条送去的形状记一行：提了、已有、没提。提了的不再送（采纳后由对齐重判，拒绝了人已说过）；
-- 已有与没提的，等词表变了再送——basis 是看它时词表（类键 + 属性键）的指纹。
CREATE TABLE ontology_agent_reviews (
    kb_id BINARY(16) NOT NULL,
    -- phrase | kind_word
    kind VARCHAR(64) NOT NULL CONSTRAINT ontology_agent_reviews_kind_check CHECK (kind IN ('phrase', 'kind_word')),
    -- phrase: {"phrase","subject","object","value"}；kind_word: {"kind_word"}
    shape JSON NOT NULL,
    -- proposed | existing | declined
    outcome VARCHAR(255) NOT NULL CONSTRAINT ontology_agent_reviews_outcome_check CHECK (outcome IN ('proposed', 'existing', 'declined')),
    -- proposed: 提案的 section:key；existing: 已有元素的键
    target VARCHAR(255),
    -- 看它时词表的指纹
    basis VARCHAR(255) NOT NULL,
    reviewed_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
    shape_key VARCHAR(512) AS (CAST(shape AS CHAR(512))) STORED,
    CONSTRAINT ontology_agent_reviews_kb_id_fkey FOREIGN KEY (kb_id) REFERENCES knowledge_bases (id) ON DELETE CASCADE
) DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_bin;

-- [OB] 生成列不能作主键，降级为唯一索引（列仍 NOT NULL）
CREATE UNIQUE INDEX ontology_agent_reviews_pkey ON ontology_agent_reviews (kb_id, kind, shape_key);
