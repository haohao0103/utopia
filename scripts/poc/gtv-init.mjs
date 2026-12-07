#!/usr/bin/env node
// 配对 GTV 归因本体 POC · P1 初始化与验收（仅关系型范围，属性/规则推迟）
//
// 用法：
//   node scripts/poc/gtv-init.mjs            # 幂等执行全部步骤 + 验收
//   node scripts/poc/gtv-init.mjs --fresh    # 先删掉同名库再重建（干净基线）
//   node scripts/poc/gtv-init.mjs --dry-run  # 只打印将发出的写请求
//   node scripts/poc/gtv-init.mjs --verify   # 不写任何东西，只跑验收
//   GTV_KB_NAME='配对GTV归因POC·演示' node scripts/poc/gtv-init.mjs   # 换一个库名，旁边另建一个库
//
// 全程不依赖模型：statements 源跳过 embedding，关系短语走本体确定性绑定（#1242），
// 类别词走人工判定 API。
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
const NO_WRITE = DRY || VERIFY_ONLY;

const BASE = process.env.UTOPIA_BASE ?? cfg.base;
const DB = process.env.UTOPIA_DATABASE_URL ?? cfg.database_url;
const ZERO = '00000000-0000-0000-0000-000000000000';
const SOURCE_NAME = 'gtv-statements';
const KB_NAME = process.env.GTV_KB_NAME ?? cfg.kb.name;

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

