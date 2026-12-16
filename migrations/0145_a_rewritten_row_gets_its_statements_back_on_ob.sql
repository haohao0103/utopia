-- 0096 的 OB 形态：改写出来的行找回它由哪些陈述算出。
--
-- 0096 原脚本用 PL/pgSQL 的 DO 块、ON COMMIT DROP 临时表、DISTINCT ON 与
-- UPDATE ... FROM，这些在 OceanBase（MySQL 模式）里都用不了。0096 文件本身已经
-- 以注释形态记在 sqlx 版本表里（改它会让校验和对不上，见 `db::migrate_mysql`），
-- 所以可执行形态另起这一条，语义一一对应：
--   DISTINCT ON (fact_id) ORDER BY depth   → ROW_NUMBER() OVER (...) = 1
--   IS NOT DISTINCT FROM                   → <=>
--   UPDATE ... FROM                        → UPDATE ... JOIN ...
--   ON CONFLICT DO NOTHING                 → ON DUPLICATE KEY UPDATE（空改）
--   now()                                  → now(6)（记录轴列要微秒精度）
--   GET DIAGNOSTICS / RAISE NOTICE         → 去掉
--
-- OB 不允许临时表（obproxy 1235），中间结果落在带固定前缀的普通表里；开头先
-- DROP IF EXISTS，结尾再全删掉，同一条脚本反复跑也不会撞表名。

DROP TABLE IF EXISTS _migration_0096_repair_duplicates;
DROP TABLE IF EXISTS _migration_0096_repair_implied;
DROP TABLE IF EXISTS _migration_0096_repair_statements;
DROP TABLE IF EXISTS _migration_0096_repair_chain;
DROP TABLE IF EXISTS _migration_0096_repair_rows;

-- 修正行与它最近的来源行（depth = 从修正行往上走几步到它）；每一步都是同一个事务里的改写
CREATE TABLE _migration_0096_repair_rows AS
WITH RECURSIVE up (fact_id, prev, depth) AS (
    SELECT f.id, p.id, 1
      FROM facts f
      JOIN facts p ON p.id = f.supersedes AND p.invalidated_at = f.recorded_at
     WHERE f.layer = 'typed' AND f.invalidated_at IS NULL
       AND f.from_statement_id IS NULL AND NOT f.implied
    UNION ALL
    SELECT up.fact_id, pp.id, up.depth + 1
      FROM up
      JOIN facts p ON p.id = up.prev
      JOIN facts pp ON pp.id = p.supersedes AND pp.invalidated_at = p.recorded_at
     WHERE p.from_statement_id IS NULL AND NOT p.implied
)
SELECT fact_id, depth, from_statement_id, implied
  FROM (SELECT up.fact_id, up.depth, p.from_statement_id, p.implied,
               ROW_NUMBER() OVER (PARTITION BY up.fact_id ORDER BY up.depth) AS rn
          FROM up
          JOIN facts p ON p.id = up.prev
         WHERE p.from_statement_id IS NOT NULL OR p.implied) ranked
 WHERE rn = 1;

-- 链上的每一行：修正行自己，一直到来源行
CREATE TABLE _migration_0096_repair_chain AS
WITH RECURSIVE down (fact_id, member, depth) AS (
    SELECT r.fact_id, r.fact_id, 0 FROM _migration_0096_repair_rows r
    UNION ALL
    SELECT down.fact_id, f.supersedes, down.depth + 1
      FROM down
      JOIN facts f ON f.id = down.member
      JOIN _migration_0096_repair_rows r ON r.fact_id = down.fact_id
     WHERE f.supersedes IS NOT NULL AND down.depth < r.depth
)
SELECT fact_id, member FROM down;

-- 找回的陈述与规则来源
CREATE TABLE _migration_0096_repair_statements AS
SELECT fact_id, from_statement_id AS statement_id
  FROM _migration_0096_repair_rows
 WHERE from_statement_id IS NOT NULL
UNION
SELECT c.fact_id, s.statement_id
  FROM _migration_0096_repair_chain c
  JOIN typed_fact_sources s ON s.fact_id = c.member;

CREATE TABLE _migration_0096_repair_implied AS
SELECT DISTINCT c.fact_id, i.rule_id, i.statement_id, i.entity_id
  FROM _migration_0096_repair_chain c
  JOIN implied_fact_sources i ON i.fact_id = c.member;

-- 物化之后照同一陈述（或同一规则的同一来源）重算出来的重复行
CREATE TABLE _migration_0096_repair_duplicates AS
SELECT DISTINCT r.fact_id, d.id AS duplicate
  FROM _migration_0096_repair_rows r
  JOIN facts f ON f.id = r.fact_id
  JOIN facts d ON d.kb_id = f.kb_id AND d.id <> f.id
              AND d.layer = 'typed' AND d.invalidated_at IS NULL
              AND d.subject_id = f.subject_id
              AND d.predicate_id <=> f.predicate_id
              AND d.object_id <=> f.object_id
              AND d.object_value <=> f.object_value
 WHERE NOT EXISTS (SELECT 1 FROM _migration_0096_repair_rows x WHERE x.fact_id = d.id)
   AND (EXISTS (SELECT 1 FROM _migration_0096_repair_statements s
                 WHERE s.fact_id = r.fact_id
                   AND (s.statement_id = d.from_statement_id
                        OR EXISTS (SELECT 1 FROM typed_fact_sources t
                                    WHERE t.fact_id = d.id AND t.statement_id = s.statement_id)))
        OR EXISTS (SELECT 1 FROM _migration_0096_repair_implied i
                    JOIN implied_fact_sources x ON x.fact_id = d.id AND x.rule_id = i.rule_id
                   WHERE i.fact_id = r.fact_id
                     AND x.statement_id <=> i.statement_id
                     AND x.entity_id <=> i.entity_id));

UPDATE facts f
  JOIN _migration_0096_repair_rows r ON r.fact_id = f.id
   SET f.from_statement_id = r.from_statement_id, f.implied = r.implied;

INSERT INTO typed_fact_sources (fact_id, statement_id)
SELECT fact_id, statement_id FROM (
    SELECT fact_id, statement_id FROM _migration_0096_repair_statements
    UNION
    SELECT d.fact_id, t.statement_id
      FROM _migration_0096_repair_duplicates d
      JOIN typed_fact_sources t ON t.fact_id = d.duplicate
) sources
ON DUPLICATE KEY UPDATE fact_id = typed_fact_sources.fact_id;

INSERT INTO implied_fact_sources (fact_id, rule_id, statement_id, entity_id)
SELECT fact_id, rule_id, statement_id, entity_id FROM (
    SELECT fact_id, rule_id, statement_id, entity_id FROM _migration_0096_repair_implied
    UNION
    SELECT d.fact_id, x.rule_id, x.statement_id, x.entity_id
      FROM _migration_0096_repair_duplicates d
      JOIN implied_fact_sources x ON x.fact_id = d.duplicate
) sources
ON DUPLICATE KEY UPDATE fact_id = implied_fact_sources.fact_id;

UPDATE facts
   SET invalidated_at = now(6)
 WHERE id IN (SELECT duplicate FROM _migration_0096_repair_duplicates)
   AND invalidated_at IS NULL;

DROP TABLE IF EXISTS _migration_0096_repair_duplicates;
DROP TABLE IF EXISTS _migration_0096_repair_implied;
DROP TABLE IF EXISTS _migration_0096_repair_statements;
DROP TABLE IF EXISTS _migration_0096_repair_chain;
DROP TABLE IF EXISTS _migration_0096_repair_rows;