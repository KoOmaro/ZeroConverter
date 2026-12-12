import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { optionSpecsFor, quickRequest, withValue } from "./outputOptions.mjs";
import { loadQuickState, saveQuickChoices } from "./quickState.mjs";

const job = { name: "a.png", source: "png", target: "jpg", family: "image", large_bytes: null, options: [] };
const later = (value, ms) => new Promise((r) => setTimeout(() => r(value), ms));

test("only confirmed + choices survive a restart, scoped to source family and target", async () => {
  const capabilities = JSON.parse(readFileSync(new URL("./fixtures/capabilities.json", import.meta.url), "utf8"));
  const main = { "image:jpg": { quality: 20, overwrite: true, confirm_large: true } };
  const jpg = { ...job, options: optionSpecsFor(capabilities, "image", "jpg") };
  const quality = jpg.options.find((spec) => spec.key === "quality");
  const disk = {};
  const read = async (key) => disk[key] && JSON.parse(disk[key]);
  const write = async (key, value) => { disk[key] = JSON.stringify(value); };
  const open = (info) => loadQuickState(Promise.resolve(info), Promise.resolve(main), read);
  const first = await open(jpg);
  assert.equal(first.values["image:jpg"].quality, 20);
  assert.equal(first.maxSide, "");
  const edited = withValue(first.values, quality, "image", "jpg", 70);
  const confirmed = quickRequest(jpg, edited, "500").options;
  assert.deepEqual(confirmed, { quality: 70, resize_mode: "fit_box", resize_width: 500, resize_height: 500 });
  await saveQuickChoices(jpg, confirmed, write);
  assert.deepEqual(Object.values(disk), [JSON.stringify(confirmed)]);

  const reopened = await open({ ...jpg, source: "tiff" });
  assert.equal(reopened.values["image:jpg"].quality, 70);
  assert.equal(reopened.maxSide, "500");
  assert.deepEqual(quickRequest(jpg, reopened.values, reopened.maxSide).options, confirmed);
  const marked = await open({ ...jpg, max_size: 256 });
  assert.equal(marked.maxSide, "256");
  assert.deepEqual(quickRequest(jpg, marked.values, marked.maxSide).options,
    { ...confirmed, resize_width: 256, resize_height: 256 });
  // Cancel the marked job without confirming.
  assert.equal((await open(jpg)).maxSide, "500");
  const webp = { ...job, target: "webp", options: optionSpecsFor(capabilities, "image", "webp") };
  assert.equal((await open(webp)).maxSide, "");
  const large = { ...jpg, large_bytes: 150_000_000 };
  const plain = await open(large); // Plain JPG opens a dialog only for large files.
  assert.equal(plain.maxSide, "");
  assert.equal(plain.values["image:jpg"].quality, 20);
  await saveQuickChoices(large, quickRequest(large, plain.values, "").options, write);
  assert.deepEqual(Object.values(disk), [JSON.stringify(confirmed)]);
  assert.deepEqual(main, { "image:jpg": { quality: 20, overwrite: true, confirm_large: true } });

  // Original must stick even if the main window now has a compatible resize.
  main.image = { resize_mode: "fit_box", resize_width: 320, resize_height: 320 };
  await saveQuickChoices(jpg, quickRequest(jpg, reopened.values, "").options, write);
  assert.equal((await open(jpg)).maxSide, "");
  assert.equal((await open(webp)).maxSide, "320");

  const stale = await loadQuickState(Promise.resolve(jpg), Promise.resolve(main), async () => ({
    quality: 101, resize_mode: "fit_box", resize_width: 20000, resize_height: 20000,
  }));
  assert.equal(stale.values["image:jpg"].quality, 20);
  assert.equal(stale.maxSide, "");

  const mp3 = (family) => ({ ...job, family, target: "mp3", options: optionSpecsFor(capabilities, family, "mp3") });
  await saveQuickChoices(mp3("audio"), { bitrate_kbps: 128 }, write);
  assert.equal((await open(mp3("audio"))).values["audio:mp3"].bitrate_kbps, 128);
  assert.equal((await open(mp3("video"))).values["video:mp3"], undefined);
});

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
