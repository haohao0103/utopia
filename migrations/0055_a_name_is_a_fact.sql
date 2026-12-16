-- 名字是关于实体的一条事实（0041 决定 1）。
--
-- 从前一个实体的名字分两处放：`entities.canonical_name` 一个，`entities.aliases` 一串。
-- 别名只有合并会写，没有出处、没有时间、撤不回单个，抽取读到的「简称海探1」进不来。
-- 现在每个名字都是 `known_as` 这条内建属性上的一条值事实：`object_value = {"value": 名字}`，
-- `object_id` 为空——**不成节点**，画布只画带 object_id 的边，和数量值走同一个通道（#586）。
-- 时态引擎只对声明了 functional / inverse_functional 的状态关系收口、记冲突，`known_as`
-- 两者都不是（重名本来就有），第二个名字不会关掉第一个。
--
-- `canonical_name` 留着，是界面上显示的那一个，同时它也是一条名字事实。
--
-- **已经合并掉的实体要小心。** 它的名字现在躺在存活者的 `aliases` 里，合并日志
-- `entity_merges` 靠 `moved_subject_facts` 记「搬过哪些事实」、撤回时按它搬回去。
-- 名字变成事实之后，新的合并会把名字事实当普通事实搬、撤回时搬回来，不用任何特判。
-- 迁移时已经在合并状态的那些，要补成「当初就是这么搬的」：
--   它的名字事实挂到合并链末端的存活者身上，并把这条事实的 id 追加进链上每一条
--   未撤回合并的 `moved_subject_facts`——撤回链上任何一环，名字都跟着那一环回去；
--   存活者已经有同一个名字（重名合并最常见：「Apple」并进「Apple」），就把它作废，
--   并同样追加进链上每一条的 `invalidated_facts`——合并本来就会这样去重，撤回时一并复活。

-- 0. 用户自己建过一条 key 叫 known_as 的关系：让出 key，它的事实原样留着（只是 key 变了，
--    标签不动）。不让的话下面第 1 步什么也不插，名字全写到那条非内建的关系上，
--    而所有读名字的地方只认内建的那条
UPDATE relation_types SET `key` = CONCAT('known_as_', left(id, 8))
 WHERE `key` = 'known_as' AND NOT builtin;

-- 1. 每个库一条内建属性。按需也会建（`names::ensure_known_as`），这里给存量库补上
-- [OB-TODO] INSERT INTO relation_types (id, kb_id, key, label, kind, datatype, temporal, builtin, description)
-- [OB-TODO] SELECT gen_random_uuid(), k.id, 'known_as', 'known as', 'attribute', 'text', 'state', TRUE,
-- [OB-TODO]        'A name a text uses for this entity. Each name is a fact with its source and both clocks; a name is a value and never becomes a node.'
-- [OB-TODO]   FROM knowledge_bases k
-- [OB-TODO] ON CONFLICT (kb_id, key) DO NOTHING

-- 2. 存活实体的本名
INSERT INTO facts (id, kb_id, subject_id, predicate_id, object_value, recorded_at, attested_from, confidence)
SELECT UUID_TO_BIN(UUID()), e.kb_id, e.id, r.id, JSON_OBJECT('value', e.canonical_name),
       e.created_at, e.created_at, 1.0
  FROM entities e
  JOIN relation_types r ON r.kb_id = e.kb_id AND r.`key` = 'known_as'
 WHERE e.merged_into IS NULL;

-- 3. 已合并实体：沿 merged_into 走到存活者，记下经过的每个节点。
--
-- **下面每一步都是一次扫描加连接，不是逐行子查询。** 临时表没有索引、每行一个相关
-- 子查询的写法，在 20 万实体、4.5 万合并的库上要八分钟以上（三段各两分钟到四分钟）；
-- 迁移跑在一个事务里，那段时间整库写不进去
-- [OB-TODO] CREATE TEMP TABLE name_walk ON COMMIT DROP AS
-- [OB-TODO] WITH RECURSIVE walk(origin, node, depth) AS (
-- [OB-TODO]     SELECT e.id, e.id, 0 FROM entities e WHERE e.merged_into IS NOT NULL
-- [OB-TODO]     UNION ALL
-- [OB-TODO]     SELECT w.origin, e.merged_into, w.depth + 1
-- [OB-TODO]       FROM walk w JOIN entities e ON e.id = w.node
-- [OB-TODO]      WHERE e.merged_into IS NOT NULL AND w.depth < 64
-- [OB-TODO] )
-- [OB-TODO] SELECT origin, node, depth FROM walk

-- [OB-TODO] CREATE INDEX ON name_walk (origin)

-- [OB-TODO] ANALYZE name_walk

