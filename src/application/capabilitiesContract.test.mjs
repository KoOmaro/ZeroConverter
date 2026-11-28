// The UI's side of get_app_capabilities, checked on the engine's real output.
// fixtures/capabilities.json is written by the Rust test
// `capabilities_fixture_matches_the_engine` (src-tauri/src/api/bridge.rs), which
// fails when the engine changes and the fixture was not regenerated. These tests
// then fail when the engine declares something the panel, the `+` window or the
// request builder cannot handle.
import test from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import { availableOutputFormats, findFormatByExtension } from "./formatCatalog.mjs";
import { isAllowed, isVisible, optionSpecsFor, requestOptions } from "./outputOptions.mjs";

const read = (rel) => JSON.parse(fs.readFileSync(new URL(rel, import.meta.url), "utf8"));
const capabilities = read("./fixtures/capabilities.json");
const en = read("../i18n/locales/en.json");

/** The controls `components/options/OptionFields.tsx` can draw. */
const DRAWABLE = new Set(["slider", "number", "choice", "toggle"]);

const writable = [];
for (const family of capabilities.families) {
  for (const d of family.descriptors) if (d.can_write) writable.push({ family: family.family, d });
}

test("the fixture has the three families and writable formats with options", () => {
  assert.deepEqual(capabilities.families.map((f) => f.family), ["image", "audio", "video"]);
  assert.ok(writable.length > 0);
  assert.ok(writable.some(({ d }) => d.options.length > 0));
});

test("every descriptor has the fields the UI reads, and ids are unique per family", () => {
  for (const family of capabilities.families) {
    const ids = new Set();
    for (const d of family.descriptors) {
      assert.equal(typeof d.id, "string");
      assert.equal(typeof d.canonical_extension, "string");
      assert.ok(Array.isArray(d.aliases));
      assert.equal(typeof d.can_read, "boolean");
      assert.equal(typeof d.can_write, "boolean");
      assert.ok(Array.isArray(d.options), `${family.family}/${d.id} has an options list`);
      if (!d.can_write) assert.deepEqual(d.options, [], `${family.family}/${d.id} is read only and offers no options`);
      if ("needs_ffmpeg" in d) assert.equal(typeof d.needs_ffmpeg, "boolean");
      assert.ok(!ids.has(d.id), `${family.family}/${d.id} is listed twice`);
      ids.add(d.id);
    }
  }
});

test("every option is one the panel can draw, with a label in the catalog", () => {
  for (const { family, d } of writable) {
    const keys = new Set();
    for (const spec of d.options) {
      const where = `${family}/${d.id}/${spec.key}`;
      assert.ok(DRAWABLE.has(spec.control), `${where}: control ${spec.control} cannot be drawn`);
      assert.ok(["family", "format"].includes(spec.scope), `${where}: scope ${spec.scope}`);
      assert.equal(typeof spec.quick, "boolean", `${where}: quick`);
      assert.equal(typeof en.option?.[spec.key]?.label, "string", `${where}: option.${spec.key}.label is missing in en.json`);
      assert.ok(!keys.has(spec.key), `${where} is declared twice`);
      keys.add(spec.key);
      if (spec.control === "slider" || spec.control === "number") {
        assert.ok(Number.isInteger(spec.min) && Number.isInteger(spec.max) && spec.min <= spec.max, `${where}: bounds`);
        for (const p of spec.presets ?? []) assert.ok(isAllowed(spec, p), `${where}: preset ${p} is out of bounds`);
      }
      if (spec.control === "choice") assert.ok(spec.values.length > 0, `${where}: a choice with nothing to choose`);
    }
  }
});

test("every default is a value the UI accepts", () => {
  for (const { family, d } of writable) {
    for (const spec of d.options) {
      assert.ok(isAllowed(spec, spec.default), `${family}/${d.id}/${spec.key}: default ${JSON.stringify(spec.default)} is refused`);
    }
  }
});

test("show_when names an option of the same format and values it can take", () => {
  for (const { family, d } of writable) {
    for (const spec of d.options) {
      if (!spec.show_when) continue;
      const where = `${family}/${d.id}/${spec.key}`;
      const switchSpec = d.options.find((s) => s.key === spec.show_when.key);
      assert.ok(switchSpec, `${where}: show_when.key ${spec.show_when.key} is not an option of ${d.id}`);
      assert.ok(spec.show_when.values.length > 0, `${where}: show_when has no values`);
      for (const v of spec.show_when.values) {
        assert.ok(isAllowed(switchSpec, v), `${where}: show_when value ${v} is not allowed by ${switchSpec.key}`);
      }
    }
  }
});

test("a request with nothing chosen carries exactly the visible options, at their defaults", () => {
  for (const { family, d } of writable) {
    const specs = optionSpecsFor(capabilities, family, d.id);
    assert.equal(specs, d.options);
    const visible = specs.filter((s) => isVisible(s, specs, {}, family, d.id));
    const request = requestOptions(specs, {}, family, d.id);
    assert.deepEqual(Object.keys(request).sort(), visible.map((s) => s.key).sort(), `${family}/${d.id}`);
    for (const s of visible) assert.equal(request[s.key], s.default, `${family}/${d.id}/${s.key}`);
  }
});

test("routes name readable inputs and writable outputs of their own family", () => {
  for (const family of capabilities.families) {
    const byId = new Map(family.descriptors.map((d) => [d.id, d]));
    for (const route of family.routes) {
      assert.ok(byId.get(route.input)?.can_read, `${family.family}: route from ${route.input}, which cannot be read`);
      for (const out of route.outputs) {
        assert.ok(byId.get(out)?.can_write, `${family.family}: route to ${out}, which cannot be written`);
      }
    }
  }
});

test("the format picker offers what the routes say, for every readable extension", () => {
  for (const family of capabilities.families) {
    for (const d of family.descriptors.filter((x) => x.can_read)) {
      const route = family.routes.find((r) => r.input === d.id);
      const outputs = new Set(route?.outputs ?? []);
      for (const ext of [d.canonical_extension, ...d.aliases]) {
        const found = findFormatByExtension(capabilities, ext);
        assert.equal(found?.family, family.family, `.${ext} belongs to ${family.family}`);
        const offered = availableOutputFormats(capabilities, family.family, [ext]);
        assert.deepEqual(new Set(offered), outputs, `${family.family}: .${ext} offers ${offered.join(",")}`);
      }
    }
  }
});
