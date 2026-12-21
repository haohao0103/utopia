import assert from "node:assert/strict";
import childProcess from "node:child_process";
import { syncBuiltinESMExports } from "node:module";
import test from "node:test";
import { firstRow, value, queryRows, same, roughly } from "./lib.mjs";

// Stub only mysql's stdout: the production command wrapper, parsers and comparison
// functions still run, without needing a database for these boundary cases.
function stdout(t, text) {
  t.mock.method(childProcess, "execFileSync", () => text);
  syncBuiltinESMExports();
  t.after(() => {
    t.mock.restoreAll();
    syncBuiltinESMExports();
  });
}

for (const [label, output] of [
  ["trailing NULL", "7\tNULL\n"],
  ["trailing empty string", "7\t\n"],
  ["leading NULL", "NULL\t7\n"],
  ["leading empty string", "\t7\n"],
  ["interior empty field", "7\t\t9\n"],
  ["whitespace-only field", "7\t \t \n"],
]) {
  test(`firstRow does not let ${label} match a zero answer`, (t) => {
    stdout(t, output);
    const ns = firstRow("fixture", "SELECT fixture").ns;
    assert.deepEqual(ns, label === "interior empty field" ? [7, 9] : [7]);
    // ask.mjs searches every returned number using roughly; mapping scores use same.
    assert.equal(ns.some((n) => roughly(n, 0)), false);
    assert.equal(ns.some((n) => same(n, 0)), false);
  });
}

test("firstRow keeps real zero, negatives, decimals and numbers in later columns", (t) => {
  stdout(t, "context\t0\t-7\t0.25\t-2.5\tInfinity\tNaN\n999\n");
  const { ns } = firstRow("fixture", "SELECT fixture");
  assert.deepEqual(ns, [0, -7, 0.25, -2.5]);
  assert.equal(ns.some((n) => roughly(n, 0)), true);
});

test("a first row of empty fields contains no numbers", (t) => {
  stdout(t, "\t \n");
  assert.deepEqual(firstRow("fixture", "SELECT fixture"), { ns: [] });
});

for (const output of ["", "NULL\n"]) {
  test(`no rows or a single NULL value stays empty (${JSON.stringify(output)})`, (t) => {
    stdout(t, output);
    const first = firstRow("fixture", "SELECT fixture");
    if (output === "") assert.deepEqual(first, { empty: true });
    else assert.deepEqual(first, { ns: [] });
    assert.deepEqual(value("fixture", "SELECT fixture"), { empty: true });
  });
}

for (const [label, output] of [
  ["NULL", "NULL\t7\n"],
  ["empty", "\t7\n"],
  ["whitespace-only", " \t7\n"],
]) {
  test(`value keeps a ${label} first column empty instead of selecting a later number`, (t) => {
    stdout(t, output);
    const got = value("fixture", "SELECT fixture");
    assert.deepEqual(got, { empty: true });
    assert.equal(same(got.n, 0), false);
    assert.equal(roughly(got.n, 0), false);
  });
}

for (const n of [0, -7, 0.25]) {
  test(`value preserves a numeric first column (${n})`, (t) => {
    stdout(t, `${n}\t999\n`);
    assert.deepEqual(value("fixture", "SELECT fixture"), { n });
  });
}

test("a nonnumeric first column does not become a later numeric value", (t) => {
  stdout(t, "text\t0\n");
  assert.ok(Number.isNaN(value("fixture", "SELECT fixture").n));
});

test("batch escaping is decoded after rows and columns are split", (t) => {
  stdout(t, "a\\tb\\nc\\\\d\tNULL\n");
  assert.deepEqual(queryRows("fixture", "SELECT fixture"), [["a\tb\nc\\d", null]]);
});

test("SQL errors retain their diagnostic instead of supplying a number", (t) => {
  stdout(t, "");
  childProcess.execFileSync.mock.mockImplementation(() => {
    throw Object.assign(new Error("command failed"), { stderr: "ERROR 1064 (42000): bad SQL\n" });
  });
  assert.deepEqual(firstRow("fixture", "SELECT fixture"), { error: "ERROR 1064 (42000): bad SQL" });
  assert.deepEqual(value("fixture", "SELECT fixture"), { error: "ERROR 1064 (42000): bad SQL" });
});