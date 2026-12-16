-- 人改过区间的行自己记着改的是哪一端（#970，#976 合并时的评审）。
--
-- #976 让事实行说出「这一段是人改过的」：顺着 supersedes 链找 `fact.time_corrected` 审计。
-- 那条审计是修正路由在改完之后尽力写的（写失败不回滚，拿不到快照就不写），它一丢，
-- 行上就不再说这一段是人改的，而模型会把人改的日期当成原句说的。人也可能只改了一端：
-- 另一端仍是原句说的，行上却只能说「改过」。
--
-- `corrected_ends` 与 `end_derived` 一样随行写：`correct_interval` 在修正的同一个事务里
-- 比较旧行与新区间，哪一端（值或精度）变了记哪一端，与旧行已有的取并集；关上、改终点、
-- 搬主宾、认领属性这些改写原样带过去。人交来的是整段区间，改完时间线不再重画它：原来是
-- 时间线推出来的终点，人没改值也是把它钉住了，算人的那一端。
--   start  人改过起点
--   end    人改过终点（或钉住了时间线推出来的终点）
--   both   两端都是人的
-- NULL 是没人改过。
--
-- 回填：这一列之前改过的行，从审计里算。审计记在被改的那一行（改之前的行）上，`detail`
-- 自 #311 起记着改前的区间（`from`）与改后的（`to`）；被改的那一行还在表里（作废，不删），
-- 它的终点是不是推出来的也看得到。从每一条审计的那一行顺着 supersedes 往下走，修正行和
-- 它之后改写出来的每一行都算上这一次改了哪端，几次取并集。只填还空着的行，再跑一遍什么
-- 都不改。
-- OB 没有 `ADD COLUMN IF NOT EXISTS`，迁移又要能重放（测试跑两遍，第二遍什么都不改）：
-- 用 information_schema 挑出该跑的那条语句，再交给预处理语句执行。
SET @sql := (SELECT IF(COUNT(*) = 0,
                      'ALTER TABLE facts ADD COLUMN corrected_ends VARCHAR(255)',
                      'DO 0')
               FROM information_schema.columns
              WHERE table_schema = DATABASE() AND table_name = 'facts'
                AND column_name = 'corrected_ends');
PREPARE add_corrected_ends FROM @sql;
EXECUTE add_corrected_ends;
DEALLOCATE PREPARE add_corrected_ends;

SET @sql := (SELECT IF(COUNT(*) = 0,
                      'ALTER TABLE facts ADD CONSTRAINT facts_corrected_ends_check CHECK (corrected_ends IN (''start'', ''end'', ''both''))',
                      'DO 0')
               FROM information_schema.table_constraints
              WHERE table_schema = DATABASE() AND table_name = 'facts'
                AND constraint_name = 'facts_corrected_ends_check');
PREPARE add_corrected_ends_check FROM @sql;
EXECUTE add_corrected_ends_check;
DEALLOCATE PREPARE add_corrected_ends_check;

-- 回填。审计记在被改的那一行上，从那一行顺着 supersedes 往下走，修正行和它之后改写出来的
-- 每一行都算上这一次改了哪端（`bool_or` 写成 MAX(CASE ...)，`IS DISTINCT FROM` 写成
-- `NOT (a <=> b)`）。递归的部分先落进派生表，再与 facts 多表 UPDATE——OB 不允许临时表
-- （obproxy 1235），也不能边改边读同一张表。
UPDATE facts f
JOIN (
    WITH RECURSIVE down (fact_id, audit_id) AS (
        SELECT r.id, a.id
          FROM audit_events a
          JOIN facts r ON r.supersedes = a.target_id
         WHERE a.action = 'fact.time_corrected' AND a.target_id IS NOT NULL
        UNION
        SELECT r.id, down.audit_id
          FROM facts r
          JOIN down ON r.supersedes = down.fact_id
    ),
    changed AS (
        SELECT down.fact_id,
               MAX(CASE WHEN JSON_EXTRACT(a.detail, '$.from') IS NULL
                          OR JSON_EXTRACT(a.detail, '$.to') IS NULL
                          OR NOT (JSON_EXTRACT(a.detail, '$.from.valid_from')
                                  <=> JSON_EXTRACT(a.detail, '$.to.valid_from'))
                          OR NOT (JSON_EXTRACT(a.detail, '$.from.valid_from_precision')
                                  <=> JSON_EXTRACT(a.detail, '$.to.valid_from_precision'))
                        THEN 1 ELSE 0 END) AS start_changed,
               MAX(CASE WHEN JSON_EXTRACT(a.detail, '$.from') IS NULL
                          OR JSON_EXTRACT(a.detail, '$.to') IS NULL
                          OR NOT (JSON_EXTRACT(a.detail, '$.from.valid_to')
                                  <=> JSON_EXTRACT(a.detail, '$.to.valid_to'))
                          OR NOT (JSON_EXTRACT(a.detail, '$.from.valid_to_precision')
                                  <=> JSON_EXTRACT(a.detail, '$.to.valid_to_precision'))
                          OR COALESCE(t.end_derived, 0)
                        THEN 1 ELSE 0 END) AS end_changed
          FROM down
          JOIN audit_events a ON a.id = down.audit_id
          LEFT JOIN facts t ON t.id = a.target_id
         GROUP BY down.fact_id
    )
    SELECT fact_id, start_changed, end_changed FROM changed
) c ON f.id = c.fact_id
   SET f.corrected_ends = CASE WHEN c.start_changed = 1 AND c.end_changed = 1 THEN 'both'
                               WHEN c.start_changed = 1 THEN 'start'
                               ELSE 'end' END
 WHERE f.corrected_ends IS NULL
   AND (c.start_changed = 1 OR c.end_changed = 1);