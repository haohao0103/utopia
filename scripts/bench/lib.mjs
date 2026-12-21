//! 两个映射测量台共用的地基：`mappings.mjs` 量提议，`ask.mjs` 量答案。
//!
//! **判等必须是同一份。** 两边都在做「跑一条 SQL，跟 gold 的结果比数」，
//! 各写一份 `same()` 迟早漂移，而一旦漂移，「提议对了几条」与「答案对了几条」
//! 就不是同一把尺子量出来的，放在一起比较就没有意义。

import { execFileSync } from "node:child_process";

export const BASE = process.env.BENCH_BASE || "http://127.0.0.1:8322";
export const EMAIL = process.env.BENCH_EMAIL || "bench@test.local";
export const PASSWORD = process.env.BENCH_PASSWORD || "benchbench123";
const MYSQL = process.env.BENCH_MYSQL ||
  "mysql --no-defaults --host=127.0.0.1 --port=2881 --user=utopia";
const MYSQL_PASSWORD = process.env.BENCH_MYSQL_PASSWORD ??
  process.env.BENCH_DB_PASSWORD ??
  (process.env.BENCH_MYSQL ? undefined : "utopia");
/// `onDb()` 未显式给库时使用。测量台应通过 BENCH_APP_DB 指向本轮服务端使用的库；
/// 默认与 docker-compose 的本地 OceanBase 服务一致。
export const APP_DB = process.env.BENCH_APP_DB || process.env.BENCH_DB || "utopia";

export function parseArgs(argv) {
  return Object.fromEntries(
    argv.slice(2).reduce((acc, cur, i, arr) => {
      if (cur.startsWith("--")) acc.push([cur.slice(2), arr[i + 1]?.startsWith("--") ? true : (arr[i + 1] ?? true)]);
      return acc;
    }, []),
  );
}

let cookie = "";
export async function api(method, url, body) {
  const init = { method, headers: {} };
  if (cookie) init.headers.cookie = cookie;
  if (body !== undefined) { init.headers["content-type"] = "application/json"; init.body = JSON.stringify(body); }
  const r = await fetch(BASE + url, init);
  for (const c of r.headers.getSetCookie?.() ?? []) cookie = c.split(";")[0];
  const text = await r.text();
  if (!r.ok) throw new Error(`${method} ${url} -> ${r.status} ${text.slice(0, 200)}`);
  return text ? JSON.parse(text) : null;
}
export const cookieHeader = () => cookie;

/// 登录；账号不在就按首用户注册（新库上测量台该能从头跑起来，
/// 而首个注册的人建 org 与 workspace 并且是 admin——注册数据源要 admin）
export async function login() {
  try {
    await api("POST", "/api/v1/auth/login", { email: EMAIL, password: PASSWORD });
  } catch {
    await api("POST", "/api/v1/auth/register", {
      email: EMAIL, password: PASSWORD, display_name: "bench", org_name: "bench",
    });
  }
}

function run(db, sql, timeoutMs = 0) {
  const args = [
    "--batch", "--skip-column-names", "--default-character-set=utf8mb4",
    "--connect-timeout=5",
  ];
  if (db) args.push(db);
  const env = { ...process.env };
  if (MYSQL_PASSWORD !== undefined) env.MYSQL_PWD = MYSQL_PASSWORD;
  const prefix = "SET SESSION time_zone='+00:00';" +
    "SET SESSION lock_wait_timeout=5;" +
    "SET NAMES utf8mb4 COLLATE utf8mb4_0900_as_cs;" +
    "SET SESSION group_concat_max_len=67108864;" +
    "SET SESSION autocommit=1;" +
    (timeoutMs ? `SET SESSION max_execution_time=${Number(timeoutMs)};` : "");
  // SQL 走 stdin：不受命令行长度限制，也不需要把用户/语料内容拼进 shell 参数。
  // stderr 收进异常里，不直接漏到终端：跑不通的 SQL 是 `value()` 的正常返回值
  // （broken 那一栏），不该在报告里刷一屏 ERROR。
  return execFileSync("/bin/sh", ["-c", `${MYSQL} "$@"`, "sh", ...args], {
    encoding: "utf8", maxBuffer: 64 << 20, input: prefix + sql, env,
    stdio: ["pipe", "pipe", "pipe"],
  });
}