-- 链末端就是深度最大的那个节点
-- [OB-TODO] CREATE TEMP TABLE merged_names ON COMMIT DROP AS
-- [OB-TODO] SELECT gen_random_uuid() AS fact_id, x.id AS origin, x.kb_id, x.canonical_name, x.created_at,
-- [OB-TODO]        s.survivor
-- [OB-TODO]   FROM entities x
-- [OB-TODO]   JOIN (SELECT DISTINCT ON (origin) origin, node AS survivor
-- [OB-TODO]           FROM name_walk ORDER BY origin, depth DESC) s ON s.origin = x.id
-- [OB-TODO]  WHERE x.merged_into IS NOT NULL

-- [OB-TODO] CREATE INDEX ON merged_names (origin)

-- [OB-TODO] ANALYZE merged_names

-- [OB-TODO] INSERT INTO facts (id, kb_id, subject_id, predicate_id, object_value, recorded_at, attested_from, confidence)
-- [OB-TODO] SELECT m.fact_id, m.kb_id, m.survivor, r.id, jsonb_build_object('value', m.canonical_name),
-- [OB-TODO]        m.created_at, m.created_at, 1.0
-- [OB-TODO]   FROM merged_names m
-- [OB-TODO]   JOIN relation_types r ON r.kb_id = m.kb_id AND r.key = 'known_as'

-- 链上经过节点 N 的每个名字，都记进 source 为 N 的那条未撤回合并
-- [OB-TODO] UPDATE entity_merges em
-- [OB-TODO]    SET moved_subject_facts = em.moved_subject_facts || moved.fact_ids
-- [OB-TODO]   FROM (SELECT w.node AS source_id, array_agg(m.fact_id ORDER BY m.fact_id) AS fact_ids
-- [OB-TODO]           FROM merged_names m JOIN name_walk w ON w.origin = m.origin
-- [OB-TODO]          GROUP BY w.node) moved
-- [OB-TODO]  WHERE em.source_id = moved.source_id AND em.reverted_at IS NULL

-- 同一个存活者身上重复的名字：存活者自己的本名留着，合并来的里面留最早记下的，其余作废
-- [OB-TODO] CREATE TEMP TABLE merged_name_dups ON COMMIT DROP AS
-- [OB-TODO] SELECT fact_id, origin FROM (
-- [OB-TODO]     SELECT m.fact_id, m.origin,
-- [OB-TODO]            lower(s.canonical_name) = lower(m.canonical_name) AS same_as_survivor,
-- [OB-TODO]            row_number() OVER (PARTITION BY m.survivor, lower(m.canonical_name)
-- [OB-TODO]                               ORDER BY m.created_at, m.fact_id) AS nth
-- [OB-TODO]       FROM merged_names m
-- [OB-TODO]       JOIN entities s ON s.id = m.survivor
-- [OB-TODO] ) d
-- [OB-TODO]  WHERE same_as_survivor OR nth > 1

-- [OB-TODO] UPDATE facts f SET invalidated_at = now()
-- [OB-TODO]   FROM merged_name_dups d
-- [OB-TODO]  WHERE f.id = d.fact_id

-- [OB-TODO] UPDATE entity_merges em
-- [OB-TODO]    SET invalidated_facts = em.invalidated_facts || dup.fact_ids
-- [OB-TODO]   FROM (SELECT w.node AS source_id, array_agg(d.fact_id ORDER BY d.fact_id) AS fact_ids
-- [OB-TODO]           FROM merged_name_dups d JOIN name_walk w ON w.origin = d.origin
-- [OB-TODO]          GROUP BY w.node) dup
-- [OB-TODO]  WHERE em.source_id = dup.source_id AND em.reverted_at IS NULL

-- 4. 存活者别名里剩下的（不对应任何已合并实体本名的，理论上不该有，有就照记）
-- [OB-TODO] INSERT INTO facts (id, kb_id, subject_id, predicate_id, object_value, recorded_at, attested_from, confidence)
-- [OB-TODO] SELECT gen_random_uuid(), e.kb_id, e.id, r.id, jsonb_build_object('value', a.alias),
-- [OB-TODO]        e.updated_at, e.updated_at, 1.0
-- [OB-TODO]   FROM entities e
-- [OB-TODO]   JOIN relation_types r ON r.kb_id = e.kb_id AND r.key = 'known_as'
-- [OB-TODO]   CROSS JOIN LATERAL (SELECT DISTINCT ON (lower(x)) x AS alias FROM unnest(e.aliases) x) a
-- [OB-TODO]  WHERE e.merged_into IS NULL
-- [OB-TODO]    AND NOT EXISTS (SELECT 1 FROM facts f
-- [OB-TODO]                     WHERE f.subject_id = e.id AND f.predicate_id = r.id
-- [OB-TODO]                       AND lower(f.object_value->>'value') = lower(a.alias))

ALTER TABLE entities DROP COLUMN aliases;

-- 召回按名字等值查：值事实的小写值上建索引（数量值也在里面，不妨碍）
CREATE INDEX facts_value_text_idx ON facts (kb_id, (CAST(lower(JSON_EXTRACT(object_value, '$.value')) AS CHAR(512))), invalidated_at, (CAST(object_value AS CHAR(512))));
