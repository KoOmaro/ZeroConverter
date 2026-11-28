import test from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import { failureKeys } from "./failureText.mjs";

const en = JSON.parse(fs.readFileSync(new URL("../i18n/locales/en.json", import.meta.url), "utf8"));
const lookup = (key) => key.split(".").reduce((node, part) => node?.[part], en);

// What the engine sends: format!("{:?}") of JobFailureKind and JobStage (core/jobs/types.rs).
const KINDS = ["Io", "Format", "Decode", "Validation", "Internal"];
const STAGES = ["Validate", "Plan", "Execute"];

test("every failure kind and stage the engine sends has a translated text", () => {
  for (const kind of KINDS) {
    for (const stage of STAGES) {
      const keys = failureKeys({ kind, stage, message: "x" });
      for (const key of [keys.advice, keys.kind, keys.stage]) {
        assert.equal(typeof lookup(key), "string", `${kind}/${stage}: ${key} is missing in en.json`);
      }
    }
  }
});

test("an unknown kind or stage falls back to the engine's own words", () => {
  assert.deepEqual(failureKeys({ kind: "Quantum", stage: "Later", message: "x" }), { advice: null, kind: null, stage: null });
  assert.deepEqual(failureKeys(null), { advice: null, kind: null, stage: null });
});
