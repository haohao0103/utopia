-- 0101 的 OB 形态：这之前规则算出的行，见证跟着它读的陈述走。
--
-- 0101 原脚本是一条 `UPDATE ... FROM (SELECT ... array_agg ...)[1]`。
-- OceanBase（MySQL 模式）不支持 UPDATE ... FROM，也没有 array_agg 的下标写法。
-- 0101 文件本身已经以注释形态记在 sqlx 版本表里（改它校验和对不上），所以可执行
-- 形态另起这一条，语义一一对应：
--   UPDATE ... FROM                    → UPDATE ... JOIN ...
--   IS DISTINCT FROM                   → NOT (a <=> b)
--   array_agg(... ORDER BY at NULLS LAST, id)[1] → ROW_NUMBER() OVER (...) = 1
-- 其余列与条件照抄。

UPDATE facts t
  JOIN (
        SELECT u.fact_id, MIN(s.attested_from) AS att_at
          FROM (SELECT fact_id, statement_id FROM typed_fact_sources
                UNION ALL
                SELECT fact_id, statement_id FROM implied_fact_sources) u
          LEFT JOIN facts s ON s.id = u.statement_id
         GROUP BY u.fact_id
       ) at_src ON at_src.fact_id = t.id
  JOIN (
        SELECT fact_id, attested_by AS att_by
          FROM (SELECT u.fact_id,
                       s.attested_by,
                       ROW_NUMBER() OVER (PARTITION BY u.fact_id
                                          ORDER BY (s.attested_from IS NULL),
                                                   s.attested_from, s.id) AS rn
                  FROM (SELECT fact_id, statement_id FROM typed_fact_sources
                        UNION ALL
                        SELECT fact_id, statement_id FROM implied_fact_sources) u
                  LEFT JOIN facts s ON s.id = u.statement_id) ranked
         WHERE rn = 1
       ) by_src ON by_src.fact_id = t.id
   SET t.attested_from = at_src.att_at, t.attested_by = by_src.att_by
 WHERE t.layer = 'typed'
   AND (t.implied OR EXISTS (SELECT 1 FROM typed_fact_sources ts WHERE ts.fact_id = t.id))
   AND NOT (t.attested_from <=> at_src.att_at AND t.attested_by <=> by_src.att_by);