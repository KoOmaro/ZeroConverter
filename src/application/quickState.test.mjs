import test from "node:test";
import assert from "node:assert/strict";
import { loadQuickState } from "./quickState.mjs";

const job = { name: "a.png", source: "png", target: "jpg", family: "image", large_bytes: null, options: [] };
const later = (value, ms) => new Promise((r) => setTimeout(() => r(value), ms));

test("the window is ready only once the job and the saved values are both in", async () => {
  const saved = { "image:jpg": { quality: 20 } };
  const state = await loadQuickState(Promise.resolve(job), later(saved, 20));
  assert.equal(state.status, "ready");
  assert.equal(state.info, job);
  assert.deepEqual(state.values, saved, "values that arrive after the job are not lost");
});

test("saved values that cannot be read fall back to the engine's defaults", async () => {
  const state = await loadQuickState(later(job, 5), Promise.reject(new Error("store")));
  assert.equal(state.status, "ready");
  assert.deepEqual(state.values, {});
});

test("an @N in the new name fills the longest side", async () => {
  const marked = await loadQuickState(Promise.resolve({ ...job, max_size: 128 }), Promise.resolve({}));
  assert.equal(marked.maxSide, "128");
  const plain = await loadQuickState(Promise.resolve(job), Promise.resolve({}));
  assert.equal(plain.maxSide, "", "no mark: the field starts empty (original size)");
  const older = await loadQuickState(Promise.resolve({ ...job, max_size: null }), Promise.resolve({}));
  assert.equal(older.maxSide, "");
});

test("a job that is no longer waiting is gone", async () => {
  assert.equal((await loadQuickState(Promise.resolve(null), Promise.resolve({}))).status, "gone");
  assert.equal((await loadQuickState(Promise.reject(new Error("ipc")), Promise.resolve({}))).status, "gone");
});
