import test from "node:test";
import assert from "node:assert/strict";
import { createSubmitGuard, ffmpegNeed, submittedIds, submittedRemainder } from "./submission.mjs";

function deferred() {
  let resolve;
  const promise = new Promise((r) => { resolve = r; });
  return { promise, resolve };
}

/** The store's submit, reduced to its shape: guard, a first await, then the gateway call. */
function makeSubmit(guard, gatewayCalls, firstAwait) {
  return async () => {
    if (!guard.enter()) return;
    try {
      await firstAwait.promise; // the large-file question or the FFmpeg card
      gatewayCalls.push("submit_batch");
    } finally {
      guard.leave();
    }
  };
}

test("a double click on Convert submits the batch once", async () => {
  const guard = createSubmitGuard();
  const calls = [];
  const question = deferred();
  const submit = makeSubmit(guard, calls, question);
  const first = submit();
  const second = submit(); // the second click lands while the first waits
  assert.equal(guard.isBusy(), true);
  question.resolve(true);
  await Promise.all([first, second]);
  assert.deepEqual(calls, ["submit_batch"]);
  assert.equal(guard.isBusy(), false);
});

test("the guard opens again after a submission ends, even one that failed", async () => {
  const guard = createSubmitGuard();
  assert.equal(guard.enter(), true);
  guard.leave();
  assert.equal(guard.enter(), true, "a later Convert works");
  guard.leave();
  const failing = async () => {
    if (!guard.enter()) return "blocked";
    try {
      throw new Error("ipc");
    } finally {
      guard.leave();
    }
  };
  await assert.rejects(failing());
  assert.equal(guard.isBusy(), false);
});

const file = (id, status = "Ready") => ({ id, status });

test("only the files that were pending at Convert leave the list", () => {
  const atSubmit = [file("a"), file("b"), file("bad", "Unsupported"), file("err", "Error")];
  const submitted = new Set(atSubmit.map((f) => f.id));
  // A file was dropped while the FFmpeg card was open.
  const now = [...atSubmit, file("late", "Idle")];
  assert.deepEqual(submittedRemainder(now, submitted).map((f) => f.id), ["late"]);
});

// Shaped like get_app_capabilities with the engine's per-format `needs_ffmpeg`.
const d = (id, needs) => ({ id, canonical_extension: id, aliases: [], can_read: true, can_write: true, options: [], ...(needs === undefined ? {} : { needs_ffmpeg: needs }) });
const capabilities = {
  families: [
    { family: "image", descriptors: [d("png", false)], routes: [] },
    { family: "audio", descriptors: [d("mp3", false), d("m4a", true), d("aac", true)], routes: [] },
    { family: "video", descriptors: [d("mp4", true), d("mp3", true)], routes: [] },
  ],
};

test("WAV to M4A asks for FFmpeg, and names the format, not video", () => {
  // Before: only a video file in the batch asked, so this job failed with FFMPEG_MISSING.
  assert.deepEqual(ffmpegNeed(capabilities, [{ family: "audio", target: "m4a" }]), { video: false, format: "m4a" });
});

test("a batch whose targets need no FFmpeg asks nothing", () => {
  assert.equal(ffmpegNeed(capabilities, [{ family: "audio", target: "mp3" }, { family: "image", target: "png" }]), null);
  assert.equal(ffmpegNeed(capabilities, []), null);
});

test("a video file keeps the video wording", () => {
  assert.deepEqual(
    ffmpegNeed(capabilities, [{ family: "audio", target: "aac" }, { family: "video", target: "mp3" }]),
    { video: true, format: "mp3" },
  );
});

test("an engine that does not say yet: video needs FFmpeg, as before", () => {
  const older = { families: [
    { family: "audio", descriptors: [d("m4a")], routes: [] },
    { family: "video", descriptors: [d("mp4")], routes: [] },
  ] };
  assert.equal(ffmpegNeed(older, [{ family: "audio", target: "m4a" }]), null);
  assert.deepEqual(ffmpegNeed(older, [{ family: "video", target: "mp4" }]), { video: true, format: "mp4" });
});

test("with nothing added meanwhile the list ends empty, as before", () => {
  const atSubmit = [file("a"), file("bad", "Unsupported")];
  assert.deepEqual(submittedRemainder(atSubmit, new Set(["a", "bad"])), []);
});

test("files still being read when Convert is pressed stay for the next Convert", () => {
  // 50 of 100 dropped files were read; the rest were still being probed.
  const atSubmit = [file("a"), file("reading", "Idle"), file("bad", "Unsupported"), file("err", "Error"), file("late-ready", "Idle")];
  const converted = [atSubmit[0]];
  const ids = submittedIds(atSubmit, converted);
  // Meanwhile one probe finished: the file is Ready but was not converted.
  const now = atSubmit.map((f) => (f.id === "late-ready" ? file("late-ready") : f));
  assert.deepEqual(submittedRemainder(now, ids).map((f) => f.id), ["reading", "late-ready"]);
});