async function waitFor(probe, what, tries = 40, gap = 1500) {
  for (let i = 0; i < tries; i++) {
    const v = await probe();
    if (v) return v;
    await sleep(gap);
  }
  throw new Error(`等待超时：${what}`);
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
  for (const q of cfg.questions) {
    if (!asked.has(q)) {
      await api('POST', `/kbs/${kbId}/questions`, { question: q }, { tolerate: [409] });
    }
  }
  log(`  CQ ${cfg.questions.length} 条`);

  step(3, '本体：类 / 限定属性 / 关系（含公理）');
  let onto = await api('GET', `/kbs/${kbId}/ontology`);
  const classIds = Object.fromEntries(onto.entity_types.map((t) => [t.key, t.id]));
  let relIds = Object.fromEntries(onto.relation_types.map((t) => [t.key, t.id]));
  for (const c of cfg.classes) {
    if (classIds[c.key]) continue;
    const r = await api(
      'POST',
      `/kbs/${kbId}/ontology/entity-types`,
      { key: c.key, label: c.label, description: c.description },
      { tolerate: [409] },
    );
    if (r?.id) classIds[c.key] = r.id;
  }
  for (const a of cfg.qualifier_attributes) {
    if (relIds[a.key]) continue;
    await api(
      'POST',
      `/kbs/${kbId}/ontology/relation-types`,
      {
        key: a.key,
        label: a.label,
        kind: 'attribute',
        temporal: 'state',
        datatype: a.datatype,
        domains: [classIds.metric],
      },
      { tolerate: [409] },
    );
  }
  onto = await api('GET', `/kbs/${kbId}/ontology`);
  relIds = Object.fromEntries(onto.relation_types.map((t) => [t.key, t.id]));
  for (const r of cfg.relations) {
    if (relIds[r.key]) continue;
    await api(
      'POST',
      `/kbs/${kbId}/ontology/relation-types`,
      {
        key: r.key,
        label: r.label,
        kind: 'relation',
        temporal: 'eternal',
        domains: r.domains.map((k) => classIds[k]),
        ranges: r.ranges.map((k) => classIds[k]),
        is_asymmetric: !!r.asymmetric,
        is_irreflexive: !!r.irreflexive,
        is_transitive: !!r.transitive,
        qualifiers: (r.qualifiers ?? []).map((k) => relIds[k]),
        description: r.description,
      },
      { tolerate: [409] },
    );
  }
  onto = await api('GET', `/kbs/${kbId}/ontology`);
  relIds = Object.fromEntries(onto.relation_types.map((t) => [t.key, t.id]));
  log(`  类 ${onto.entity_types.length} 个，属性/关系 ${onto.relation_types.length} 条`);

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
    for (const d of cfg.documents) {
      const r = await api(
        'POST',
        `/sources/${src.id}/statements`,
        { external_id: d.external_id, e: d.entities, s: d.statements, n: [] },
        { bearer: ingest },
      );
      log(`  push ${d.external_id}: ${JSON.stringify(r)}`);
    }
    for (const k of cfg.kind_words) {
      const r = await api(
        'POST',
        `/kbs/${kbId}/review/alignment/kind-words/${encodeURIComponent(k.word)}`,
        { class: k.class },
      );
      log(`  类别词 ${k.word} → ${k.class}: ${JSON.stringify(r)}`);
    }
    await api('POST', `/kbs/${kbId}/sources/${src.id}/re-extract`);
    log('  已排来源级重抽');
  }

  const gtvId = await waitFor(
    async () => {
      try {
        return await entityId(kbId, '配对GTV');
      } catch {
        return null;
      }
    },
    '实体「配对GTV」出现',
  );

  if (!VERIFY_ONLY) {
    await waitFor(
      async () => {
        const d = await detail(kbId, gtvId);
        return (
          d.facts.filter(
            (f) =>
              f.predicate_key === 'decomposes_into' &&
              f.inferred === false &&
              f.direction === 'out',
          ).length >= cfg.expect.decomposition_edges
        );
      },
      '6 条分解边类型化',
    );
    log('  6 条分解边已类型化');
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
  if (!NO_WRITE && haveMaps === 0) {
    for (const m of cfg.mappings) {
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
  log(`  数据源 ${ds.id}，口径 ${NO_WRITE ? haveMaps : cfg.mappings.length} 条`);

  step(7, '回归用例（人记的例子）');
  const targets = [];
  for (const d of cfg.documents) {
    for (const s of d.statements) {
      const [, subject, phrase, object, value] = s;
      if (!cfg.regression_phrases.includes(phrase) || value !== null) continue;
      targets.push({ subject, phrase, object });
    }
  }
  const seen = new Set();
  const q = (s) => s.replace(/'/g, "''");
  for (const t of targets) {
    const key = `${t.subject}|${t.phrase}|${t.object}`;
    if (seen.has(key)) continue;
    seen.add(key);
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
    if (!t.statement_id) throw new Error(`开放陈述未找到：${key}`);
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
  log(`  回归用例 ${targets.length} 条`);

  step(8, '推理（公理规则）与一致性检查');
  const run = await api('POST', `/kbs/${kbId}/rules/run`);
  log(`  rules/run: ${JSON.stringify(run)}`);
  const consistency = await api('POST', `/kbs/${kbId}/consistency/check`);
  log(`  consistency: ${JSON.stringify(consistency)}`);

  step(9, '验收');
  const ontoNow = await api('GET', `/kbs/${kbId}/ontology`);
  check('4 个类', ontoNow.entity_types.length === 4, `实际 ${ontoNow.entity_types.length}`);
  const relKeys = new Set(ontoNow.relation_types.map((t) => t.key));
  const wantKeys = [
    ...cfg.relations.map((r) => r.key),
    ...cfg.qualifier_attributes.map((a) => a.key),
  ];
  const missing = wantKeys.filter((k) => !relKeys.has(k));
  check(
    '4 条关系 + 3 个限定属性全部声明（known_as 为系统自带）',
    missing.length === 0,
    `缺失 ${missing.join(',') || '无'}；实际 ${[...relKeys].join(',')}`,
  );

  const gtv = await detail(kbId, gtvId);
  const typedOut = gtv.facts.filter(
    (f) => f.predicate_key === 'decomposes_into' && f.inferred === false && f.direction === 'out',
  );
  check(
    `配对GTV 有 ${cfg.expect.decomposition_edges} 条类型化分解边`,
    typedOut.length === cfg.expect.decomposition_edges,
    `实际 ${typedOut.length}`,
  );

  const qualRows = psql(
    `SELECT f.id, count(q.role)
       FROM facts f JOIN relation_types r ON r.id = f.predicate_id
       LEFT JOIN statement_qualifiers q ON q.fact_id = f.id
      WHERE f.kb_id='${kbId}' AND f.layer='typed' AND f.invalidated_at IS NULL
        AND r.key='decomposes_into'
      GROUP BY f.id ORDER BY f.id`,
  )
    .split('\n')
    .filter(Boolean)
    .map((l) => l.split('\t'));
  const withQual = qualRows.filter(([, n]) => Number(n) === cfg.expect.qualifiers_per_edge).length;
  check(
    `6 条分解边各带 ${cfg.expect.qualifiers_per_edge} 个限定（seq/filter_expr/caliber_ref）`,
    withQual === cfg.expect.decomposition_edges,
    `符合 ${withQual} 条；全部 ${JSON.stringify(qualRows)}`,
  );

  const bindings = psql(
    `SELECT phrase || '|' || status || '|' || coalesce(decided_by,'') || '|' || coalesce(direction,'')
       FROM phrase_bindings WHERE kb_id='${kbId}' ORDER BY phrase`,
  )
    .split('\n')
    .filter(Boolean);
  const bound = bindings.filter((b) => b.includes('|bound|')).length;
  check(
    '4 条关系短语全部绑定且由本体判定（无模型）',
    bound >= 4 && bindings.every((b) => b.includes('|ontology|') || !b.includes('|bound|')),
    JSON.stringify(bindings),
  );

  const cases = listOf(await api('GET', `/kbs/${kbId}/ontology/regressions`), 'cases');
  const passed = cases.filter((c) => c.last_result?.passed === true).length;
  check(
    `回归用例全部通过（${cases.length} 条）`,
    cases.length > 0 && passed === cases.length,
    `通过 ${passed}/${cases.length}`,
  );

  const violations = psql(
    `SELECT kind || '|' || status FROM axiom_violations WHERE kb_id='${kbId}' ORDER BY kind`,
  )
    .split('\n')
    .filter(Boolean);
  const asym = violations.filter((v) => v.startsWith('asymmetry|')).length;
  check(
    `反向边被 asymmetric 公理拦下（${cfg.expect.asymmetry_violations} 条）`,
    asym === cfg.expect.asymmetry_violations,
    JSON.stringify(violations),
  );

  const stageId = await entityId(kbId, '估价阶段');
  const stage = await detail(kbId, stageId);
  const derivedNext = (stage.derived ?? []).filter(
    (f) => f.rule === 'transitive' && f.object === '履约阶段',
  );
  check(
    'next_stage 传递闭包推出「估价阶段 → 履约阶段」',
    derivedNext.length > 0,
    `derived=${JSON.stringify((stage.derived ?? []).map((f) => `${f.rule}:${f.subject}->${f.object}`))}`,
  );

  const maps = Number(psql(`SELECT count(*) FROM concept_mappings WHERE kb_id='${kbId}'`));
  check('6 条因子口径（占位）已落库', maps === cfg.mappings.length, `实际 ${maps}`);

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