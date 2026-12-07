import assert from "node:assert/strict";
import { execFileSync, spawn } from "node:child_process";
import { randomUUID } from "node:crypto";
import { mkdtempSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { createRequire } from "node:module";
import { fileURLToPath } from "node:url";
import test from "node:test";
import { createServer } from "vite";
// 0076 cut 4 的浏览器点击验收（评审工作台）：gaps 展示、按源表分组、
// 证据可见、组头一次点击批量采纳（含部分失败留痕）。API 全部 mock，
// 断言的是真实 Chromium 里点出来的行为，不是组件单测。
// From web/ after installing the app dependencies (no app dependency/lockfile changes):
// npm install --prefix /tmp/utopia-cut4-browser-test --no-audit --no-fund --package-lock=false playwright-core@1.58.2
// CUT4_PLAYWRIGHT_PATH=/tmp/utopia-cut4-browser-test/node_modules/playwright-core CUT4_CHROMIUM_PATH="/path/to/chromium" node --test tests/ontology-review-workbench.test.mjs
// Set CUT4_CHROMIUM_PATH to an installed Chrome/Chromium executable, e.g.
// /Applications/Google Chrome.app/Contents/MacOS/Google Chrome on macOS.
// These on-demand Node browser tests are separate from pnpm test (Vitest) and CI.
const require = createRequire(import.meta.url);
const { chromium } = require(
  process.env.CUT4_PLAYWRIGHT_PATH || "playwright-core",
);
const root = fileURLToPath(new URL("../", import.meta.url));
const entry = `
import React from 'react'; import {createRoot} from 'react-dom/client';
import {QueryClient,QueryClientProvider} from '@tanstack/react-query';
import {createRouter,createRootRoute,createRoute,RouterProvider,Outlet} from '@tanstack/react-router';
import {Ontology} from '/src/pages/Ontology.tsx'; import {ToastHost} from '/src/toast.tsx';
import '/src/styles.css';
const parent=createRootRoute({component:Outlet});
const routes=['/kb/$kbId/ontology','/kb/$kbId/review'].map(path=>createRoute({getParentRoute:()=>parent,path,component:Ontology}));
const router=createRouter({routeTree:parent.addChildren(routes)});
const client=new QueryClient({defaultOptions:{queries:{retry:false},mutations:{retry:false}}});
const tree=React.createElement(QueryClientProvider,{client},React.createElement(RouterProvider,{router}),React.createElement(ToastHost));
createRoot(document.getElementById('root')).render(tree);
`;
function plugin() {
  return {
    name: "ontology-cut4-fixture",
    enforce: "pre",
    resolveId(id) {
      if (id === "/ontology-cut4-entry.js") return "\0ontology-cut4-entry";
    },
    load(id) {
      if (id === "\0ontology-cut4-entry") return entry;
    },
    configureServer(server) {
      server.middlewares.use(async (req, res, next) => {
        if (!req.url.startsWith("/kb/")) return next();
        try {
          res.setHeader("content-type", "text/html");
          res.end(
            await server.transformIndexHtml(
              req.url,
              '<html><body><div id="root"></div><script type="module" src="/ontology-cut4-entry.js"></script></body></html>',
            ),
          );
        } catch (e) {
          next(e);
        }
      });
    },
  };
}

/* ---------- fixtures ---------- */
const KB = "one";
const src = (table, column) => ({
  source: "shopdb",
  table: `public.${table}`,
  ...(column ? { column } : {}),
});
const classEvidence = (sampled) => ({
  columns: [
    { column: "id", data_type: "integer", is_primary_key: true, null_ratio: 0, distinct_ratio: 1, sampled_rows: sampled },
    { column: "name", data_type: "text", null_ratio: 0.02, distinct_ratio: 0.9, sampled_rows: sampled },
  ],
});
const proposalsFixture = () => ({
  map_to: [],
  entity_types: [
    {
      key: "customer", label: "Customer", proposed_by: "exploration",
      source: src("customers"),
      evidence: classEvidence(500),
      reason: "one row per customer",
    },
    {
      key: "order", label: "Order", proposed_by: "exploration",
      source: src("orders"),
      evidence: classEvidence(300),
    },
    { key: "widget", label: "Widget", proposed_by: "agent", serves: ["q1"] },
    // 宽表：1 类 + 60 属性 = 61 条，超过服务端一批 50 的上限——一次点击要分片发
    {
      key: "wide", label: "Wide", proposed_by: "exploration",
      source: src("wide"),
      evidence: classEvidence(200),
    },
  ],
  relation_types: [
    {
      key: "placed_by", label: "placed by", proposed_by: "exploration",
      source: src("orders", "customer_id"),
      domains: ["order"], ranges: ["customer"],
      evidence: { declared_fk: true, join_probe: true, containment: 0.98 },
    },
  ],
  attribute_types: [
    {
      key: "email", label: "email", datatype: "text", proposed_by: "exploration",
      source: src("customers", "email"),
      domains: ["customer"],
      evidence: { sampled_rows: 500, null_ratio: 0.01, distinct_values: ["a@x.com", "b@y.com"] },
    },
    {
      key: "total", label: "total", datatype: "decimal", proposed_by: "exploration",
      source: src("orders", "total"),
      domains: ["order"],
      evidence: { sampled_rows: 300 },
    },
    ...Array.from({ length: 60 }, (_, i) => ({
      key: `w_col_${i}`, label: `w col ${i}`, datatype: "text", proposed_by: "exploration",
      source: src("wide", `col_${i}`),
      domains: ["wide"],
      evidence: { sampled_rows: 200 },
    })),
  ],
});
const reportFixture = (pending) => ({
  questions: { accepted: 1, proposed: 0, checked: 0, answered: 0, answered_with_graph: 0, answered_graph_only: 0 },
  proposals: { open: pending ? 5 : 0, adopted: pending ? 0 : 5, adopted_edited: 0, rejected: 0, decided: pending ? 0 : 5, changed: 0, changed_share: null },
  uncovered: { kind_words: 0, phrases: 0 },
  gaps: pending
    ? [{ id: "q1", question: "Who bought what?", missing: [], pending: ["customer", "email", "order", "total", "placed_by"] }]
    : [],
});

test("0076 cut 4 review workbench: click acceptance in a real browser", { timeout: 180000 }, async (t) => {
  const browser = await chromium.launch({
    headless: true,
    ...(process.env.CUT4_CHROMIUM_PATH
      ? { executablePath: process.env.CUT4_CHROMIUM_PATH }
      : {}),
  });
  t.after(() => browser.close());
  const server = await createServer({
    root,
    configFile: false,
    plugins: [plugin()],
    resolve: { alias: { "@": `${root}src` } },
    esbuild: { jsx: "automatic" },
    server: { host: "127.0.0.1", port: 0, hmr: false },
  });
  t.after(() => server.close());
  await server.listen();
  const origin = `http://127.0.0.1:${server.httpServer.address().port}`;

  const context = await browser.newContext({ viewport: { width: 1440, height: 900 } });
  t.after(() => context.close());
  const page = await context.newPage();
  page.setDefaultTimeout(15000);
  const errors = [];
  page.on("pageerror", (e) => errors.push(e.message));

  // 可变状态：批量采纳后报告翻面（pending → 空），本体照旧空——mock 只演路由契约
  let pending = true;
  const batches = [];
  const singleAdopts = [];
  const proposals = proposalsFixture();
  await page.route("**/api/**", async (route) => {
    const p = new URL(route.request().url()).pathname;
    const json = (body) => route.fulfill({ json: body });
    if (p === "/api/v1/auth/me") return json({ id: "user", is_admin: true });
    if (p === "/api/v1/workspaces") return json([{ id: "ws", name: "workspace" }]);
    if (p === "/api/v1/workspaces/ws/kbs")
      return json([{ id: KB, name: "shop", workspace_id: "ws", my_role: "owner" }]);
    if (p === `/api/v1/kbs/${KB}/ontology`)
      return json({ entity_types: [], relation_types: [] });
    if (p.endsWith("/ontology/uniqueness")) return json({ candidates: [] });
    if (p.endsWith("/rules")) return json({ rules: [] });
    if (p.endsWith("/ontology/regressions")) return json({ cases: [] });
    if (p.endsWith("/questions")) return json([]);
    if (p.endsWith("/questions/report"))
      return json(pending ? reportFixture(true) : reportFixture(false));
    if (p.endsWith("/ontology/proposals/adopt-batch")) {
      const body = route.request().postDataJSON();
      batches.push(body.items);
      // 演真实服务端的契约：坏域的属性拒掉带 code，其余成功、不回滚
      const adopted = [];
      const failed = [];
      for (const it of body.items) {
        if (it.key === "total")
          failed.push({ section: it.section, key: it.key, code: "unknown_class", message: "domain class not in the ontology" });
        else adopted.push({ section: it.section, key: it.key, id: `id-${it.key}`, skipped: [] });
      }
      if (adopted.length > 0) pending = false;
      return json({ adopted, failed });
    }
    if (p.endsWith("/ontology/proposals/adopt")) {
      singleAdopts.push(route.request().postDataJSON());
      return json({ id: "id-single", skipped: [] });
    }
    if (p.endsWith("/ontology/proposals")) return json(proposals);
    if (p.endsWith("/consistency/check"))
      return json({ edges: 0, predicates_with_axioms: 0, found: 0, inserted: 0, cleared: 0, cycles_capped: 0, classes: 0, defects_found: 0, defects_new: 0 });
    errors.push(`Unexpected ${p}`);
    return route.fulfill({ status: 500, json: { error: "Unexpected request" } });
  });

  await page.goto(`${origin}/kb/${KB}/ontology`);

  /* ---- 1. 进评审页：gaps 点名等采纳的键 ---- */
  await page.getByRole("button", { name: "Unmatched", exact: true }).click();
  await page.getByText("Not in the ontology yet").first().waitFor();
  await page.getByText("Questions still missing pieces").waitFor();
  await page.getByText("Who bought what?").waitFor();
  await page
    .getByText("waiting for adoption: customer, email, order, total, placed_by")
    .waitFor();

  /* ---- 2. 按源表分组：两个组头，各带一次点击全采纳 ---- */
  const customersGroup = page
    .locator("div.rounded.border")
    .filter({ hasText: "shopdb · public.customers" });
  const ordersGroup = page
    .locator("div.rounded.border")
    .filter({ hasText: "shopdb · public.orders" });
  await customersGroup.getByRole("button", { name: "Adopt all 2" }).waitFor();
  await ordersGroup.getByRole("button", { name: "Adopt all 3" }).waitFor();

  // 组内类在前、属性在后（评审时先建类再挂属性）
  const customersKeys = await customersGroup
    .locator("span.font-mono")
    .allTextContents();
  assert.deepEqual(
    customersKeys.filter((k) => k === "customer" || k === "email"),
    ["customer", "email"],
  );

  /* ---- 3. 证据在卡片上可见：采样行数、样本值、join 验证勾、声明 FK ---- */
  await customersGroup.getByText("500 rows sampled").first().waitFor();
  await customersGroup.getByText("a@x.com · b@y.com").waitFor();
  await ordersGroup.getByText("✓ join verified").waitFor();
  await ordersGroup.getByText("declared FK").waitFor();
  await ordersGroup.getByText("98% values contained").waitFor();
  // schema chip（violet）区别于文档路
  assert.ok((await page.getByText("schema", { exact: true }).count()) >= 5);
  // 文档路的提案照旧平铺，不进组
  await page.getByText("widget", { exact: true }).waitFor();

  /* ---- 4. 一次点击采纳 orders 组：2 成功 1 失败带话，失败留队列 ---- */
  await ordersGroup.getByRole("button", { name: "Adopt all 3" }).click();
  await page.getByText("Adopted 2 proposals").waitFor();
  await page
    .getByText("1 could not be adopted yet — see the message on it.")
    .waitFor();
  // 请求形状：类在前，随后关系与属性；一个请求，不是三次单条采纳
  assert.equal(batches.length, 1);
  assert.deepEqual(batches[0], [
    { section: "entity_types", key: "order" },
    { section: "relation_types", key: "placed_by" },
    { section: "attribute_types", key: "total" },
  ]);
  assert.equal(singleAdopts.length, 0);
  // 成功的走了，失败的 total 留在队列里
  await ordersGroup.getByText("total", { exact: true }).first().waitFor();
  // 失败的话写在卡片上（toast 只报个数）——评审人不用猜为什么采不了
  await ordersGroup
    .getByText("domain class not in the ontology")
    .waitFor();
  assert.equal(await ordersGroup.getByText("placed_by", { exact: true }).count(), 0);
  assert.equal(await ordersGroup.locator("span.font-mono", { hasText: /^order$/ }).count(), 0);
  // 失败的按钮变成单条（组里只剩它一个）
  await ordersGroup.getByRole("button", { name: "Adopt this table" }).waitFor();

  /* ---- 5. gaps 随采纳刷新：等采纳的键清空 ---- */
  await page
    .waitForFunction(() => {
      const el = [...document.querySelectorAll("h4")].find(
        (h) => h.textContent === "Questions still missing pieces",
      );
      return !el;
    });

  /* ---- 6. customers 组第二次点击：整组走人，队列只剩失败的那条 ---- */
  await customersGroup.getByRole("button", { name: "Adopt all 2" }).click();
  await page.getByText("Adopted 2 proposals").waitFor();
  assert.equal(batches.length, 2);
  assert.deepEqual(batches[1], [
    { section: "entity_types", key: "customer" },
    { section: "attribute_types", key: "email" },
  ]);
  await page.waitForFunction(
    () => !document.body.textContent.includes("shopdb · public.customers"),
  );

  /* ---- 7. 宽表 61 条一组：一次点击，客户端切成 50+11 两批顺序发 ---- */
  const wideGroup = page
    .locator("div.rounded.border")
    .filter({ hasText: "shopdb · public.wide" });
  await wideGroup.getByRole("button", { name: "Adopt all 61" }).click();
  await page.waitForFunction(
    () => !document.body.textContent.includes("shopdb · public.wide"),
  );
  assert.equal(batches.length, 4);
  assert.equal(batches[2].length, 50);
  assert.equal(batches[3].length, 11);
  // 类在第一批头一条；两批合起来正好是整组 61 条
  assert.deepEqual(batches[2][0], { section: "entity_types", key: "wide" });
  assert.equal(
    new Set([...batches[2], ...batches[3]].map((i) => i.key)).size,
    61,
  );
  assert.equal(singleAdopts.length, 0);
  // 单表采纳点击数：组头 1 次 ≤ 3 次验收线
  assert.deepEqual(errors, []);
});

/* ================= 真后端 + 真库 + 真浏览器（0076 cut 4 端到端） =================
 * 上面那条 mock 契约，这条演真的：起 utopia-server 二进制连一个现建现拆的
 * Postgres 库，注册首用户、建库，SQL 落认下的问题与库表路提案（探索路的
 * 提案本来就是画像任务写库的，这里照同一张表同一些列落），然后浏览器里
 * 点组头——真 adopt() 事务建类建属性，坏域的那条真拒掉留 open，最后回库里
 * 数行验证。需要本机 psql 可达的 Postgres 与已编译的 target/debug/utopia-server：
 *   cargo build -p utopia-server
 *   CUT4_E2E_PG=postgres://<user>@localhost:5432/postgres \
 *   CUT4_PLAYWRIGHT_PATH=... CUT4_CHROMIUM_PATH=... node --test tests/ontology-review-workbench.test.mjs
 * 没设 CUT4_E2E_PG 时跳过（同后端连库测试的口径）。
 */
test("0076 cut 4 review workbench: real server, real database, real clicks", { timeout: 300000, skip: !process.env.CUT4_E2E_PG }, async (t) => {
  const pgBase = process.env.CUT4_E2E_PG; // 指向 maintenance 库（如 .../postgres）
  const dbName = `utopia_cut4_e2e_${randomUUID().replaceAll("-", "").slice(0, 12)}`;
  const pgUrl = new URL(pgBase);
  pgUrl.pathname = `/${dbName}`;
  const psql = (db, sql) =>
    execFileSync("psql", ["-h", pgUrl.hostname, "-p", pgUrl.port || "5432", "-d", db, "-v", "ON_ERROR_STOP=1", "-Atc", sql], {
      encoding: "utf8",
      env: { ...process.env, ...(pgUrl.password ? { PGPASSWORD: decodeURIComponent(pgUrl.password) } : {}) },
    });
  const maintenance = pgBase.replace(/\/[^/]*$/, "/postgres");
  execFileSync("psql", [maintenance, "-v", "ON_ERROR_STOP=1", "-Atc", `CREATE DATABASE ${dbName};`], {
    env: { ...process.env, ...(pgUrl.password ? { PGPASSWORD: decodeURIComponent(pgUrl.password) } : {}) },
  });
  t.after(() => {
    try {
      execFileSync("psql", [maintenance, "-Atc", `DROP DATABASE IF EXISTS ${dbName} WITH (FORCE);`], {
        env: { ...process.env, ...(pgUrl.password ? { PGPASSWORD: decodeURIComponent(pgUrl.password) } : {}) },
      });
    } catch { /* 拆库失败不影响判定 */ }
  });

  // 起真服务端：迁移自己跑，数据目录现建。端口自己先探一个空闲的——
  // 服务端日志把 bind_addr 原样打出来，端口 0 会打出 :0，读不到真实口
  const { createServer: netServer } = await import("node:net");
  const port = await new Promise((resolve, reject) => {
    const s = netServer();
    s.once("error", reject);
    s.listen(0, "127.0.0.1", () => {
      const p = s.address().port;
      s.close(() => resolve(p));
    });
  });
  const dataDir = mkdtempSync(join(tmpdir(), "utopia-cut4-e2e-"));
  const serverBin = fileURLToPath(new URL("../../target/debug/utopia-server", import.meta.url));
  const proc = spawn(serverBin, [], {
    env: {
      ...process.env,
      UTOPIA_DATABASE_URL: pgUrl.toString(),
      UTOPIA_BIND_ADDR: `127.0.0.1:${port}`,
      UTOPIA_DATA_DIR: dataDir,
      UTOPIA_WEB_DIST: join(dataDir, "no-dist"),
    },
    stdio: ["ignore", "pipe", "pipe"],
  });
  t.after(() => proc.kill());
  const origin = await new Promise((resolve, reject) => {
    let buf = "";
    const timer = setTimeout(() => reject(new Error(`server did not start:\n${buf}`)), 60000);
    const onData = (d) => {
      buf += d;
      const m = buf.match(/服务启动于 (http:\/\/127\.0\.0\.1:\d+)/);
      if (m) { clearTimeout(timer); resolve(m[1]); }
    };
    proc.stdout.on("data", onData);
    proc.stderr.on("data", onData);
    proc.on("exit", (code) => { clearTimeout(timer); reject(new Error(`server exited ${code}:\n${buf}`)); });
  });

  // 注册首用户（引导部署）、建库——全走真 HTTP
  const api = async (path, body, cookie) => {
    const res = await fetch(origin + path, {
      method: body ? "POST" : "GET",
      headers: { ...(body ? { "content-type": "application/json" } : {}), ...(cookie ? { cookie } : {}) },
      body: body ? JSON.stringify(body) : undefined,
    });
    const text = await res.text();
    assert.ok(res.ok, `${path} -> ${res.status}: ${text}`);
    return { json: JSON.parse(text), setCookie: res.headers.getSetCookie() };
  };
  const reg = await api("/api/v1/auth/register", {
    email: "cut4-e2e@test.local", password: "cut4-e2e-password", display_name: "Cut4 E2E",
  });
  const cookie = reg.setCookie.map((c) => c.split(";")[0]).join("; ");
  const ws = reg.json.workspace.id;
  const user = reg.json.user.id;
  const kb = (await api(`/api/v1/workspaces/${ws}/kbs`, { name: "cut4-e2e-shop" }, cookie)).json.id;

  // 库表路提案落库：与画像任务写的是同一张表同一些列（exploration + source + evidence）
  const srcOf = (table, column) => ({ source: "shopdb", table: `public.${table}`, ...(column ? { column } : {}) });
  const clsEvidence = (n) => ({ columns: [
    { column: "id", data_type: "integer", is_primary_key: true, null_ratio: 0, distinct_ratio: 1, sampled_rows: n },
    { column: "name", data_type: "text", null_ratio: 0.02, distinct_ratio: 0.9, sampled_rows: n },
  ] });
  const seeds = [
    ["entity_types", "customer", { key: "customer", label: "Customer", description: "one row per customer", source: srcOf("customers") }, clsEvidence(500)],
    ["attribute_types", "email", { key: "email", label: "email", datatype: "text", domains: ["customer"], source: srcOf("customers", "email") },
      { sampled_rows: 500, null_ratio: 0.01, distinct_values: ["a@x.com", "b@y.com"] }],
    ["entity_types", "order", { key: "order", label: "Order", description: "one row per order", source: srcOf("orders") }, clsEvidence(300)],
    ["relation_types", "placed_by", { key: "placed_by", label: "placed by", description: "order to customer", temporal: "state", domains: ["order"], ranges: ["customer"], source: srcOf("orders", "customer_id") },
      { declared_fk: true, join_probe: true, containment: 0.98 }],
    // 注定失败的一条：域指向不存在的类。真 adopt() 该拒它并留 open
    ["attribute_types", "total", { key: "total", label: "total", datatype: "decimal", domains: ["no_such_class"], source: srcOf("orders", "total") },
      { sampled_rows: 300 }],
  ];
  const lit = (v) => `'${JSON.stringify(v).replaceAll("'", "''")}'::jsonb`;
  psql(dbName, `INSERT INTO ontology_proposals (id,kb_id,section,key,payload,proposed_by,serves,signatures,evidence) VALUES ${
    seeds.map(([s, k, p, e]) => `('${randomUUID()}','${kb}','${s}','${k}',${lit(p)},'exploration','{}','{}'::jsonb,${lit(e)})`).join(",")
  };`);
  // 认下的问题走真 API（人提的问题一落地就是 accepted）
  await api(`/api/v1/kbs/${kb}/questions`, {
    question: "Who bought what?",
    needs: { classes: ["customer", "order"], properties: ["email", "placed_by", "total"] },
  }, cookie);

  // vite 真页面，/api 代理到真服务端——不 mock 任何请求。
  // bind 只给了 127.0.0.1，而日志同时报 ::1：fetch 一律走 IPv4 字面量，
  // 不然 Node 解析 localhost 先试 ::1，服务端没听那边就 ECONNREFUSED
  const server = await createServer({
    root, configFile: false, plugins: [plugin()],
    resolve: { alias: { "@": `${root}src` } },
    esbuild: { jsx: "automatic" },
    server: { host: "127.0.0.1", port: 0, hmr: false, proxy: { "/api": origin } },
  });
  t.after(() => server.close());
  await server.listen();
  const webOrigin = `http://127.0.0.1:${server.httpServer.address().port}`;

  const browser = await chromium.launch({
    headless: true,
    ...(process.env.CUT4_CHROMIUM_PATH ? { executablePath: process.env.CUT4_CHROMIUM_PATH } : {}),
  });
  t.after(() => browser.close());
  const context = await browser.newContext({ viewport: { width: 1440, height: 900 } });
  t.after(() => context.close());
  // 真会话：注册发的 cookie 直接给浏览器（HttpOnly 的 utopia_token）
  await context.addCookies(reg.setCookie.map((c) => {
    const [pair] = c.split(";");
    const eq = pair.indexOf("=");
    return { name: pair.slice(0, eq), value: pair.slice(eq + 1), url: webOrigin, httpOnly: /httponly/i.test(c) };
  }));
  const page = await context.newPage();
  page.setDefaultTimeout(20000);
  const errors = [];
  page.on("pageerror", (e) => errors.push(e.message));
  await page.goto(`${webOrigin}/kb/${kb}/ontology`);

  /* gaps：真报告路由算出来的 pending */
  await page.getByRole("button", { name: "Unmatched", exact: true }).click();
  await page.getByText("Questions still missing pieces").waitFor();
  // 真库里问题同时出现在问题清单和 gaps 面板：两处都在才对
  assert.ok((await page.getByText("Who bought what?").count()) >= 2);

  /* 真证据在卡片上 */
  const ordersGroup = page.locator("div.rounded.border").filter({ hasText: "shopdb · public.orders" });
  await ordersGroup.getByText("✓ join verified").waitFor();
  await ordersGroup.getByText("declared FK").waitFor();
  const customersGroup = page.locator("div.rounded.border").filter({ hasText: "shopdb · public.customers" });
  await customersGroup.getByText("a@x.com · b@y.com").waitFor();

  /* 先点 customers 组：customer 类先建出来，orders 组的关系才锁得到它。
   * 这正是 gaps 面板「先点等采纳的类」的意义——真 adopt() 会拒掉域还没建的
   * 关系（unknown_class），拒得对 */
  await customersGroup.getByRole("button", { name: "Adopt all 2" }).click();
  await page.getByText("Adopted 2 proposals").waitFor();
  await page.waitForFunction(() => !document.body.textContent.includes("shopdb · public.customers"));

  /* 再点 orders 组：真 adopt() 建 order + placed_by，total（坏域）真拒掉 */
  await ordersGroup.getByRole("button", { name: "Adopt all 3" }).click();
  await page.getByText("Adopted 2 proposals").waitFor();
  await ordersGroup.getByText(/does not exist/).waitFor(); // 失败的话来自真 AppError
  await ordersGroup.getByRole("button", { name: "Adopt this table" }).waitFor();

  /* 回库里数行：0012 的门真走过——类、属性建出来了，坏的留 open */
  const count = (sql) => psql(dbName, sql).trim();
  assert.equal(count(`SELECT count(*) FROM entity_types WHERE kb_id='${kb}' AND key IN ('customer','order');`), "2");
  assert.equal(count(`SELECT count(*) FROM relation_types WHERE kb_id='${kb}' AND key='email' AND kind='attribute';`), "1");
  assert.equal(count(`SELECT count(*) FROM relation_types WHERE kb_id='${kb}' AND key='placed_by' AND kind='relation';`), "1");
  assert.equal(count(`SELECT status FROM ontology_proposals WHERE kb_id='${kb}' AND key='total';`), "open");
  assert.equal(count(`SELECT count(*) FROM ontology_proposals WHERE kb_id='${kb}' AND status='adopted';`), "4");
  // 审计台账记了每一次采纳（谁点的）
  assert.equal(count(`SELECT count(*) FROM audit_events WHERE kb_id='${kb}' AND action='ontology_proposal.adopted' AND actor_id='${user}';`), "4");
  // gaps 重算：采纳的 4 个键不再等；total 真拒掉留 open，问题仍点名它
  const report = (await api(`/api/v1/kbs/${kb}/questions/report`, null, cookie)).json;
  assert.equal(report.gaps.length, 1);
  assert.deepEqual(report.gaps[0].missing, []);
  assert.deepEqual(report.gaps[0].pending, ["total"]);
  assert.deepEqual(errors, []);
});