// mysql batch 模式会转义字段里的 tab、换行和反斜杠，因此真实换行只分隔数据行。
// 必须先按行/列切分，再反转义；否则文本中的换行仍会破坏后续解析。
function decodeField(field) {
  if (field === "NULL") return null;
  const escapes = { "0": "\0", b: "\b", n: "\n", r: "\r", t: "\t", Z: "\x1a", "\\": "\\" };
  return field.replace(/\\(.)/gs, (all, c) => Object.hasOwn(escapes, c) ? escapes[c] : all);
}

/// 返回全部数据行；每列是已反转义的字符串，SQL NULL 为 null。
export function queryRows(db, sql, timeoutMs = 0) {
  const out = run(db, sql, timeoutMs);
  if (out === "") return [];
  const lines = out.endsWith("\n") ? out.slice(0, -1).split("\n") : out.split("\n");
  return lines.map((line) => line.endsWith("\r") ? line.slice(0, -1) : line)
    .map((line) => line.split("\t").map(decodeField));
}

/// 第一行第一列；无行或 SQL NULL 都返回 null。需要区分时使用 queryRows()。
export function onDb(db, sql, timeoutMs = 0) {
  return queryRows(db, sql, timeoutMs)[0]?.[0] ?? null;
}

export const appRows = (sql) => queryRows(APP_DB, sql);
export const appValue = (sql) => onDb(APP_DB, sql);
export const num = (sql) => Number(appValue(sql) ?? 0);

/// SQL 字符串字面量。MySQL 默认把反斜杠当转义符，不能只替换单引号。
export const sqlString = (value) =>
  `'${String(value).replace(/\\/g, "\\\\").replace(/'/g, "''")}'`;
export const uuidSql = (id) => `UUID_TO_BIN(${sqlString(id)})`;

// Number("") 是 0，会让没有数的字段命中零值真值。NULL、空字符串和纯空白都先排除，
// 真实的 0 照常读取。
const numericField = (field) => field == null || field.trim() === "" ? undefined : Number(field);

/// 一条 SQL 第一行里的所有数字。
///
/// **模型不写单列查询。** 问「平均行金额」，它跑的是
/// `SELECT COUNT(*), AVG(l_extendedprice), MIN(...), MAX(...)`——一次把上下文
/// 都查出来。只看第一列就拿到 60000（行数），把一条完全正确的查询判成错的；
/// 头一轮基线上五道题栽在这里，全被记成「数对了但 SQL 不对」。
export function firstRow(db, sql) {
  try {
    const first = queryRows(db, sql, 20000)[0];
    if (first === undefined) return { empty: true };
    const ns = first.map(numericField).filter((n) => Number.isFinite(n));
    return { ns };
  } catch (e) {
    return { error: String(e.stderr || e.message).split("\n").filter((l) => l.trim())[0]?.slice(0, 120) };
  }
}

/// 一条 SQL 跑出来的第一个值。口径的定义是单值的，用这个；
/// 判模型跑过的 SQL 用 [`firstRow`]。
export function value(db, sql) {
  try {
    const first = queryRows(db, sql, 20000)[0];
    if (first === undefined) return { empty: true };
    const n = numericField(first[0]);
    return n === undefined ? { empty: true } : { n };
  } catch (e) {
    return { error: String(e.stderr || e.message).split("\n").filter((l) => l.trim())[0]?.slice(0, 120) };
  }
}

