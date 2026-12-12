import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { runInNewContext } from "node:vm";
import ts from "typescript";
import * as thumbnailCache from "./thumbnailCache.mjs";

// Exercise the window code without starting a webview or calling desktop APIs.
function loadWindowModule(file, imports, globals = {}) {
  const source = readFileSync(new URL(file, import.meta.url), "utf8");
  const { outputText } = ts.transpileModule(source, {
    compilerOptions: { module: ts.ModuleKind.CommonJS, target: ts.ScriptTarget.ES2020 },
  });
  const exports = {};
  runInNewContext(outputText, { exports, require: name => imports[name], ...globals });
  return exports;
}

test("switching photos hides the previous preview immediately, even when the next read fails", async () => {
  let state, effect, start;
  const { useThumbnail, requestThumbnail } = loadWindowModule("./thumbnailService.ts", {
    react: {
      useState(initial) {
        state ??= typeof initial === "function" ? initial() : initial;
        return [state, value => { state = value; }];
      },
      useEffect(fn) { effect = fn; },
    },
    "./thumbnailCache.mjs": thumbnailCache,
    "../platform/tauri/thumbnailGateway": { thumbnailGateway: {
      async getOrCreateThumbnailAsset(path) {
        if (path === "b.png") throw Error("too large");
        return { asset_url: "asset://a" };
      },
    } },
  }, { setTimeout(fn) { start = fn; } });
  await requestThumbnail("a.png");
  assert.equal(useThumbnail("a.png"), "asset://a");
  effect();
  const pending = useThumbnail("b.png");
  effect();
  start();
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(pending, undefined);
  assert.equal(useThumbnail("b.png"), null);
});
