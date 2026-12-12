import test from "node:test";
import assert from "node:assert/strict";
import { applyMetadata, markProbeFailed } from "./intake.mjs";

const pending = (path, extra = {}) => ({
  id: path, path, name: path.split(/[\\/]/).pop(), extension: "png",
  sizeBytes: 0, kind: "image", probeStatus: "Provisional", status: "Idle", ...extra,
});
const meta = (path, kind = "image", extra = {}) => ({
  path, name: path, extension: "png", size_bytes: 42, kind, probe_status: "Recognized", ...extra,
});

test("10,000 dropped files are enriched in linear time", () => {
  const paths = Array.from({ length: 10_000 }, (_, i) => `C:\\Drop\\image_${i}.png`);
  const files = paths.map((p) => pending(p));
  // The backend answers with forward slashes in reverse order: worst case for a scan.
  const results = paths.map((p) => meta(p.replace(/\\/g, "/"))).reverse();
  const start = performance.now();
  const out = applyMetadata(files, results, paths);
  const errored = markProbeFailed(files, paths);
  const elapsed = performance.now() - start;
  assert.equal(out.length, 10_000);
  assert.ok(out.every((f) => f.status === "Ready" && f.sizeBytes === 42));
  assert.ok(errored.every((f) => f.status === "Error"));
  // Today: about 17 s on a desktop. A Map makes it milliseconds; 2 s leaves room for a slow runner.
  assert.ok(elapsed < 2000, `enrichment took ${Math.round(elapsed)} ms`);
});

test("backslashes and forward slashes name the same file", () => {
  const [file] = applyMetadata([pending("C:\\a\\b.png")], [meta("C:/a/b.png", "image", { duration_seconds: 3, sample_rate: 48000, channels: 2 })], ["C:\\a\\b.png"], (p) => `asset://${p}`);
  assert.equal(file.status, "Ready");
  assert.equal(file.probeStatus, "Recognized");
  assert.equal(file.durationSeconds, 3);
  assert.equal(file.sampleRate, 48000);
  assert.equal(file.channels, 2);
  assert.equal(file.thumbnailSrc, "asset://C:\\a\\b.png");
});

test("a probed file without a result is an error; a file that was not probed is untouched", () => {
  const probed = pending("C:\\x.png");
  const other = pending("C:\\y.png");
  const [a, b] = applyMetadata([probed, other], [], ["C:\\x.png"]);
  assert.equal(a.status, "Error");
  assert.equal(b, other, "same object, so React keeps the card");
});

test("an unknown kind is unsupported and has no thumbnail", () => {
  const [file] = applyMetadata([pending("C:\\x.bin")], [meta("C:\\x.bin", "unknown")], ["C:\\x.bin"], () => "url");
  assert.equal(file.status, "Unsupported");
  assert.equal(file.thumbnailSrc, undefined);
});

test("a failed image probe leaves only the readable PNG ready", () => {
  const paths = ["bad.png", "good.png", "unknown.bin"];
  const results = [
    meta(paths[0], "image", { probe_status: "Failed" }),
    meta(paths[1]),
    meta(paths[2], "unknown", { probe_status: "Failed" }),
  ];
  const files = applyMetadata(paths.map(p => pending(p)), results, paths);
  assert.deepEqual(files.map(f => f.status), ["Error", "Ready", "Unsupported"]);
});

test("a failed probe marks only the probed files that are still waiting", () => {
  const files = [pending("C:\\a.png"), pending("C:/b.png"), pending("C:\\c.png", { status: "Ready" }), pending("C:\\d.png")];
  const out = markProbeFailed(files, ["C:\\a.png", "C:\\b.png", "C:\\c.png"]);
  assert.deepEqual(out.map((f) => f.status), ["Error", "Error", "Ready", "Idle"]);
  assert.equal(out[3], files[3]);
});

test("the first result for a path wins, as before", () => {
  const [file] = applyMetadata([pending("C:\\a.png")], [meta("C:\\a.png", "image"), meta("C:/a.png", "unknown")], ["C:\\a.png"]);
  assert.equal(file.status, "Ready");
});
