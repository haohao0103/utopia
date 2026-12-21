-- 抽取质量审计（诊断用，启发式）。
--
-- 用法（mysql 客户端）：
--   mysql --table --default-character-set=utf8mb4 \
--     --init-command="SET @kb_text='<uuid>'" utopia < scripts/bench/audit.sql
--
-- 也可以在会话里先执行 SET @kb_text='<uuid>'; 再 source 本文件。

SET @kb = UUID_TO_BIN(@kb_text);

DROP TEMPORARY TABLE IF EXISTS ent;
CREATE TEMPORARY TABLE ent AS
  SELECT e.id, e.canonical_name AS name, t.`key` AS type
    FROM entities e LEFT JOIN entity_types t ON t.id = e.type_id
   WHERE e.kb_id = @kb AND e.merged_into IS NULL;

DROP TEMPORARY TABLE IF EXISTS fx;
CREATE TEMPORARY TABLE fx AS
  SELECT f.id, f.subject_id, f.object_id, s.canonical_name AS subj, o.canonical_name AS obj,
         JSON_UNQUOTE(JSON_EXTRACT(f.object_value, '$.value')) AS val,
         JSON_UNQUOTE(JSON_EXTRACT(f.object_value, '$')) AS raw_val,
         COALESCE(rt.`key`,
                  (SELECT fe.proposed_predicate FROM fact_evidence fe
                    WHERE fe.fact_id = f.id LIMIT 1)) AS pred,
         rt.id IS NOT NULL AS bound,
         rt.`key` = 'known_as' AS is_name,
         f.valid_from, f.valid_to, f.confidence,
         (SELECT fe.quote FROM fact_evidence fe
           WHERE fe.fact_id = f.id AND fe.quote IS NOT NULL LIMIT 1) AS quote
    FROM facts f
    JOIN entities s ON s.id = f.subject_id
    LEFT JOIN entities o ON o.id = f.object_id
    LEFT JOIN relation_types rt ON rt.id = f.predicate_id
   WHERE f.kb_id = @kb AND f.invalidated_at IS NULL;

SELECT '== 总量' AS section;
SELECT (SELECT count(*) FROM ent) AS entities,
       (SELECT count(*) FROM fx WHERE NOT COALESCE(is_name, 0)) AS facts,
       (SELECT count(*) FROM fx WHERE NOT COALESCE(is_name, 0) AND NOT bound) AS unbound_facts,
       (SELECT count(DISTINCT pred) FROM fx WHERE NOT COALESCE(is_name, 0)) AS distinct_predicates;

SELECT '== A 名字像描述：小写开头 / 含数字+小写词 / 超过 7 个词 / 带 this·that·such·dated·as amended' AS section;
SELECT name, type FROM ent
 WHERE name REGEXP '^[a-z]'
    OR name REGEXP '[0-9].* [a-z]{3,}'
    OR REGEXP_LIKE(TRIM(name), '^([^[:space:]]+[[:space:]]+){7,}[^[:space:]]+$')
    OR LOWER(name) REGEXP '^(this|that|such|said|the said)[[:space:]]'
    OR LOWER(name) REGEXP '[[:space:]](dated|as amended)([^[:alnum:]]|$)'
 ORDER BY name LIMIT 25;
SELECT count(*) AS a_count FROM ent
 WHERE name REGEXP '^[a-z]'
    OR name REGEXP '[0-9].* [a-z]{3,}'
    OR REGEXP_LIKE(TRIM(name), '^([^[:space:]]+[[:space:]]+){7,}[^[:space:]]+$')
    OR LOWER(name) REGEXP '^(this|that|such|said|the said)[[:space:]]'
    OR LOWER(name) REGEXP '[[:space:]](dated|as amended)([^[:alnum:]]|$)';

SELECT '== B 别名比本名长且包含本名（可能是下属/描述，不是别名）' AS section;
SELECT e.name, f.val AS alias FROM fx f JOIN ent e ON e.id = f.subject_id
 WHERE f.is_name AND CHAR_LENGTH(f.val) > CHAR_LENGTH(e.name)
   AND POSITION(LOWER(e.name) IN LOWER(f.val)) > 0
 LIMIT 15;

SELECT '== C 大小写/空白归一后同名的多个实体' AS section;
SELECT LOWER(TRIM(REGEXP_REPLACE(name, '[[:space:]]+', ' '))) AS norm,
       count(*),
       GROUP_CONCAT(DISTINCT COALESCE(type, '-') ORDER BY type SEPARATOR ',') AS types
  FROM ent
 GROUP BY 1
