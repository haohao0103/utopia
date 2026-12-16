-- 0116 和 0123 都把 job_priority 标成 [OB-TODO] 留在这里：OB 不接受 PG 的
-- CREATE OR REPLACE FUNCTION，也建不了依赖存储函数的索引，于是这个函数和它的索引
-- 一起被去掉了。认领语句 claim_one 仍然调用 job_priority(kind)，在 OB 上会报 1305。
--
-- 名单取 0123 的那份（比 0116 多了 materialize_typed）。优先级从 kind 算出来，不调
-- 对话模型的是 0，其余是 1。改成名单要在新的迁移里 DROP FUNCTION 再建。
--
-- 依赖这个函数的索引在 OB 上建不了（1064），排序因此要走 filesort；claim_one 的
-- WHERE status = 'queued' 仍能走 jobs_claim_idx 的前缀
CREATE FUNCTION job_priority(kind VARCHAR(255)) RETURNS SMALLINT DETERMINISTIC NO SQL
  RETURN CASE WHEN kind IN ('sync_source', 'process_document', 'hydrate_rss_entry',
                            'embed_ontology', 'memory_ingest', 'build_vector_index',
                            'materialize_inferences', 'materialize_typed', 'noop')
              THEN 0 ELSE 1 END