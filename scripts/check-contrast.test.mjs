import test from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { spawnSync } from "node:child_process";
import { fileURLToPath } from "node:url";
import { AA, contrast, report, themes } from "./check-contrast.mjs";

const css = fs.readFileSync(new URL("../src/index.css", import.meta.url), "utf8");

test("the contrast formula matches WCAG's reference values", () => {
  assert.equal(contrast("0 0% 0%", "0 0% 100%").toFixed(1), "21.0");
  assert.equal(contrast("0 0% 50%", "0 0% 50%"), 1);
});

test("every theme is found, and the others inherit Graphite Steel", () => {
  const all = themes(css);
  assert.deepEqual(Object.keys(all).sort(), ["dark", "desert-dusk", "light", "matcha-atelier", "twilight"]);
  for (const vars of Object.values(all)) assert.ok(vars["text-tertiary"] && vars["bg-app"]);
});

test("readable text reaches 4.5:1 on every background, in every theme", () => {
  const bad = report(css).filter((r) => r.ratio < AA);
  assert.deepEqual(
    bad.map((r) => `${r.theme} ${r.text} on ${r.bg}: ${r.ratio.toFixed(2)}:1`),
    [],
  );
});

test("tertiary text stays quieter than secondary text", () => {
  for (const [theme, vars] of Object.entries(themes(css))) {
    const onApp = (token) => contrast(vars[token], vars["bg-app"]);
    assert.ok(onApp("text-tertiary") < onApp("text-secondary"), theme);
  }
});

// Reached through a symlink (a junction or a subst drive on Windows), the
// script must still run, not exit 0 without checking anything.
test("the check runs when the script is reached through a symlinked folder", () => {
  const here = path.dirname(fileURLToPath(import.meta.url));
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), "zc-contrast-link-"));
  const link = path.join(tmp, "scripts");
  fs.symlinkSync(here, link, process.platform === "win32" ? "junction" : "dir");
  const run = spawnSync(process.execPath, [path.join(link, "check-contrast.mjs"), "--all"], { encoding: "utf8" });
  fs.rmSync(tmp, { recursive: true, force: true });
  assert.equal(run.status, 0, run.stderr);
  assert.match(run.stdout, /text-primary/, "nothing was checked");
});
