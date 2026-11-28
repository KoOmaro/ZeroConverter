import test from "node:test";
import assert from "node:assert/strict";
import { createLatestOnly } from "./latestOnly.mjs";

function deferred() {
  let resolve;
  const promise = new Promise((r) => { resolve = r; });
  return { promise, resolve };
}

/** The store's pattern: ask, then apply only if no newer question was asked. */
async function ask(latest, answer, applied) {
  const token = latest.begin();
  const value = await answer;
  if (latest.isCurrent(token)) applied.push(value);
}

test("an older answer that arrives last is dropped", async () => {
  const latest = createLatestOnly();
  const applied = [];
  const older = deferred();
  const newer = deferred();
  const a = ask(latest, older.promise, applied);
  const b = ask(latest, newer.promise, applied);
  newer.resolve("snapshot after the jobs finished");
  await b;
  older.resolve("snapshot from before");
  await a;
  assert.deepEqual(applied, ["snapshot after the jobs finished"]);
});

test("answers in order are all applied", async () => {
  const latest = createLatestOnly();
  const applied = [];
  await ask(latest, Promise.resolve(1), applied);
  await ask(latest, Promise.resolve(2), applied);
  assert.deepEqual(applied, [1, 2]);
});

test("cancel drops the answer in flight", async () => {
  const latest = createLatestOnly();
  const applied = [];
  const pending = deferred();
  const a = ask(latest, pending.promise, applied);
  latest.cancel();
  pending.resolve("stale");
  await a;
  assert.deepEqual(applied, []);
});