/// 两个数是不是同一个口径算出来的。
///
/// **容差要松到吃得下小数舍入，紧到分得开两个口径**——tpch 里 charge 与
/// order_total 是同一个业务量的两条算法，差在分位上，判成同一条是对的；
/// 而 disc_revenue 与 discount_given 差着一个数量级。
export const same = (a, b) => {
  if (!Number.isFinite(a) || !Number.isFinite(b)) return false;
  if (a === b) return true;
  return Math.abs(a - b) <= 1e-6 * Math.max(Math.abs(a), Math.abs(b), 1);
};

/// 人读答案时的同一个数。**比 `same` 松两个量级**：模型说「约 8.63 亿」
/// 与 862793473.48 是同一个答案，而把它判成错的话，量的就不是问数准不准，
/// 是模型肯不肯把小数点后八位抄全。
export const roughly = (a, b) => {
  if (!Number.isFinite(a) || !Number.isFinite(b)) return false;
  if (same(a, b)) return true;
  return Math.abs(a - b) <= 5e-3 * Math.max(Math.abs(a), Math.abs(b), 1);
};

export const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
export const log = (...a) => console.error(new Date().toISOString().slice(11, 19), ...a);

export async function until(fn, everyMs, stallMs) {
  let deadline = Date.now() + stallMs, last = null;
  for (;;) {
    const r = await fn();
    if (r === true) return;
    if (typeof r === "number" && r !== last) { last = r; deadline = Date.now() + stallMs; }
    if (Date.now() > deadline) throw new Error(`等超时：${Math.round(stallMs / 60000)} 分钟没有任何进展`);
    await sleep(everyMs);
  }
}

/// 一轮问答，按人在界面里问的方式走 chat 接口。SSE 帧是 `event: X\ndata: {...}\n\n`。
/// ask.mjs 里有一份同样的；competency.mjs 也要，所以搬到这里
export async function askChat(kb, message) {
  const res = await fetch(`${BASE}/api/v1/kbs/${kb}/chat`, {
    method: "POST",
    headers: { "content-type": "application/json", cookie: cookieHeader() },
    body: JSON.stringify({ message }),
  });
  if (!res.ok) throw new Error(`chat -> ${res.status} ${(await res.text()).slice(0, 200)}`);
  const reader = res.body.getReader();
  const dec = new TextDecoder();
  let buf = "", text = "", conversation = null, error = null;
  const steps = [];
  for (;;) {
    const { done, value: chunk } = await reader.read();
    if (done) break;
    buf += dec.decode(chunk, { stream: true });
    let i;
    while ((i = buf.indexOf("\n\n")) >= 0) {
      const frame = buf.slice(0, i);
      buf = buf.slice(i + 2);
      const ev = /^event: ?(.*)$/m.exec(frame)?.[1];
      const data = frame.split("\n").filter((l) => l.startsWith("data:")).map((l) => l.slice(5).replace(/^ /, "")).join("\n");
      try {
        if (ev === "conversation") conversation = JSON.parse(data).id;
        else if (ev === "delta") text += JSON.parse(data).text ?? "";
        else if (ev === "step") steps.push(JSON.parse(data));
        else if (ev === "error") error = data;
      } catch {
        /* 半帧或非 JSON：下一帧再说 */
      }
    }
  }
  return { conversation, text, steps, error };
}

/// 服务端日志里的用量按调用的种类归并（`llm usage … call=<系统消息的头一句>`）。
/// 返回 [{ call, calls, prompt, completion }]，按总量从大到小
export function usageByCall(logText) {
  const by = new Map();
  // eslint-disable-next-line no-control-regex
  const text = logText.replace(/\x1b\[[0-9;]*m/g, "");
  for (const m of text.matchAll(/llm usage .*?prompt=(\d+) completion=(\d+)(?:.*?call=(\S+))?/g)) {
    const call = m[3] ?? "(unlabelled)";
    const a = by.get(call) ?? { call, calls: 0, prompt: 0, completion: 0 };
    a.calls += 1; a.prompt += Number(m[1]); a.completion += Number(m[2]);
    by.set(call, a);
  }
  return [...by.values()].sort((a, b) => b.prompt + b.completion - (a.prompt + a.completion));
}