#!/usr/bin/env node
// 订单全生命周期归因本体 · A 阶段（业务本体层 + 指标层）+ B 阶段（指标挂载到阶段）初始化与验收
//
// 用法：
//   node scripts/poc/gtv-init.mjs                  # 幂等执行全部步骤 + 验收
//   node scripts/poc/gtv-init.mjs --fresh          # 先删掉同名库再重建（干净基线）
//   node scripts/poc/gtv-init.mjs --dry-run        # 只打印将发出的写请求
//   node scripts/poc/gtv-init.mjs --verify         # 不写数据，只重跑推理与验收
//   node scripts/poc/gtv-init.mjs --skip-negatives # 只建干净态，不推负样例
//   GTV_KB_NAME='…' node scripts/poc/gtv-init.mjs   # 换一个库名，旁边另建一个库
//
// 全程不依赖模型：statements 源跳过 embedding，关系短语走本体确定性绑定（#1242），
// 类别词走人工判定 API。业务层与指标层必须同库同批建：指标锚阶段（measured_at_stage）
// 的值域就是业务层的 process_stage，两段分开建会建成两个互不相认的 process_stage。
import { readFileSync } from 'node:fs';
import { execFileSync } from 'node:child_process';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const here = dirname(fileURLToPath(import.meta.url));
const cfg = JSON.parse(readFileSync(join(here, 'gtv-config.json'), 'utf8'));
const flags = new Set(process.argv.slice(2));
const DRY = flags.has('--dry-run');
const VERIFY_ONLY = flags.has('--verify');
const FRESH = flags.has('--fresh');
const SKIP_NEG = flags.has('--skip-negatives');
const NO_WRITE = DRY || VERIFY_ONLY;

const BASE = process.env.UTOPIA_BASE ?? cfg.base;
const DB = process.env.UTOPIA_DATABASE_URL ?? cfg.database_url;
const ZERO = '00000000-0000-0000-0000-000000000000';
const SOURCE_NAME = 'gtv-statements';
const KB_NAME = process.env.GTV_KB_NAME ?? cfg.kb.name;

// 配置按 business / metrics 两段给，脚本这一侧拍平。类先全建、再建属性、最后建关系——
// measured_at_stage 的值域在 business 段、限定符在 metrics 段，谁先谁后都得排成这个顺序
const sections = ['business', 'metrics'].map((k) => cfg[k]).filter(Boolean);
const CLASSES = sections.flatMap((s) => s.classes ?? []);
const ATTRS = sections.flatMap((s) => s.attributes ?? s.qualifier_attributes ?? []);
const RELATIONS = sections.flatMap((s) => s.relations ?? []);
const KIND_WORDS = sections.flatMap((s) => s.kind_words ?? []);
const DOCUMENTS = sections.flatMap((s) => s.documents ?? []);
const MAPPINGS = sections.flatMap((s) => s.mappings ?? []);
const NEGATIVES = cfg.negative_documents ?? [];
const negAdds = {};
for (const d of NEGATIVES) {
  for (const s of d.statements) negAdds[s[2]] = (negAdds[s[2]] ?? 0) + 1;
}

// B 阶段挂载（measured_at_stage）：直接从 statements 读。配置只有一份真相，
// 验收不另写期望——边数、分子分母、锚点阶段都从这份 statements 里推出来
const MOUNTS = DOCUMENTS.flatMap((d) => d.statements)
  .filter((s) => s[2] === 'measured_at_stage')
  .map(([, metric, , stage, , quals]) => ({
    metric,
    stage,
    role: quals?.measure_role ?? null,
  }));
const METRIC_NAMES = [
  ...new Set(
    DOCUMENTS.flatMap((d) => d.entities)
      .filter(([, cls]) => cls === '指标')
      .map(([name]) => name),
  ),
];

let token = '';
const results = [];
const log = (s = '') => console.log(s);
const step = (n, title) => log(`\n== ${n}. ${title}`);
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

