-- 0076 · cut 2：验证失败的关系候选也进代理的记忆（0078 同一张表）。
--
-- 三闸（值包含 → join 探测 → 稠密 id 巧合守卫）拦下的候选完全不进提案队列——
-- 评审的人对一条数据已经否掉的关系无事可做。但「没提」要有记录：下一轮数据没变
-- （画像指纹没变）就不再重测，省一次 join 探测；数据变了再验一次。
-- kind 加一档 relation_candidate，shape 记 {"source","from","to"}（表列全名）。
-- 再加 junction_table：junction 判定是确定性的、不产生任何提案，增量编译
-- （看提案队列）看不见它——判定本身记进这里，下一轮不再白送一次模型。
-- shape 记 {"source","table"}。
ALTER TABLE ontology_agent_reviews
    DROP CONSTRAINT ontology_agent_reviews_kind_check;
ALTER TABLE ontology_agent_reviews
    ADD CONSTRAINT ontology_agent_reviews_kind_check
        CHECK (kind IN ('phrase', 'kind_word', 'relation_candidate', 'junction_table'));