HAVING count(*) > 1
 ORDER BY 2 DESC
 LIMIT 15;

SELECT '== D 一个名字是另一个名字 + 尾巴（dated/of/the/逗号…）且同类型' AS section;
SELECT a.name AS shorter, b.name AS longer
  FROM ent a JOIN ent b ON a.id <> b.id AND COALESCE(a.type, '') = COALESCE(b.type, '')
 WHERE CHAR_LENGTH(b.name) > CHAR_LENGTH(a.name) + 3
   AND LOWER(b.name) LIKE CONCAT(LOWER(a.name), ' %')
 LIMIT 20;

SELECT '== E 值事实：值（去掉空白与逗号）不在引文里' AS section;
SELECT subj, pred, LEFT(val, 40) AS val, LEFT(quote, 90) AS quote FROM fx
 WHERE NOT COALESCE(is_name, 0) AND val IS NOT NULL AND quote IS NOT NULL
   AND POSITION(
         LOWER(REGEXP_REPLACE(val, '[[:space:],]', '')) IN
         LOWER(REGEXP_REPLACE(quote, '[[:space:],]', ''))) = 0
   AND val NOT REGEXP '^[0-9]{4}-[0-9]{2}(-[0-9]{2})?$'
 LIMIT 15;
SELECT count(*) AS e_count FROM fx
 WHERE NOT COALESCE(is_name, 0) AND val IS NOT NULL AND quote IS NOT NULL
   AND POSITION(
         LOWER(REGEXP_REPLACE(val, '[[:space:],]', '')) IN
         LOWER(REGEXP_REPLACE(quote, '[[:space:],]', ''))) = 0
   AND val NOT REGEXP '^[0-9]{4}-[0-9]{2}(-[0-9]{2})?$';

SELECT '== F 关系事实：宾语名字的首词不在引文里（可能挂错了宾语）' AS section;
SELECT subj, pred, obj, LEFT(quote, 90) AS quote FROM fx
 WHERE object_id IS NOT NULL AND quote IS NOT NULL
   AND POSITION(LOWER(SUBSTRING_INDEX(obj, ' ', 1)) IN LOWER(quote)) = 0
 LIMIT 15;
SELECT count(*) AS f_count,
       (SELECT count(*) FROM fx WHERE object_id IS NOT NULL) AS relation_facts
  FROM fx
 WHERE object_id IS NOT NULL AND quote IS NOT NULL
   AND POSITION(LOWER(SUBSTRING_INDEX(obj, ' ', 1)) IN LOWER(quote)) = 0;

SELECT '== G 关系事实：主语名字的首词也不在引文里' AS section;
SELECT count(*) AS g_count FROM fx
 WHERE NOT COALESCE(is_name, 0) AND quote IS NOT NULL
   AND POSITION(LOWER(SUBSTRING_INDEX(subj, ' ', 1)) IN LOWER(quote)) = 0;

SELECT '== H 没有起点、但引文里写着年份的状态事实' AS section;
SELECT subj, pred, COALESCE(obj, LEFT(val, 30)) AS what, LEFT(quote, 90) AS quote FROM fx
 WHERE NOT COALESCE(is_name, 0) AND valid_from IS NULL
   AND quote REGEXP '(19|20)[0-9]{2}'
 LIMIT 10;
SELECT count(*) AS h_count FROM fx
 WHERE NOT COALESCE(is_name, 0) AND valid_from IS NULL
   AND quote REGEXP '(19|20)[0-9]{2}';

SELECT '== I 最常见的未绑定谓词（说法泛滥/同义词）' AS section;
SELECT pred, count(*) FROM fx
 WHERE NOT COALESCE(is_name, 0) AND NOT bound
 GROUP BY 1 ORDER BY 2 DESC LIMIT 15;

SELECT '== J 孤立实体（除名字外没有任何事实）' AS section;
SELECT count(*) AS orphan_entities FROM ent e
 WHERE NOT EXISTS (
   SELECT 1 FROM fx f
    WHERE (f.subject_id = e.id OR f.object_id = e.id)
      AND NOT COALESCE(f.is_name, 0));
SELECT name, type FROM ent e
 WHERE NOT EXISTS (
   SELECT 1 FROM fx f
    WHERE (f.subject_id = e.id OR f.object_id = e.id)
      AND NOT COALESCE(f.is_name, 0))
 LIMIT 12;