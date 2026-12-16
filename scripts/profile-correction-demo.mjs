#!/usr/bin/env node
// 画像人群纠错本体 · Demo 初始化与闭环验收（三段式：业务上下文 → Agent 语义归一 → Utopia 确定性推导）
//
// 用法：
//   node scripts/profile-correction-demo.mjs             # 幂等执行 + 物化 + 验收
//   node scripts/profile-correction-demo.mjs --fresh     # 删除同名库后重建干净基线
//   node scripts/profile-correction-demo.mjs --verify    # 不写夹具，只重跑物化与验收
//
// 环境变量：
//   UTOPIA_BASE            默认 http://127.0.0.1:1516/api/v1
//   UTOPIA_DATABASE_URL    默认 mysql://utopia:utopia@127.0.0.1:2881/utopia
//   PROFILE_KB_NAME        默认 画像人群纠错Demo
//   UTOPIA_ACCOUNT_EMAIL / UTOPIA_ACCOUNT_PASSWORD  非演示模式下的登录凭据
import { execFileSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';
import { dirname, join } from 'node:path';

const here = dirname(fileURLToPath(import.meta.url));
const flags = new Set(process.argv.slice(2));
const FRESH = flags.has('--fresh');
const VERIFY_ONLY = flags.has('--verify');

const BASE = process.env.UTOPIA_BASE ?? 'http://127.0.0.1:1516/api/v1';
const DB = process.env.UTOPIA_DATABASE_URL ?? 'mysql://utopia:utopia@127.0.0.1:2881/utopia';
const KB_NAME = process.env.PROFILE_KB_NAME ?? '画像人群纠错Demo';
const DAY = '2026-12-10 00:00:00';

let token = '';
const log = (s = '') => console.log(s);
const q = (s) => String(s).replace(/\\/g, '\\\\').replace(/'/g, "''");
const listOf = (v, key) => (Array.isArray(v) ? v : (v?.[key] ?? []));

// OceanBase（MySQL 模式）直连查询：UUID 列是 BINARY(16)，统一经 UNHEX 转字节。
const U = (id) => `UNHEX(REPLACE('${id}', '-', ''))`;
const UUID_TEXT = (expr) =>
  `LOWER(CONCAT(SUBSTRING(HEX(${expr}),1,8),'-',SUBSTRING(HEX(${expr}),9,4),'-',` +
  `SUBSTRING(HEX(${expr}),13,4),'-',SUBSTRING(HEX(${expr}),17,4),'-',SUBSTRING(HEX(${expr}),21,12)))`;

const PY_DB = `
import os, sys, pymysql
from urllib.parse import urlparse
from pymysql.constants import CLIENT
url = urlparse(os.environ["PROFILE_DEMO_DB_URL"])
sql = sys.stdin.read()
conn = pymysql.connect(
    host=url.hostname, port=url.port or 3306, user=url.username,
    password=url.password, database=url.path.lstrip("/"), charset="utf8mb4",
    client_flag=CLIENT.MULTI_STATEMENTS,
)
out = []
try:
    with conn.cursor() as cur:
        cur.execute(sql)
        while True:
            if cur.description:
                for row in cur.fetchall():
                    out.append("\\t".join(
                        "" if v is None else (v.decode("utf-8") if isinstance(v, (bytes, bytearray)) else str(v))
                        for v in row
                    ))
            if not cur.nextset():
                break
    conn.commit()
finally:
    conn.close()
sys.stdout.write("\\n".join(out).strip())
`;

function sqlite(sql) {
  try {
    return execFileSync('python3', ['-c', PY_DB], {
      input: sql,
      encoding: 'utf8',
      env: { ...process.env, PROFILE_DEMO_DB_URL: DB },
    }).trim();
  } catch (e) {
    const err = new Error(`OB SQL 失败: ${(e.stderr ?? e.message ?? '').toString().trim()}`);
    err.sql = sql;
    throw err;
  }
}
const rows = (sql) => {
  const out = sqlite(sql);
  return out ? out.split('\n') : [];
};
const one = (sql) => sqlite(sql);

async function api(method, path, body, opt = {}) {
  const { tolerate = [] } = opt;
  const res = await fetch(BASE + path, {
    method,
    headers: {
      'Content-Type': 'application/json',
      ...(token ? { Authorization: `Bearer ${token}` } : {}),
    },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  const text = await res.text();
  let json = {};
  try {
    json = text ? JSON.parse(text) : {};
  } catch {
    json = { raw: text };
  }
  if (!res.ok) {
    if (tolerate.includes(res.status)) return null;
    const err = new Error(`${method} ${path} -> ${res.status} ${text.slice(0, 500)}`);
    err.status = res.status;
    throw err;
  }
  return json;
}

// 确定性 id：同一基线可反复重跑；前缀 7f0c 只在画像纠错 demo 中使用
const ENTITY_ID = (n) => `7f0c0000-0000-4000-8000-${String(n).padStart(12, '0')}`;
const FACT_ID = (n) => `7f0c0001-0000-4000-8000-${String(n).padStart(12, '0')}`;

// 画像纠错 demo 的固定实体 id
const C1 = ENTITY_ID(1), C2 = ENTITY_ID(2);
const Tsmall = ENTITY_ID(3), Tbig = ENTITY_ID(4);
const D1 = ENTITY_ID(5);
const Kbig = ENTITY_ID(6), Ksmall = ENTITY_ID(7);
const I1 = ENTITY_ID(8), I2 = ENTITY_ID(9);
const L1 = ENTITY_ID(10);
const F1 = ENTITY_ID(11);

// 观测事实 id 在本次运行中按阶段连续分配
let factSeq = 1;
function makeWriter(kbId, typeId, propId) {
  const stmts = [];
  return {
    entity(n, cls, name) {
      stmts.push(`
        INSERT INTO entities (id, kb_id, type_id, canonical_name, attrs, type_source)
        VALUES (${U(ENTITY_ID(n))}, ${U(kbId)}, ${U(typeId[cls])}, '${q(name)}', '{}', 'human')
        ON DUPLICATE KEY UPDATE id = id;`);
    },
    attr(subject, predicate, value) {
      const id = FACT_ID(factSeq++);
      const val = q(JSON.stringify({ value }));
      stmts.push(`
        INSERT INTO facts (id, kb_id, subject_id, predicate_id, object_value, valid_from, valid_from_precision)
        VALUES (${U(id)}, ${U(kbId)}, ${U(subject)}, ${U(propId[predicate])}, '${val}', '${DAY}', 'day')
        ON DUPLICATE KEY UPDATE id = id;`);
      return id;
    },
    edge(subject, predicate, object) {
      const id = FACT_ID(factSeq++);
      stmts.push(`
        INSERT INTO facts (id, kb_id, subject_id, predicate_id, object_id)
        VALUES (${U(id)}, ${U(kbId)}, ${U(subject)}, ${U(propId[predicate])}, ${U(object)})
        ON DUPLICATE KEY UPDATE id = id;`);
      return id;
    },
    flush() {
      if (stmts.length) sqlite(stmts.join('\n'));
    },
  };
}

const REPORT = [];
const check = (name, ok, detail = '') => {
  REPORT.push({ name, ok });
  log(`  ${ok ? 'PASS' : 'FAIL'}  ${name}${detail ? ` — ${detail}` : ''}`);
};

async function setupKb() {
  log('== 0. 定位工作区与知识库');
  if (process.env.UTOPIA_ACCOUNT_EMAIL && process.env.UTOPIA_ACCOUNT_PASSWORD) {
    const auth = await api('POST', '/auth/login', {
      email: process.env.UTOPIA_ACCOUNT_EMAIL,
      password: process.env.UTOPIA_ACCOUNT_PASSWORD,
    });
    token = auth.token;
    log(`  登录账号：${process.env.UTOPIA_ACCOUNT_EMAIL}`);
  } else {
    log('  未配置账号，按演示模式（UTOPIA_DEMO_USER）免登录访问');
  }
  const wsList = listOf(await api('GET', '/workspaces'), 'workspaces');
  const ws = process.env.UTOPIA_WORKSPACE_ID
    ? wsList.find((w) => w.id === process.env.UTOPIA_WORKSPACE_ID)
    : wsList[0];
  if (!ws) throw new Error('没有可用工作区');
  log(`  workspace=${ws.id} (${ws.name ?? ''})`);

  let kb = listOf(await api('GET', `/workspaces/${ws.id}/kbs`), 'kbs').find(
    (k) => k.name === KB_NAME,
  );
  if (kb && FRESH) {
    await api('DELETE', `/kbs/${kb.id}`);
    log(`  --fresh：已删除同名旧库 ${kb.id}`);
    kb = null;
  }
  if (!kb) {
    if (VERIFY_ONLY) throw new Error(`--verify 模式下未找到知识库：${KB_NAME}`);
    // 场景包按知识库 ontology_lang 装中英文名；本 Demo 断言中文本体，创建时临时切到 zh
    const prevLang = one('SELECT default_ontology_lang FROM deployment_settings LIMIT 1').trim();
    const switched = prevLang !== '' && prevLang !== 'zh';
    if (switched) sqlite("UPDATE deployment_settings SET default_ontology_lang = 'zh'");
    try {
      kb = await api('POST', `/workspaces/${ws.id}/kbs`, {
        name: KB_NAME,
        description: '画像人群纠错本体 Demo：场景包 + mock 观测 + 规则链 + 证明链验收',
        visibility: 'open',
        scenario_packs: ['profile-correction'],
      });
    } finally {
      if (switched) {
        sqlite(`UPDATE deployment_settings SET default_ontology_lang = '${q(prevLang)}'`);
      }
    }
    log(`  已创建知识库 ${kb.id}`);
  } else {
    log(`  复用知识库 ${kb.id}`);
  }

  await api('PATCH', `/kbs/${kb.id}`, { materialize_inferences: true });

  log('== 1. 校验本体层（TBox）：8 类 / 31 属性 / 12 关系 / 7 规则 / 11 能力问题');
  const onto = await api('GET', `/kbs/${kb.id}/ontology`);
  const typeId = Object.fromEntries((onto.entity_types ?? []).map((t) => [t.key, t.id]));
  const typeKey = Object.fromEntries((onto.entity_types ?? []).map((t) => [t.id, t.key]));
  const propId = Object.fromEntries((onto.relation_types ?? []).map((t) => [t.key, t.id]));
  const needClasses = [
    'crowd',
    'tag',
    'dimension',
    'controlled_term',
    'intent',
    'clause',
    'correction_finding',
    'crowd_needs_review',
  ];
  const needProps = [
    'crowd_name', 'business_intent', 'crowd_status', 'crowd_size', 'crowd_caliber_status', 'owner_team',
    'tag_name', 'tag_definition', 'tag_status', 'update_cycle', 'tag_impact_flag',
    'dimension_name', 'dimension_definition',
    'term_name', 'term_definition', 'term_status', 'term_impact_flag',
    'intent_name', 'intent_text', 'condition_expr', 'intent_status',
    'clause_name', 'clause_text', 'clause_requirement', 'clause_status',
    'finding_title', 'finding_kind', 'finding_verdict', 'finding_reason', 'finding_evidence', 'finding_review_flag',
    'selects', 'has_intent', 'based_on_dimension', 'represents_term', 'belongs_to', 'uses_term', 'constrains_dimension',
    'has_finding', 'against_clause',
    'crowd_retired_selection', 'intent_stale_term', 'crowd_correction_alert',
  ];
  const missing = [
    ...needClasses.filter((k) => !typeId[k]).map((k) => `class:${k}`),
    ...needProps.filter((k) => !propId[k]).map((k) => `prop:${k}`),
  ];
  if (missing.length)
    throw new Error(
      `知识库缺少场景包元素：${missing.join(', ')}；请加 --fresh 重建以重新安装场景包`,
    );

  // 本体层数据不止键存在：逐项校验类层级、属性定义域/数据类型/函数性、关系定义域/值域/时态
  const entityTypes = onto.entity_types ?? [];
  const propTypes = onto.relation_types ?? [];
  const reviewType = entityTypes.find((t) => t.key === 'crowd_needs_review');
  log(`  类：${entityTypes.length} 个（${entityTypes.map((t) => t.key).join(', ')}）`);
  check('本体类数固定为 8', entityTypes.length === 8);
  check(
    'crowd_needs_review 是 crowd 的子类',
    Boolean(reviewType?.parents?.includes(typeId.crowd)),
  );

  const expectedAttrs = {
    crowd: { crowd_name: ['text', true], business_intent: ['text', true], crowd_status: ['text', true], crowd_size: ['number', false], crowd_caliber_status: ['text', true], owner_team: ['text', true] },
    tag: { tag_name: ['text', true], tag_definition: ['text', true], tag_status: ['text', true], update_cycle: ['text', true], tag_impact_flag: ['text', true] },
    dimension: { dimension_name: ['text', true], dimension_definition: ['text', true] },
    controlled_term: { term_name: ['text', true], term_definition: ['text', true], term_status: ['text', true], term_impact_flag: ['text', true] },
    intent: { intent_name: ['text', true], intent_text: ['text', true], condition_expr: ['text', true], intent_status: ['text', true] },
    clause: { clause_name: ['text', true], clause_text: ['text', true], clause_requirement: ['text', true], clause_status: ['text', true] },
    correction_finding: { finding_title: ['text', true], finding_kind: ['text', true], finding_verdict: ['text', true], finding_reason: ['text', true], finding_evidence: ['text', true], finding_review_flag: ['text', true] },
  };
  const attrs = propTypes.filter((p) => p.kind === 'attribute' && !p.builtin);
  const attrBad = [];
  for (const [host, defs] of Object.entries(expectedAttrs)) {
    for (const [key, [datatype, functional]] of Object.entries(defs)) {
      const a = attrs.find((p) => p.key === key);
      if (!a) { attrBad.push(`${key}:missing`); continue; }
      const domains = (a.domains ?? []).map((id) => typeKey[id]);
      if (a.datatype !== datatype) attrBad.push(`${key}:datatype=${a.datatype}`);
      if (Boolean(a.functional) !== functional) attrBad.push(`${key}:functional=${a.functional}`);
      if (domains.length !== 1 || domains[0] !== host) attrBad.push(`${key}:host=${domains.join('|')}`);
    }
  }
  log(`  属性：${attrs.length} 个（其中 crowd_size 为 number 且非函数，其余 text 函数）`);
  check('本体属性数为 31 且定义域/类型/函数性符合场景包', attrs.length === 31 && attrBad.length === 0, attrBad.join(', '));

  const expectedRels = {
    selects: ['crowd', 'tag', 'state'],
    has_intent: ['crowd', 'intent', 'state'],
    based_on_dimension: ['tag', 'dimension', 'state'],
    represents_term: ['tag', 'controlled_term', 'state'],
    belongs_to: ['controlled_term', 'dimension', 'eternal'],
    uses_term: ['intent', 'controlled_term', 'state'],
    constrains_dimension: ['clause', 'dimension', 'state'],
    has_finding: ['crowd', 'correction_finding', 'state'],
    against_clause: ['correction_finding', 'clause', 'state'],
    crowd_retired_selection: ['crowd', 'tag', 'state'],
    intent_stale_term: ['intent', 'controlled_term', 'state'],
    crowd_correction_alert: ['crowd', 'correction_finding', 'state'],
  };
  const rels = propTypes.filter((p) => p.kind === 'relation');
  const relBad = [];
  for (const [key, [domain, range, temporal]] of Object.entries(expectedRels)) {
    const r = rels.find((p) => p.key === key);
    if (!r) { relBad.push(`${key}:missing`); continue; }
    const domains = (r.domains ?? []).map((id) => typeKey[id]);
    const ranges = (r.ranges ?? []).map((id) => typeKey[id]);
    if (domains.length !== 1 || domains[0] !== domain) relBad.push(`${key}:domain=${domains.join('|')}`);
    if (ranges.length !== 1 || ranges[0] !== range) relBad.push(`${key}:range=${ranges.join('|')}`);
    if (r.temporal !== temporal) relBad.push(`${key}:temporal=${r.temporal}`);
  }
  log(`  关系：${rels.length} 个（含 represents_term 连接标签与受控词项；belongs_to 为 eternal，其余为 state）`);
  check('本体关系数为 12 且定义域/值域/时态符合场景包', rels.length === 12 && relBad.length === 0, relBad.join(', '));

  const rules = listOf(await api('GET', `/kbs/${kb.id}/rules`), 'rules');
  const expectedRules = [
    '标签停用 → 影响标记',
    '影响中的标签 → 失效圈选',
    '口径失效 → 待复核',
    '词项停用 → 失效标记',
    '意图引用失效词项 → 失效词项依赖',
    '纠错判定待纠错 → 复核影响标记',
    '人群关联待纠错判定 → 纠错告警',
  ];
  const missingRules = expectedRules.filter((n) => !rules.some((r) => r.name === n));
  if (missingRules.length) throw new Error(`规则缺失：${missingRules.join('、')}；请用 --fresh 重建`);
  const byConclusion = rules.reduce((m, r) => ((m[r.conclusion] = (m[r.conclusion] ?? 0) + 1), m), {});
  log(`  规则：${rules.length} 条（attribute=${byConclusion.attribute ?? 0}, relation=${byConclusion.relation ?? 0}, typing=${byConclusion.typing ?? 0}）`);
  check(
    '7 条业务规则就绪：3 属性 / 3 关系 / 1 归类',
    rules.length === 7 &&
      byConclusion.attribute === 3 &&
      byConclusion.relation === 3 &&
      byConclusion.typing === 1,
  );

  const questionRaw = await api('GET', `/kbs/${kb.id}/questions`);
  const questions = Array.isArray(questionRaw) ? questionRaw : (questionRaw.questions ?? []);
  log(`  能力问题：${questions.length} 条（本体验收标准，origin=person）`);
  check(
    '11 条能力问题就绪且覆盖纠错核心问题与大车/小车标签失配问题',
    questions.length === 11 &&
      questions.some((x) => String(x.question).includes('圈大车') && String(x.question).includes('小车标签')) &&
      questions.some((x) => String(x.question).includes('待复核')) &&
      questions.some((x) => String(x.question).includes('证明链')) &&
      questions.some((x) => String(x.question).includes('Agent 受控写回')),
  );
  return { kbId: kb.id, typeId, propId };
}

function seedMockObservations({ kbId, typeId, propId }) {
  log('== 2. 灌入 mock 观测：人群 / 标签 / 维度 / 词项 / 业务意图 / 条款 / 纠错判定');
  const entities = [
    [1, 'crowd', '大车司机车贴提醒人群'],
    [2, 'crowd', '小车司机车贴续期人群'],
    [3, 'tag', '小车司机车型标签'],
    [4, 'tag', '大型车司机车型标签'],
    [5, 'dimension', '司机车型'],
    [6, 'controlled_term', '大型车'],
    [7, 'controlled_term', '小型车'],
    [8, 'intent', '大车司机车贴提醒意图'],
    [9, 'intent', '小车司机车贴续期意图'],
    [10, 'clause', '标签语义必须与人群业务意图一致'],
    [11, 'correction_finding', '大车人群意图圈大车却使用小车标签'],
  ];
  const stmts = entities.map(
    ([n, cls, name]) => `
    INSERT INTO entities (id, kb_id, type_id, canonical_name, attrs, type_source)
    VALUES (${U(ENTITY_ID(n))}, ${U(kbId)}, ${U(typeId[cls])}, '${q(name)}', '{}', 'human')
    ON DUPLICATE KEY UPDATE id = id;`,
  );

  let next = 1;
  const attr = (subject, predicate, value) => {
    const id = FACT_ID(next++);
    const val = q(JSON.stringify({ value }));
    stmts.push(`
      INSERT INTO facts (id, kb_id, subject_id, predicate_id, object_value, valid_from, valid_from_precision)
      VALUES (${U(id)}, ${U(kbId)}, ${U(subject)}, ${U(propId[predicate])}, '${val}', '${DAY}', 'day')
      ON DUPLICATE KEY UPDATE id = id;`);
    return id;
  };
  const edge = (subject, predicate, object) => {
    const id = FACT_ID(next++);
    stmts.push(`
      INSERT INTO facts (id, kb_id, subject_id, predicate_id, object_id)
      VALUES (${U(id)}, ${U(kbId)}, ${U(subject)}, ${U(propId[predicate])}, ${U(object)})
      ON DUPLICATE KEY UPDATE id = id;`);
    return id;
  };

  const C1 = ENTITY_ID(1), C2 = ENTITY_ID(2);
  const Tsmall = ENTITY_ID(3), Tbig = ENTITY_ID(4);
  const D1 = ENTITY_ID(5);
  const Kbig = ENTITY_ID(6), Ksmall = ENTITY_ID(7);
  const I1 = ENTITY_ID(8), I2 = ENTITY_ID(9);
  const L1 = ENTITY_ID(10);
  const F1 = ENTITY_ID(11);

  // 人群 1（badcase）：业务意图是圈大车，但圈选时实际用了“小车司机车型标签”
  attr(C1, 'crowd_name', '大车司机车贴提醒人群');
  attr(C1, 'business_intent', '圈选所有大型车司机用于车贴提醒');
  attr(C1, 'crowd_status', '已上线');
  attr(C1, 'crowd_size', 124000);
  attr(C1, 'crowd_caliber_status', '口径失效');
  attr(C1, 'owner_team', '运力中心-司机体验部');

  // 对照人群 2：意图圈小车，选用的也是小车标签，语义一致
  attr(C2, 'crowd_name', '小车司机车贴续期人群');
  attr(C2, 'business_intent', '圈选所有小型车司机用于车贴续期');
  attr(C2, 'crowd_status', '已上线');
  attr(C2, 'crowd_size', 85000);
  attr(C2, 'crowd_caliber_status', '正常');
  attr(C2, 'owner_team', '运力中心-司机体验部');

  // 标签：两个标签都在线，语义分别绑定到小车 / 大车受控词项
  attr(Tsmall, 'tag_name', '小车司机车型标签');
  attr(Tsmall, 'tag_definition', '按司机车型字段打标，取值为小型车');
  attr(Tsmall, 'tag_status', '已上线');
  attr(Tsmall, 'update_cycle', 'T+1');
  attr(Tbig, 'tag_name', '大型车司机车型标签');
  attr(Tbig, 'tag_definition', '按司机车型字段打标，取值为大型车');
  attr(Tbig, 'tag_status', '已上线');
  attr(Tbig, 'update_cycle', 'T+1');

  // 维度
  attr(D1, 'dimension_name', '司机车型');
  attr(D1, 'dimension_definition', '司机在平台登记的车辆类型');

  // 受控词项
  attr(Kbig, 'term_name', '大型车');
  attr(Kbig, 'term_definition', '司机车型字段取值为大型车');
  attr(Kbig, 'term_status', '已上线');
  attr(Ksmall, 'term_name', '小型车');
  attr(Ksmall, 'term_definition', '司机车型字段取值为小型车');
  attr(Ksmall, 'term_status', '已上线');

  // 业务意图（自然语言原文与解析后的表达式都作为属性值；解析词项再由 uses_term 边指向受控词项）
  attr(I1, 'intent_name', '大车司机车贴提醒意图');
  attr(I1, 'intent_text', '圈选所有已认证的大型车司机');
  attr(I1, 'condition_expr', JSON.stringify({ and: [{ dimension: '司机车型', term: '大型车' }, { dimension: '司机认证状态', value: '已认证' }] }));
  attr(I1, 'intent_status', '已生效');
  attr(I2, 'intent_name', '小车司机车贴续期意图');
  attr(I2, 'intent_text', '圈选所有小型车司机用于车贴续期');
  attr(I2, 'condition_expr', JSON.stringify({ and: [{ dimension: '司机车型', term: '小型车' }] }));
  attr(I2, 'intent_status', '已生效');

  // 条款：标签代表的词项必须与意图解析出的词项一致
  attr(L1, 'clause_name', '标签语义必须与人群业务意图一致');
  attr(L1, 'clause_text', '人群圈选所使用的标签，其代表的受控词项必须与业务意图解析出的受控词项一致，不得用小车标签圈选大车人群。');
  attr(L1, 'clause_requirement', JSON.stringify({ all: [{ dimension: '司机车型', require_same_term: ['intent.uses_term', 'selected_tag.represents_term'] }] }));
  attr(L1, 'clause_status', '生效中');

  // 纠错判定：Agent 语义比对 I1 解析词项（大型车）与 C1 所选标签代表词项（小型车）不一致后的受控写回
  attr(F1, 'finding_title', '大车人群意图圈大车却使用小车标签');
  attr(F1, 'finding_kind', '标签与意图不匹配');
  attr(F1, 'finding_verdict', '待纠错');
  attr(F1, 'finding_reason', '业务意图解析词项=大型车，所选标签「小车司机车型标签」代表词项=小型车，标签语义与意图不一致，违反条款「标签语义必须与人群业务意图一致」');
  attr(F1, 'finding_evidence', '意图原文：圈选所有已认证的大型车司机；意图词项：大型车；圈选标签：小车司机车型标签；标签代表词项：小型车；条款：标签代表的受控词项必须与意图解析词项一致');

  // 结构关系（全部是本体中已定义的属性/关系，且定义域/值域匹配）
  edge(C1, 'selects', Tsmall); // badcase：意图大车，实际选小车标签
  edge(C2, 'selects', Tsmall); // 对照：意图小车，选小车标签
  edge(Tsmall, 'represents_term', Ksmall);
  edge(Tbig, 'represents_term', Kbig);
  edge(C1, 'has_intent', I1);
  edge(C2, 'has_intent', I2);
  edge(Tsmall, 'based_on_dimension', D1);
  edge(Tbig, 'based_on_dimension', D1);
  edge(Kbig, 'belongs_to', D1);
  edge(Ksmall, 'belongs_to', D1);
  edge(I1, 'uses_term', Kbig);
  edge(I2, 'uses_term', Ksmall);
  edge(L1, 'constrains_dimension', D1);
  edge(C1, 'has_finding', F1);
  edge(F1, 'against_clause', L1);

  sqlite(stmts.join('\n'));
  log(`  实体 ${entities.length} 个，观测事实 ${next - 1} 条（确定性 id，可重跑）`);
}

function derivedRows(kbId) {
  return rows(`
    SELECT CONCAT(rt.key, '\t', se.canonical_name, '\t',
           COALESCE(oe.canonical_name,
                    JSON_UNQUOTE(JSON_EXTRACT(d.object_value, '$.value')),
                    CAST(d.object_value AS CHAR)))
      FROM derived_facts d
      JOIN relation_types rt ON rt.id = d.predicate_id
      JOIN entities se ON se.id = d.subject_id
      LEFT JOIN entities oe ON oe.id = d.object_id
     WHERE d.kb_id = ${U(kbId)} AND d.invalidated_at IS NULL
     ORDER BY rt.key, se.canonical_name`);
}

function derivedTypes(kbId) {
  return rows(`
    SELECT CONCAT(JSON_UNQUOTE(JSON_EXTRACT(d.object_value, '$.class')), '\t', se.canonical_name)
      FROM derived_facts d
      JOIN relation_types rt ON rt.id = d.predicate_id AND rt.key = 'is_a'
      JOIN entities se ON se.id = d.subject_id
     WHERE d.kb_id = ${U(kbId)} AND d.invalidated_at IS NULL
     ORDER BY JSON_UNQUOTE(JSON_EXTRACT(d.object_value, '$.class')), se.canonical_name`);
}

async function verify(kbId) {
  log('== 4. 验收派生结论');
  const derived = derivedRows(kbId);
  const types = derivedTypes(kbId);
  log('  当前生效的派生事实：');
  for (const l of derived) log(`    ${l.replace(/\t/g, ' | ')}`);
  for (const l of types) log(`    is_a | ${l.replace(/\t/g, ' | ')}`);

  const has = (p) => derived.some((l) => l === p);
  const no = (p) => !derived.some((l) => l.startsWith(p));
  const typeHas = (p) => types.some((l) => l === p);

  // badcase：Agent 写回待纠错判定 → 复核影响标记 → 人群纠错告警
  check('badcase 判定派生 finding_review_flag=影响中', has('finding_review_flag\t大车人群意图圈大车却使用小车标签\t影响中'));
  check(
    'badcase 规则链派生 纠错告警(大车司机人群→判定)',
    has('crowd_correction_alert\t大车司机车贴提醒人群\t大车人群意图圈大车却使用小车标签'),
  );
  check('口径失效派生归类 is_a(crowd_needs_review)', typeHas('crowd_needs_review\t大车司机车贴提醒人群'));

  // 对照人群：意图和小车标签一致、口径正常，不应有任何纠错派生
  check('对照：小车司机人群无纠错告警', no('crowd_correction_alert\t小车司机车贴续期人群'));
  check(
    '对照：仅 badcase 判定产生复核影响标记，小车人群无任何纠错派生',
    derived.filter((l) => l.startsWith('finding_review_flag')).length === 1 &&
      !derived.some((l) => l.includes('小车司机')),
  );
  check('对照：口径正常人群不被归类待复核', !types.some((l) => l.includes('小车司机车贴续期人群')));

  // 本体与 Graph 一致性：所有 live 断言事实的 predicate 都存在，且 subject/object 类型满足定义域/值域
  const nonconforming = Number(one(`
    SELECT count(*) FROM facts f
    LEFT JOIN relation_types rt ON rt.id = f.predicate_id
    JOIN entities se ON se.id = f.subject_id
    LEFT JOIN entities oe ON oe.id = f.object_id
    WHERE f.kb_id = ${U(kbId)} AND f.invalidated_at IS NULL
      AND (
        rt.id IS NULL
        OR NOT EXISTS (
          SELECT 1 FROM relation_type_domains d
           WHERE d.relation_type_id = rt.id AND d.entity_type_id = se.type_id
        )
        OR (rt.kind = 'relation' AND (
          f.object_id IS NULL OR oe.id IS NULL
          OR NOT EXISTS (
            SELECT 1 FROM relation_type_ranges r
             WHERE r.relation_type_id = rt.id AND r.entity_type_id = oe.type_id
          )
        ))
        OR (rt.kind = 'attribute' AND f.object_id IS NOT NULL)
      )`));
  check('Graph 断言事实全部符合本体定义域/值域（本体与 Graph 匹配）', nonconforming === 0, `不合规事实 ${nonconforming} 条`);

  // badcase Graph 形态核查：大车人群 intent 解析词项 != 其圈选标签 represents_term 代表的词项
  const badcasePair = one(`
    SELECT CONCAT(ik.canonical_name, ' -> ', tk.canonical_name)
      FROM entities c
      JOIN facts hf ON hf.subject_id = c.id AND hf.invalidated_at IS NULL
      JOIN relation_types hrt ON hrt.id = hf.predicate_id AND hrt.key = 'has_intent'
      JOIN facts uf ON uf.subject_id = hf.object_id AND uf.invalidated_at IS NULL
      JOIN relation_types urt ON urt.id = uf.predicate_id AND urt.key = 'uses_term'
      JOIN entities ik ON ik.id = uf.object_id
      JOIN facts sf ON sf.subject_id = c.id AND sf.invalidated_at IS NULL
      JOIN relation_types srt ON srt.id = sf.predicate_id AND srt.key = 'selects'
      JOIN facts tf ON tf.subject_id = sf.object_id AND tf.invalidated_at IS NULL
      JOIN relation_types trt ON trt.id = tf.predicate_id AND trt.key = 'represents_term'
      JOIN entities tk ON tk.id = tf.object_id
     WHERE c.kb_id = ${U(kbId)} AND c.canonical_name = '大车司机车贴提醒人群'
       AND tf.object_id <> uf.object_id
     LIMIT 1`);
  check(
    'Graph 中存在 badcase：大车人群意图词项是大车，所选标签代表词项是小车',
    badcasePair === '大型车 -> 小型车',
    badcasePair || '未找到失配链路',
  );
  check(
    'Graph 中保存了 Agent 对该 badcase 的受控写回判定（标签与意图不匹配 / 待纠错）',
    one(`
      SELECT GROUP_CONCAT(JSON_UNQUOTE(JSON_EXTRACT(f.object_value, '$.value'))
                          ORDER BY rt.key SEPARATOR ' / ')
        FROM entities e
        JOIN facts f ON f.subject_id = e.id AND f.invalidated_at IS NULL
        JOIN relation_types rt ON rt.id = f.predicate_id
       WHERE e.kb_id = ${U(kbId)} AND e.canonical_name = '大车人群意图圈大车却使用小车标签'
         AND rt.key IN ('finding_kind','finding_verdict')`) === '标签与意图不匹配 / 待纠错',
  );

  log('== 5. 验收完整证明链（原生 fact_derivations + proof 接口逐层展开）');
  const chainRows = rows(`
    SELECT CONCAT(rt.key, '\t', se.canonical_name, '\tseq=', fd.seq, '\t',
                  COALESCE(pf.key, '-'), '\t', COALESCE(pd.key, '-'))
      FROM derived_facts d
      JOIN relation_types rt ON rt.id = d.predicate_id
      JOIN entities se ON se.id = d.subject_id
      JOIN fact_derivations fd ON fd.derived_fact_id = d.id
      LEFT JOIN facts f ON f.id = fd.premise_fact_id
      LEFT JOIN relation_types pf ON pf.id = f.predicate_id
      LEFT JOIN derived_facts dd ON dd.id = fd.premise_derived_id
      LEFT JOIN relation_types pd ON pd.id = dd.predicate_id
     WHERE d.kb_id = ${U(kbId)} AND d.invalidated_at IS NULL
     ORDER BY rt.key, se.canonical_name, fd.seq`);
  log(`  派生前提记录 ${chainRows.length} 条；示例：`);
  for (const l of chainRows.slice(0, 8)) log(`    ${l.replace(/\t/g, ' | ')}`);
  check('每条生效派生事实都有前提记录（无无源派生）', (() => {
    const bad = Number(one(`
      SELECT count(*) FROM derived_facts d
       WHERE d.kb_id = ${U(kbId)} AND d.invalidated_at IS NULL
         AND NOT EXISTS (SELECT 1 FROM fact_derivations fd WHERE fd.derived_fact_id = d.id)`));
    return bad === 0;
  })());

  // 逐条走 API 证明，确认能展开到断言前提
  const inspectProof = (proof) => {
    let maxDepth = 0, leaves = 0, derivedPremises = 0;
    const walk = (steps, depth) => {
      maxDepth = Math.max(maxDepth, depth);
      for (const s of steps ?? []) {
        if (s.derived) {
          derivedPremises += 1;
          if (s.premises?.length) walk(s.premises, depth + 1);
        } else {
          leaves += 1;
        }
      }
    };
    walk(proof?.steps ?? [], 1);
    return { maxDepth, leaves, derivedPremises };
  };
  const proofOf = async (predicate, subject) => {
    const id = one(`
      SELECT ${UUID_TEXT('d.id')} FROM derived_facts d
       JOIN relation_types rt ON rt.id = d.predicate_id
       JOIN entities se ON se.id = d.subject_id
       WHERE d.kb_id = ${U(kbId)} AND d.invalidated_at IS NULL
         AND rt.key = '${q(predicate)}' AND se.canonical_name = '${q(subject)}'
       LIMIT 1`);
    if (!id) return null;
    const r = await api('GET', `/kbs/${kbId}/derived/${id}/proof`);
    return r.proof;
  };

  const alertProof = await proofOf('crowd_correction_alert', '大车司机车贴提醒人群');
  const alertShape = inspectProof(alertProof);
  log(`  纠错告警证明：${JSON.stringify(alertShape)}`);
  check('纠错告警证明可逐层展开（含跨规则派生前提）', alertShape.maxDepth >= 2 && alertShape.leaves >= 1);
  check('纠错告警证明叶节点落到断言前提', alertShape.leaves >= 2, `断言叶节点 ${alertShape.leaves}`);

  const typingProof = await proofOf('is_a', '大车司机车贴提醒人群');
  const typingShape = inspectProof(typingProof);
  log(`  待复核归类证明：${JSON.stringify(typingShape)}`);
  check('待复核归类证明落到断言前提', typingShape.leaves >= 1 && Boolean(typingProof?.derived));

  log('== 6. 验证前提撤回 → 派生链自动退场 → 恢复后重新物化');
  const verdictFactId = one(`
    SELECT ${UUID_TEXT('f.id')} FROM facts f
      JOIN relation_types rt ON rt.id = f.predicate_id
      JOIN entities e ON e.id = f.subject_id
     WHERE f.kb_id = ${U(kbId)} AND rt.key = 'finding_verdict'
       AND e.canonical_name = '大车人群意图圈大车却使用小车标签'
       AND JSON_UNQUOTE(JSON_EXTRACT(f.object_value, '$.value')) = '待纠错'
       AND f.invalidated_at IS NULL
     LIMIT 1`);
  if (!verdictFactId) throw new Error('未找到待纠错的 finding_verdict 观测事实');
  try {
    sqlite(`UPDATE facts SET invalidated_at = NOW() WHERE id = ${U(verdictFactId)};`);
    const runAfterRetract = await api('POST', `/kbs/${kbId}/rules/run`);
    log(`  撤回后物化：${JSON.stringify(runAfterRetract)}`);
    const afterRetract = derivedRows(kbId);
    check('撤回待纠错判定后，复核影响标记退场', !afterRetract.some((l) => l.startsWith('finding_review_flag\t大车人群意图圈大车却使用小车标签')));
    check('撤回后纠错告警整条派生链退场', !afterRetract.some((l) => l.startsWith('crowd_correction_alert\t大车司机车贴提醒人群')));
    check('撤回后其他无关规则链不受影响', derivedTypes(kbId).includes('crowd_needs_review\t大车司机车贴提醒人群'));
  } finally {
    sqlite(`UPDATE facts SET invalidated_at = NULL WHERE id = ${U(verdictFactId)};`);
  }
  const restoredRun = await api('POST', `/kbs/${kbId}/rules/run`);
  log(`  恢复后物化：${JSON.stringify(restoredRun)}`);
  const restored = derivedRows(kbId);
  check(
    '恢复待纠错判定后，纠错告警重新物化',
    restored.includes('crowd_correction_alert\t大车司机车贴提醒人群\t大车人群意图圈大车却使用小车标签'),
  );
}

async function main() {
  const { kbId, typeId, propId } = await setupKb();
  if (!VERIFY_ONLY) seedMockObservations({ kbId, typeId, propId });

  log('== 3. 触发规则物化');
  const runReport = await api('POST', `/kbs/${kbId}/rules/run`);
  log(`  ${JSON.stringify(runReport)}`);
  check('规则物化完成且未触顶轮次', runReport.rounds > 0 && runReport.rounds_capped === false);

  await verify(kbId);

  const failed = REPORT.filter((r) => !r.ok);
  log('');
  for (const r of REPORT) log(`  ${r.ok ? 'PASS' : 'FAIL'}  ${r.name}`);
  log(failed.length ? `\n== PROFILE CORRECTION DEMO FAIL (${failed.length}/${REPORT.length})` : `\n== PROFILE CORRECTION DEMO PASS (${REPORT.length}/${REPORT.length})`);
  process.exit(failed.length ? 1 : 0);
}

main().catch((e) => {
  console.error(e);
  process.exit(1);
});