async function api(method, path, body, opt = {}) {
  const { bearer, tolerate = [] } = opt;
  if (DRY && method !== 'GET') {
    log(`  [dry] ${method} ${path}${body ? ' ' + JSON.stringify(body).slice(0, 200) : ''}`);
    return { id: ZERO, source: { id: ZERO }, ingest_token: 'dry-run' };
  }
  const res = await fetch(BASE + path, {
    method,
    headers: {
      'Content-Type': 'application/json',
      ...(token ? { Authorization: `Bearer ${token}` } : {}),
      ...(bearer ? { Authorization: `Bearer ${bearer}` } : {}),
    },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  const text = await res.text();
  let json;
  try {
    json = text ? JSON.parse(text) : {};
  } catch {
    json = { raw: text };
  }
  if (!res.ok) {
    if (tolerate.includes(res.status)) return null;
    // dry-run 里库还没建，后面那些读接口 404 是必然的：当成空继续往下预览
    if (DRY && method === 'GET') return {};
    throw new Error(`${method} ${path} -> ${res.status} ${text.slice(0, 500)}`);
  }
  return json;
}

function psql(sql) {
  if (DRY) return '';
  return execFileSync('psql', ['-d', DB, '-At', '-F', '\t', '-c', sql], {
    encoding: 'utf8',
  }).trim();
}

const q = (s) => String(s).replace(/'/g, "''");
const rows = (sql) => psql(sql).split('\n').filter(Boolean);
function countMap(sql) {
  return Object.fromEntries(
    rows(sql).map((l) => {
      const i = l.lastIndexOf('=');
      return [l.slice(0, i), Number(l.slice(i + 1))];
    }),
  );
}

function typedEdges(kbId) {
  return countMap(`SELECT rt.key || '=' || count(*) FROM facts f
      JOIN relation_types rt ON rt.id = f.predicate_id
     WHERE f.kb_id='${kbId}' AND f.layer='typed' AND f.invalidated_at IS NULL
       AND f.object_id IS NOT NULL
     GROUP BY rt.key`);
}

function entitiesByClass(kbId) {
  return countMap(`SELECT et.key || '=' || count(*) FROM entities e
      JOIN entity_types et ON et.id = e.type_id
     WHERE e.kb_id='${kbId}' AND e.merged_into IS NULL
     GROUP BY et.key`);
}

function violations(kbId) {
  return countMap(`SELECT kind || '=' || count(*) FROM axiom_violations
     WHERE kb_id='${kbId}' AND status='open' GROUP BY kind`);
}

function negativesPresent(kbId) {
  const d = NEGATIVES[0];
  if (!d) return false;
  const [, subject, phrase, object] = d.statements[0];
  const key = RELATIONS.find((r) => r.label === phrase || r.key === phrase)?.key ?? phrase;
  // 类型化层的 phrase 是空的，判定走谓词 key（短语只在 open 层那一行上）
  return (
    Number(
      psql(`SELECT count(*) FROM facts f
         JOIN relation_types rt ON rt.id = f.predicate_id AND rt.kb_id = f.kb_id
         JOIN entities se ON se.id = f.subject_id AND se.kb_id = f.kb_id
         JOIN entities oe ON oe.id = f.object_id AND oe.kb_id = f.kb_id
        WHERE f.kb_id='${kbId}' AND f.layer='typed' AND f.invalidated_at IS NULL
          AND rt.key='${q(key)}'
          AND se.canonical_name='${q(subject)}' AND oe.canonical_name='${q(object)}'`),
    ) > 0
  );
}

const mergeCounts = (a, b) => {
  const out = { ...a };
  for (const [k, n] of Object.entries(b)) out[k] = (out[k] ?? 0) + n;
  return out;
};

function check(name, ok, detail = '') {
  results.push({ name, ok, detail });
  log(`  ${ok ? 'PASS' : 'FAIL'}  ${name}${detail ? ' — ' + detail : ''}`);
}

const listOf = (v, key) => (Array.isArray(v) ? v : (v?.[key] ?? []));

async function entityId(kb, name) {
  const r = await api('GET', `/kbs/${kb}/entities?q=${encodeURIComponent(name)}&exact=true&limit=20`);
  const hit = listOf(r, 'entities').find((e) => (e.canonical_name ?? e.name) === name);
  if (!hit) throw new Error(`实体未找到：${name}`);
  return hit.id;
}

async function detail(kb, id) {
  return api('GET', `/kbs/${kb}/entities/${id}`);
}

async function waitTyped(kbId, want, what, tries = 180, gap = 2000) {
  let last = {};
  for (let i = 0; i < tries; i++) {
    last = typedEdges(kbId);
    if (Object.entries(want).every(([k, n]) => (last[k] ?? 0) >= n)) return last;
    await sleep(gap);
  }
  const short = Object.entries(want)
    .filter(([k, n]) => (last[k] ?? 0) < n)
    .map(([k, n]) => `${k} 期望≥${n} 实际 ${last[k] ?? 0}`);
  throw new Error(`等待超时：${what}（${short.join('；')}）`);
}

// 类别词要先被抽取看见才判得动（没见过的词判了是 404），所以是「判到全判上为止」
async function decideKindWords(kbId) {
  let pending = [...KIND_WORDS];
  for (let i = 0; i < 120 && pending.length; i++) {
    const left = [];
    for (const k of pending) {
      const r = await api(
        'POST',
        `/kbs/${kbId}/review/alignment/kind-words/${encodeURIComponent(k.word)}`,
        { class: k.class },
        { tolerate: [404] },
      );
      if (r) log(`  类别词 ${k.word} → ${k.class}`);
      else left.push(k);
    }
    pending = left;
    if (pending.length) await sleep(1500);
  }
  if (pending.length) {
    throw new Error(`类别词迟迟未出现，判不了：${pending.map((k) => k.word).join('、')}`);
  }
}

async function main() {
  step(0, '登录与工作区');
  const login = await api('POST', '/auth/login', cfg.account);
  token = login.token;
  const ws = listOf(await api('GET', '/workspaces'), 'workspaces')[0];
  log(`  workspace=${ws.id}`);

  step(1, '知识库');
  let kb = listOf(await api('GET', `/workspaces/${ws.id}/kbs`), 'kbs').find(
    (k) => k.name === KB_NAME,
  );
  if (kb && FRESH && !NO_WRITE) {
    log(`  --fresh：删除已有库 ${kb.id}`);
    await api('DELETE', `/kbs/${kb.id}`, undefined, { tolerate: [404, 405] });
    kb = null;
  }
  if (!kb) kb = await api('POST', `/workspaces/${ws.id}/kbs`, { name: KB_NAME });
  const kbId = kb.id;
  log(`  kb=${kbId}`);

  step(2, '能力问题（CQ）');
  const asked = new Set(
    listOf(await api('GET', `/kbs/${kbId}/questions`), 'questions').map((q) => q.question),
  );
  for (const question of cfg.questions) {
    if (!asked.has(question)) {
      await api('POST', `/kbs/${kbId}/questions`, { question }, { tolerate: [409] });
    }
  }
  log(`  CQ ${cfg.questions.length} 条`);

  step(3, '本体：类 / 属性 / 关系（含公理）');
  let onto = await api('GET', `/kbs/${kbId}/ontology`);
  const classIds = Object.fromEntries((onto.entity_types ?? []).map((t) => [t.key, t.id]));
  let relIds = Object.fromEntries((onto.relation_types ?? []).map((t) => [t.key, t.id]));
  const classId = (key) => {
    const id = classIds[key];
    if (!id) throw new Error(`类未建：${key}`);
    return id;
  };
  for (const c of CLASSES) {
    if (classIds[c.key]) continue;
    const r = await api(
      'POST',
      `/kbs/${kbId}/ontology/entity-types`,
      { key: c.key, label: c.label, description: c.description },
      { tolerate: [409] },
    );
    if (r?.id) classIds[c.key] = r.id;
  }
  for (const a of ATTRS) {
    if (relIds[a.key]) continue;
    const r = await api(
      'POST',
      `/kbs/${kbId}/ontology/relation-types`,
      {
        key: a.key,
        label: a.label,
        kind: 'attribute',
        temporal: 'state',
        datatype: a.datatype,
        domains: a.domains.map(classId),
      },
      { tolerate: [409] },
    );
    if (r?.id) relIds[a.key] = r.id;
  }
  if (!DRY) {
    onto = await api('GET', `/kbs/${kbId}/ontology`);
    relIds = Object.fromEntries(onto.relation_types.map((t) => [t.key, t.id]));
  }
  for (const rel of RELATIONS) {
    if (relIds[rel.key]) continue;
    const made = await api(
      'POST',
      `/kbs/${kbId}/ontology/relation-types`,
      {
        key: rel.key,
        label: rel.label,
        kind: 'relation',
        temporal: 'eternal',
        domains: rel.domains.map(classId),
        ranges: rel.ranges.map(classId),
        functional: !!rel.functional,
        inverse_functional: !!rel.inverse_functional,
        is_asymmetric: !!rel.asymmetric,
        is_irreflexive: !!rel.irreflexive,
        is_transitive: !!rel.transitive,
        qualifiers: (rel.qualifiers ?? []).map((k) => {
          const id = relIds[k];
          if (!id) throw new Error(`限定属性未建：${k}`);
          return id;
        }),
        description: rel.description,
      },
      { tolerate: [409] },
    );
    if (made?.id) relIds[rel.key] = made.id;
  }
  if (!DRY) {
    onto = await api('GET', `/kbs/${kbId}/ontology`);
    relIds = Object.fromEntries(onto.relation_types.map((t) => [t.key, t.id]));
  }
  log(
    `  类 ${onto.entity_types?.length ?? CLASSES.length} 个，属性/关系 ${onto.relation_types?.length ?? ATTRS.length + RELATIONS.length} 条`,
  );

  step(4, 'statements 推送源');
  const srcs = listOf(await api('GET', `/kbs/${kbId}/sources`), 'sources');
  let src = srcs.find((s) => s.kind === 'statements' && s.name === SOURCE_NAME);
  let ingest;
  if (!src) {
    const r = await api('POST', `/kbs/${kbId}/sources`, { kind: 'statements', name: SOURCE_NAME });
    src = r.source;
    ingest = r.ingest_token;
  } else {
    ingest = (await api('GET', `/kbs/${kbId}/sources/${src.id}/token`)).ingest_token;
  }
  log(`  source=${src.id}`);

  if (!VERIFY_ONLY) {
    step(5, '推送 statements → 类别词人工绑定 → 重抽触发本体确定性绑定');
    for (const d of DOCUMENTS) {
      const r = await api(
        'POST',
        `/sources/${src.id}/statements`,
        { external_id: d.external_id, e: d.entities, s: d.statements, n: [] },
        { bearer: ingest },
      );
      log(`  push ${d.external_id}: ${JSON.stringify(r)}`);
    }
    if (DRY) {
      log(`  [dry] 类别词判定：${KIND_WORDS.map((k) => `${k.word}→${k.class}`).join('、')}`);
      log('\n== dry-run 结束（未写任何东西，验收略）');
      return;
    }
    await decideKindWords(kbId);
    await api('POST', `/kbs/${kbId}/sources/${src.id}/re-extract`);
    log('  已排来源级重抽');
    await waitTyped(kbId, cfg.expect.edges, '干净态类型化边达到预期');
    log('  类型化边已齐');
  }

  step(6, '数据源与口径（占位）');
  const listDs = async () => listOf(await api('GET', '/admin/data-sources'), 'data_sources');
  let ds = (await listDs()).find((d) => d.name === cfg.datasource.name);
  if (!ds) {
    const r = await api(
      'POST',
      '/admin/data-sources',
      { name: cfg.datasource.name, conn_string: cfg.datasource.conn_string },
      { tolerate: [409, 500] },
    );
    ds = r?.id ? { id: r.id } : (await listDs()).find((d) => d.name === cfg.datasource.name);
  }
  if (!ds) throw new Error('数据源创建失败');
  await api('PUT', `/kbs/${kbId}/data-sources/${ds.id}`, {}, { tolerate: [400, 409] });
  const haveMaps = Number(psql(`SELECT count(*) FROM concept_mappings WHERE kb_id='${kbId}'`));
  if (!VERIFY_ONLY && haveMaps === 0) {
    for (const m of MAPPINGS) {
      await api('POST', `/kbs/${kbId}/mappings`, {
        concept: m.concept,
        kind: m.kind,
        source: cfg.datasource.name,
        table_name: m.table_name,
        expr: m.expr,
        unit: m.unit,
        summary: m.summary,
      });
    }
  }
  log(`  数据源 ${ds.id}，口径 ${VERIFY_ONLY ? haveMaps : MAPPINGS.length} 条`);

  step(7, '回归用例（人记的例子）');
  if (!VERIFY_ONLY) {
    const perPhrase = cfg.regression_sample_per_phrase ?? 3;
    const taken = {};
    const seen = new Set();
    const targets = [];
    for (const d of DOCUMENTS) {
      for (const s of d.statements) {
        const [, subject, phrase, object, value] = s;
        if (!cfg.regression_phrases.includes(phrase) || value !== null) continue;
        const key = `${subject}|${phrase}|${object}`;
        if (seen.has(key) || (taken[phrase] ?? 0) >= perPhrase) continue;
        seen.add(key);
        taken[phrase] = (taken[phrase] ?? 0) + 1;
        targets.push({ subject, phrase, object, key });
      }
    }
    for (const t of targets) {
      // 开放陈述不在实体详情里（详情只回类型化事实），直接按签名查库定位
      t.statement_id = psql(
        `SELECT f.id FROM facts f
           JOIN entities s ON s.id = f.subject_id AND s.kb_id = f.kb_id
           LEFT JOIN entities o ON o.id = f.object_id AND o.kb_id = f.kb_id
          WHERE f.kb_id='${kbId}' AND f.layer='open' AND f.invalidated_at IS NULL
            AND s.canonical_name='${q(t.subject)}' AND f.phrase='${q(t.phrase)}'
            AND o.canonical_name='${q(t.object)}'
          LIMIT 1`,
      );
      if (!t.statement_id) throw new Error(`开放陈述未找到：${t.key}`);
    }
    const existingCases = listOf(await api('GET', `/kbs/${kbId}/ontology/regressions`), 'cases');
    const haveStmts = new Set(existingCases.map((c) => c.statement_id));
    for (const t of targets) {
      if (haveStmts.has(t.statement_id)) continue;
      await api(
        'POST',
        `/kbs/${kbId}/ontology/regressions`,
        {
          statement_id: t.statement_id,
          expected_binding: 'bound',
          relation_type_id: relIds[t.phrase],
          direction: 'forward',
        },
        { tolerate: [409] },
      );
    }
    log(`  回归用例 ${targets.length} 条（每短语至多 ${perPhrase} 条）`);
  }

  step(8, '推理（公理规则）与一致性检查');
  // 负样例推没推过，既决定干净态那几条断言还成不成立，也决定能不能重跑传递闭包
  let negPushed = negativesPresent(kbId);
  if (!negPushed) {
    const run = await api('POST', `/kbs/${kbId}/rules/run`);
    log(`  rules/run: ${JSON.stringify(run)}`);
  } else {
    log('  负样例已在库里：跳过 rules/run（环上的传递闭包会炸），只跑一致性检查');
  }
  const consistency = await api('POST', `/kbs/${kbId}/consistency/check`);
  log(`  consistency: ${JSON.stringify(consistency)}`);

  step(9, '验收 · 干净态');
  const ontoNow = await api('GET', `/kbs/${kbId}/ontology`);
  check(
    `${cfg.expect.classes} 个类`,
    ontoNow.entity_types.length === cfg.expect.classes,
    `实际 ${ontoNow.entity_types.length}`,
  );
  const relKeys = new Set(ontoNow.relation_types.map((t) => t.key));
  const wantKeys = [...RELATIONS.map((r) => r.key), ...ATTRS.map((a) => a.key)];
  const missing = wantKeys.filter((k) => !relKeys.has(k));
  check(
    `${RELATIONS.length} 条关系 + ${ATTRS.length} 个属性全部声明`,
    missing.length === 0,
    `缺失 ${missing.join(',') || '无'}；实际 ${[...relKeys].join(',')}`,
  );

  const ents = entitiesByClass(kbId);
  const entDiff = Object.entries(cfg.expect.entities)
    .filter(([k, n]) => (ents[k] ?? 0) !== n)
    .map(([k, n]) => `${k} 期望 ${n} 实际 ${ents[k] ?? 0}`);
  check('各类实体数符合预期', entDiff.length === 0, entDiff.join('；') || JSON.stringify(ents));

  const got = typedEdges(kbId);
  const wantEdges = negPushed ? mergeCounts(cfg.expect.edges, negAdds) : cfg.expect.edges;
  const edgeDiff = Object.entries(wantEdges)
    .filter(([k, n]) => (got[k] ?? 0) !== n)
    .map(([k, n]) => `${k} 期望 ${n} 实际 ${got[k] ?? 0}`);
  check(
    `类型化边数符合预期${negPushed ? '（含负样例）' : ''}`,
    edgeDiff.length === 0,
    edgeDiff.join('；') || JSON.stringify(got),
  );

  for (const r of RELATIONS.filter(
    (x) => (x.qualifiers ?? []).length > 0 && (cfg.expect.edges[x.key] ?? 0) > 0,
  )) {
    const want = [...r.qualifiers].sort().join(',');
    // 负样例那条边故意不带限定，校验时按主客体名字把它排掉
    const negPairs = negPushed
      ? NEGATIVES.flatMap((d) =>
          d.statements.filter((s) => s[2] === r.key || s[2] === r.label),
        )
      : [];
    const excl = negPairs.length
      ? ` AND NOT (${negPairs
          .map(
            ([, s, , o]) =>
              `EXISTS (SELECT 1 FROM entities es WHERE es.id=f.subject_id AND es.canonical_name='${q(s)}')
               AND EXISTS (SELECT 1 FROM entities eo WHERE eo.id=f.object_id AND eo.canonical_name='${q(o)}')`,
          )
          .join(' OR ')})`
      : '';
    const gotQual = rows(
      `SELECT f.id || '|' || coalesce(string_agg(DISTINCT q.role, ',' ORDER BY q.role), '')
         FROM facts f
         JOIN relation_types rt ON rt.id = f.predicate_id
         LEFT JOIN statement_qualifiers q ON q.fact_id = f.id
        WHERE f.kb_id='${kbId}' AND f.layer='typed' AND f.invalidated_at IS NULL
          AND rt.key='${r.key}'${excl}
        GROUP BY f.id ORDER BY f.id`,
    );
    const bad = gotQual.filter((l) => l.split('|')[1] !== want);
    check(
      `${r.key} 每条边带 ${r.qualifiers.length} 个限定（${want}）`,
      gotQual.length === cfg.expect.edges[r.key] && bad.length === 0,
      `边 ${gotQual.length} 条，不符 ${bad.length} 条；${JSON.stringify(gotQual)}`,
    );
  }

  const bindings = rows(
    `SELECT phrase || '|' || status || '|' || coalesce(decided_by,'') || '|' || coalesce(direction,'')
       FROM phrase_bindings WHERE kb_id='${kbId}' ORDER BY phrase`,
  );
  const bound = bindings.filter((b) => b.includes('|bound|'));
  const byOntology = bound.filter((b) => b.includes('|ontology|'));
  check(
    `${cfg.expect.relation_phrases} 条关系短语全部绑定且由本体判定（无模型）`,
    bound.length >= cfg.expect.relation_phrases && byOntology.length === bound.length,
    JSON.stringify(bindings),
  );

  const cases = listOf(await api('GET', `/kbs/${kbId}/ontology/regressions`), 'cases');
  const passed = cases.filter((c) => c.last_result?.passed === true).length;
  check(
    `回归用例全部通过（${cases.length} 条）`,
    cases.length > 0 && passed === cases.length,
    `通过 ${passed}/${cases.length}`,
  );

  for (const [from, to] of cfg.expect.transitive_probes) {
    const d = await detail(kbId, await entityId(kbId, from));
    const hit = (d.derived ?? []).filter(
      (f) => f.rule === 'transitive' && f.subject === from && f.object === to,
    );
    check(
      `next_stage 传递闭包推出「${from} → ${to}」`,
      hit.length > 0,
      `derived=${JSON.stringify((d.derived ?? []).map((f) => `${f.rule}:${f.subject}->${f.object}`))}`,
    );
  }

  const maps = Number(psql(`SELECT count(*) FROM concept_mappings WHERE kb_id='${kbId}'`));
  check(`${MAPPINGS.length} 条因子口径（占位）已落库`, maps === MAPPINGS.length, `实际 ${maps}`);

  if (!negPushed) {
    const v0 = violations(kbId);
    const total = Object.values(v0).reduce((a, b) => a + b, 0);
    check(
      `干净态零违规（${cfg.expect.clean_violations}）`,
      total === cfg.expect.clean_violations,
      JSON.stringify(v0),
    );
  }

  step(10, '验收 · B 阶段挂载（measured_at_stage）');
  const mountRows = rows(
    `SELECT se.canonical_name || '|' || oe.canonical_name || '|' || coalesce(q.value #>> '{}', '')
       FROM facts f
       JOIN relation_types rt ON rt.id = f.predicate_id AND rt.kb_id = f.kb_id
       JOIN entities se ON se.id = f.subject_id AND se.kb_id = f.kb_id
       JOIN entities oe ON oe.id = f.object_id AND oe.kb_id = f.kb_id
       LEFT JOIN statement_qualifiers q ON q.fact_id = f.id AND q.role = 'measure_role'
      WHERE f.kb_id='${kbId}' AND f.layer='typed' AND f.invalidated_at IS NULL
        AND rt.key='measured_at_stage'
      ORDER BY 1`,
  );
  const gotMounts = mountRows.map((l) => {
    const [metric, stage, role] = l.split('|');
    return { metric, stage, role };
  });
  const mountKey = (m) => `${m.metric}|${m.stage}|${m.role}`;
  const wantMounts = new Set(MOUNTS.map(mountKey));
  const gotMountSet = new Set(gotMounts.map(mountKey));
  const missMount = [...wantMounts].filter((k) => !gotMountSet.has(k));
  const extraMount = [...gotMountSet].filter((k) => !wantMounts.has(k));
  check(
    `measured_at_stage 挂载边 ${MOUNTS.length} 条，与配置逐条一致`,
    gotMounts.length === MOUNTS.length && missMount.length === 0 && extraMount.length === 0,
    `实得 ${gotMounts.length} 条；缺 ${missMount.join('；') || '无'}；多 ${extraMount.join('；') || '无'}`,
  );

  const badRole = gotMounts.filter((m) => !['分子', '分母'].includes(m.role));
  check(
    '每条挂载边带 measure_role（分子/分母）',
    badRole.length === 0,
    badRole.map((m) => `${m.metric}→${m.stage}=${m.role || '空'}`).join('；'),
  );

  const byMetric = new Map();
  for (const m of gotMounts) byMetric.set(m.metric, [...(byMetric.get(m.metric) ?? []), m]);
  const noAnchor = METRIC_NAMES.filter((n) => !byMetric.has(n));
  const notMetric = [...byMetric.keys()].filter((n) => !METRIC_NAMES.includes(n));
  check(
    `${METRIC_NAMES.length} 个指标全部有度量锚点，且没有非指标挂载`,
    noAnchor.length === 0 && notMetric.length === 0,
    `无锚点 ${noAnchor.join('、') || '无'}；非指标 ${notMetric.join('、') || '无'}`,
  );

  const shapeBad = [];
  for (const [metric, ms] of byMetric) {
    const num = ms.filter((m) => m.role === '分子').length;
    const den = ms.filter((m) => m.role === '分母').length;
    const stages = new Set(ms.map((m) => m.stage));
    if (ms.length === 1) {
      if (num !== 1) shapeBad.push(`${metric} 单挂却是${ms[0].role}`);
    } else if (ms.length !== 2 || num !== 1 || den !== 1 || stages.size !== ms.length) {
      shapeBad.push(`${metric}(分子${num}/分母${den}；阶段 ${[...stages].join('/')})`);
    }
  }
  check(
    '比率型指标分子分母各一条且锚在不同阶段；绝对量指标只挂分子',
    shapeBad.length === 0,
    shapeBad.join('；'),
  );

  const stageNames = new Set(
    rows(`SELECT e.canonical_name FROM entities e
            JOIN entity_types et ON et.id = e.type_id AND et.kb_id = e.kb_id
           WHERE e.kb_id='${kbId}' AND e.merged_into IS NULL AND et.key='process_stage'`),
  );
  const stateCodes = new Set([...stageNames].map((n) => n.split('.').pop()));
  const notStage = gotMounts.filter((m) => !stageNames.has(m.stage));
  check(
    '挂载阶段都是本体里的流程阶段',
    notStage.length === 0,
    notStage.map((m) => m.stage).join('、'),
  );
  log('  指标 → 角色 → 锚点阶段（状态码）：');
  for (const m of gotMounts) {
    log(`    ${m.metric} → ${m.role} → ${m.stage}（${m.stage.split('.').pop()}）`);
  }

  // 分解口径引用状态码：filter_expr 里的每个状态码都得是本体里某个阶段的状态码
  const filterRows = rows(
    `SELECT se.canonical_name || '→' || oe.canonical_name || '|' || coalesce(q.value #>> '{}', '')
       FROM facts f
       JOIN relation_types rt ON rt.id = f.predicate_id AND rt.kb_id = f.kb_id
       JOIN entities se ON se.id = f.subject_id AND se.kb_id = f.kb_id
       JOIN entities oe ON oe.id = f.object_id AND oe.kb_id = f.kb_id
       JOIN statement_qualifiers q ON q.fact_id = f.id AND q.role = 'filter_expr'
      WHERE f.kb_id='${kbId}' AND f.layer='typed' AND f.invalidated_at IS NULL
        AND rt.key='decomposes_into'
      ORDER BY 1`,
  );
  const filterBad = [];
  for (const l of filterRows) {
    const [edge, expr] = l.split('|');
    const m = /state_code\s+in\s*\(([^)]*)\)/.exec(expr ?? '');
    const codes = (m?.[1] ?? '').split(',').map((c) => c.trim()).filter(Boolean);
    const unknown = codes.filter((c) => !stateCodes.has(c));
    if (!m || codes.length === 0 || unknown.length) {
      filterBad.push(`${edge}：${expr || '空'}${unknown.length ? `（未知状态码 ${unknown.join('/')}）` : ''}`);
    }
  }
  check(
    `分解边 filter_expr 引用本体状态码（${filterRows.length} 条）`,
    filterRows.length === cfg.expect.edges.decomposes_into && filterBad.length === 0,
    filterBad.join('；') || filterRows.map((l) => l.split('|')[1]).join(' / '),
  );

  const anchor = '估价.估价完成';
  const dAnchor = await detail(kbId, await entityId(kbId, anchor));
  const reach = new Set(
    (dAnchor.derived ?? [])
      .filter((f) => f.rule === 'transitive' && f.subject === anchor)
      .map((f) => f.object),
  );
  const wantStages = [...new Set(MOUNTS.map((m) => m.stage))].filter((s) => s !== anchor);
  const unreachable = wantStages.filter((s) => !reach.has(s));
  check(
    `锚点阶段都能从 ${anchor} 沿 next_stage 传递到达`,
    unreachable.length === 0,
    `到不了 ${unreachable.join('、') || '无'}`,
  );

  if (!SKIP_NEG && !negPushed && !VERIFY_ONLY) {
    step(11, '负样例：故意写错的边');
    for (const d of NEGATIVES) {
      const r = await api(
        'POST',
        `/sources/${src.id}/statements`,
        { external_id: d.external_id, e: d.entities, s: d.statements, n: [] },
        { bearer: ingest },
      );
      log(`  push ${d.external_id}（期望 ${d.expect}）: ${JSON.stringify(r)}`);
    }
    await api('POST', `/kbs/${kbId}/sources/${src.id}/re-extract`);
    await waitTyped(kbId, mergeCounts(cfg.expect.edges, negAdds), '负样例边类型化');
    // 环上的传递闭包会炸，所以这一步只跑一致性检查，不重跑 rules/run
    const c2 = await api('POST', `/kbs/${kbId}/consistency/check`);
    log(`  consistency: ${JSON.stringify(c2)}`);
    negPushed = true;
  }

  if (negPushed) {
    step(12, '验收 · 负样例被公理拦下');
    const v = violations(kbId);
    check(
      `反向边被 asymmetric 拦下（${cfg.expect.asymmetry_violations} 条）`,
      (v.asymmetry ?? 0) === cfg.expect.asymmetry_violations,
      JSON.stringify(v),
    );
    check(
      `环被 transitive 抓出来（≥${cfg.expect.min_cycle_violations} 条）`,
      (v.cycle ?? 0) >= cfg.expect.min_cycle_violations,
      JSON.stringify(v),
    );
    check(
      `跨泳道归属被 functional 拦下（${cfg.expect.functional_violations} 条）`,
      (v.functional ?? 0) === cfg.expect.functional_violations,
      JSON.stringify(v),
    );
  }

  const failed = results.filter((r) => !r.ok);
  log(`\n== 结果：${results.length - failed.length}/${results.length} 通过`);
  if (failed.length) {
    log('未通过：');
    for (const f of failed) log(`  - ${f.name}：${f.detail}`);
    process.exitCode = 1;
  }
}

main().catch((e) => {
  console.error(`\n失败：${e.message}`);
  process.exitCode = 1;
});