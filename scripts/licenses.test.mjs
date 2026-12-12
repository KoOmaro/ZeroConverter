import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import test from "node:test";
import { spawnSync } from "node:child_process";
import { fileURLToPath } from "node:url";
import { npmPackages, extraNoticeFiles, extraNotices, noTextBody, repoNotices, reviewedNoText, texts, unreviewedNoText } from "./licenses.mjs";

function fakeCrate(files) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "zc-lic-"));
  for (const [name, body] of Object.entries(files)) {
    fs.mkdirSync(path.dirname(path.join(dir, name)), { recursive: true });
    fs.writeFileSync(path.join(dir, name), body);
  }
  return dir;
}

test("runtime inventory reports missing required packages and includes installed optional ones", (t) => {
  const dir = fakeCrate({
    "package.json": JSON.stringify({ dependencies: { direct: "*", missing: "*" }, optionalDependencies: { extra: "*" } }),
    "node_modules/direct/package.json": JSON.stringify({ name: "direct", dependencies: { nested: "*" }, optionalDependencies: { absent: "*" } }),
    "node_modules/extra/package.json": JSON.stringify({ name: "extra" }),
  });
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
  const errors = [];
  const packages = npmPackages(errors, dir);
  assert.equal(errors.length, 2);
  assert.match(errors.join(" "), /\bnested\b/);
  assert.match(errors.join(" "), /\bmissing\b/);
  assert.deepEqual(packages.map((p) => p.name).sort(), ["direct", "extra"]);
});

test("libwebp-sys is listed with its bundled notice and patent grant", () => {
  assert.deepEqual(extraNotices["libwebp-sys"]["0.14.4"], ["vendor/COPYING", "vendor/PATENTS"]);
});

test("a notice below the crate root is included in the texts", () => {
  const dir = fakeCrate({ "vendor/COPYING": "Redistribution and use in source and binary forms", "vendor/PATENTS": "Additional IP Rights Grant" });
  const { files, errors } = extraNoticeFiles({ name: "libwebp-sys", version: "0.14.4" }, dir);
  assert.deepEqual(errors, []);
  const out = texts(dir, files);
  assert.equal(out.length, 2);
  assert.ok(out.some((t) => t.includes("Redistribution and use")));
});

test("a missing listed file is an error", () => {
  const dir = fakeCrate({ "vendor/COPYING": "x" });
  const { errors } = extraNoticeFiles({ name: "libwebp-sys", version: "0.14.4" }, dir);
  assert.equal(errors.length, 1);
  assert.match(errors[0], /vendor\/PATENTS is missing/);
});

test("a different version asks for a re-check", () => {
  const { errors } = extraNoticeFiles({ name: "libwebp-sys", version: "0.14.5" }, os.tmpdir());
  assert.equal(errors.length, 1);
  assert.match(errors[0], /re-check bundled notices for libwebp-sys/);
});

test("an unlisted crate has nothing to add", () => {
  assert.deepEqual(extraNoticeFiles({ name: "serde", version: "1.0.0" }, os.tmpdir()), { files: [], errors: [] });
});

test("a package without text fails unless reviewed", () => {
  const pk = (name, kind, t, version = "0.10.1") => ({ name, version, kind, license: "MIT", texts: t });
  const list = [pk("a-new-crate", "Rust crate", []), pk("phf", "Rust crate", []), pk("has-text", "Rust crate", ["MIT text"]), pk("phf", "npm package", [])];
  const bad = unreviewedNoText(list, reviewedNoText);
  assert.deepEqual(bad.map((p) => `${p.kind}:${p.name}`), ["Rust crate:a-new-crate", "npm package:phf"]);
});

test("a reviewed crate is reviewed for its version only", () => {
  // A new version may bundle other code or change its license: a person looks again.
  const pk = (version) => ({ name: "phf", version, kind: "Rust crate", license: "MIT", texts: [] });
  assert.deepEqual(unreviewedNoText([pk("0.10.1")], reviewedNoText), []);
  assert.deepEqual(unreviewedNoText([pk("0.12.0")], reviewedNoText).map((p) => p.version), ["0.12.0"]);
  assert.ok(Object.keys(reviewedNoText).every((key) => /^[^@]+@\d+\.\d+\.\d+/.test(key)), "keys are name@version");
});

test("an MPL-2.0 package without its own text points at the shipped MPL-2.0.txt", () => {
  const body = noTextBody({ name: "symphonia", version: "0.5.5", license: "MPL-2.0" });
  assert.match(body, /licenses[\/]MPL-2\.0\.txt/);
  assert.ok(fs.existsSync(new URL("../licenses/MPL-2.0.txt", import.meta.url)));
  assert.doesNotMatch(noTextBody({ name: "phf", version: "0.10.1", license: "MIT" }), /MPL/);
});

// Reached through a symlink (a junction or a subst drive on Windows), the
// script must still run its check, not exit 0 without checking.
test("--check runs when the script is reached through a symlinked folder", () => {
  const here = path.dirname(fileURLToPath(import.meta.url));
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), "zc-lic-link-"));
  const link = path.join(tmp, "scripts");
  fs.symlinkSync(here, link, process.platform === "win32" ? "junction" : "dir");
  // An empty folder as the checkout: a check that runs cannot pass there.
  const run = spawnSync(process.execPath, [path.join(link, "licenses.mjs"), "--check"], { cwd: tmp, encoding: "utf8" });
  fs.rmSync(tmp, { recursive: true, force: true });
  assert.notEqual(run.status, 0, `exited ${run.status} without checking: ${run.stdout}${run.stderr}`);
});

// vorbis_rs publishes no license file; its BSD-3-Clause notice (with the
// copyright line the license requires us to reproduce) is kept in licenses/.
test("vorbis_rs carries its upstream BSD-3-Clause notice from the repository", () => {
  const root = fileURLToPath(new URL("..", import.meta.url));
  const { files, errors } = extraNoticeFiles({ name: "vorbis_rs", version: "0.5.6" }, root, repoNotices);
  assert.deepEqual(errors, []);
  // texts() of the crate's own folder (empty here) plus the repository copy.
  const [body] = texts(fakeCrate({}), files);
  assert.match(body, /^Copyright 2022 Alejandro Gonz/);
  assert.match(body, /Redistribution and use in source and binary forms/);
  assert.equal(reviewedNoText["vorbis_rs@0.5.6"], undefined, "no longer reviewed as text-less");
});
