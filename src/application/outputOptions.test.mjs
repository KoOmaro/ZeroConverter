import test from "node:test";
import assert from "node:assert/strict";
import {
  draftKey, isAllowed, isRequiredWhenShown, isVisible, liveDrafts, migrateLegacySettings, missingRequiredSpecs, optionSpecsFor, parseNumberDraft, quickRequest, requestOptions, valueOf, withValue,
} from "./outputOptions.mjs";

// Shaped like get_app_capabilities; the option specs are the engine's.
const quality = { key: "quality", type: "integer", control: "slider", min: 1, max: 100, default: 90, scope: "format", quick: true };
const resizeMode = { key: "resize_mode", type: "string", control: "choice", values: ["none", "max_width", "fit_box"], default: "none", scope: "family", quick: false };
const resizeWidth = { key: "resize_width", type: "integer", control: "number", min: 1, max: 16384, presets: [], default: null, unit: "px", scope: "family", quick: false, show_when: { key: "resize_mode", values: ["max_width", "fit_box"] } };
const bitrate = { key: "bitrate_kbps", type: "integer", control: "number", min: 32, max: 512, presets: [128, 320], default: 320, unit: "kbps", scope: "format", quick: true };
const channels = { key: "channels", type: "integer", control: "choice", values: [null, 1], default: null, scope: "family", quick: false };

const capabilities = {
  families: [
    {
      family: "image",
      descriptors: [
        { id: "png", canonical_extension: "png", aliases: [], can_read: true, can_write: true, options: [resizeMode, resizeWidth] },
        { id: "jpg", canonical_extension: "jpg", aliases: [], can_read: true, can_write: true, options: [quality, resizeMode, resizeWidth] },
        { id: "svg", canonical_extension: "svg", aliases: [], can_read: true, can_write: false, options: [] },
      ],
      routes: [],
    },
    {
      family: "audio",
      descriptors: [
        { id: "mp3", canonical_extension: "mp3", aliases: [], can_read: true, can_write: true, options: [bitrate, channels] },
      ],
      routes: [],
    },
  ],
};

test("specs come from the target's descriptor, none for read-only or unknown targets", () => {
  assert.deepEqual(optionSpecsFor(capabilities, "image", "jpg").map((s) => s.key), ["quality", "resize_mode", "resize_width"]);
  assert.deepEqual(optionSpecsFor(capabilities, "image", "svg"), []);
  assert.deepEqual(optionSpecsFor(capabilities, "image", "nope"), []);
  assert.deepEqual(optionSpecsFor(null, "image", "jpg"), []);
});

test("unset options use the engine's default", () => {
  assert.equal(valueOf(quality, {}, "image", "jpg"), 90);
  assert.equal(valueOf(channels, {}, "audio", "mp3"), null);
});

test("format-scoped values are per target, family-scoped ones are shared", () => {
  let values = withValue({}, quality, "image", "jpg", 60);
  values = withValue(values, resizeMode, "image", "jpg", "max_width");
  assert.equal(valueOf(quality, values, "image", "jpg"), 60);
  assert.equal(valueOf(quality, values, "image", "avif"), 90, "AVIF keeps its own quality");
  assert.equal(valueOf(resizeMode, values, "image", "png"), "max_width", "resize is shared by every image target");
});

test("a stored value the engine no longer allows falls back to the default", () => {
  const values = { "image:jpg": { quality: 400 }, image: { resize_mode: "stretch" } };
  assert.equal(valueOf(quality, values, "image", "jpg"), 90);
  assert.equal(valueOf(resizeMode, values, "image", "jpg"), "none");
  assert.equal(isAllowed(bitrate, 160), true, "any bitrate in range, not only the presets");
  assert.equal(isAllowed(bitrate, null), false, "MP3 has a fixed default, not 'automatic'");
  assert.equal(isAllowed(channels, 2), false);
});

test("a request carries the options in play and nothing else", () => {
  const specs = optionSpecsFor(capabilities, "image", "jpg");
  assert.deepEqual(requestOptions(specs, {}, "image", "jpg"), { quality: 90, resize_mode: "none" });
  const values = withValue(withValue({}, resizeMode, "image", "jpg", "max_width"), resizeWidth, "image", "jpg", 800);
  assert.equal(isVisible(resizeWidth, specs, values, "image", "jpg"), true);
  assert.deepEqual(requestOptions(specs, values, "image", "jpg"), { quality: 90, resize_mode: "max_width", resize_width: 800 });
  // PNG has no quality: none is sent, whatever was chosen for JPG.
  assert.deepEqual(requestOptions(optionSpecsFor(capabilities, "image", "png"), values, "image", "png"), { resize_mode: "max_width", resize_width: 800 });
});

test("settings from 0.1.x become option values", () => {
  const migrated = migrateLegacySettings({
    quality: 70,
    resizeMode: "fit_box", resizeWidth: 256, resizeHeight: 256,
    formatOptions: { bitrates: { mp3: 192 }, sampleRate: 48000, mono: true, ddsFormat: "bc1", ddsMipmaps: true },
  });
  assert.equal(migrated["image:jpg"].quality, 70);
  assert.deepEqual(migrated.image, { resize_mode: "fit_box", resize_width: 256, resize_height: 256 });
  assert.equal(migrated["audio:mp3"].bitrate_kbps, 192);
  assert.deepEqual(migrated.audio, { sample_rate: 48000, channels: 1 });
  assert.deepEqual(migrated["image:dds"], { dds_format: "bc1", dds_mipmaps: true });
  // The old app default (80) was never a choice: the engine's 90 applies.
  assert.deepEqual(migrateLegacySettings({ quality: 80, resizeMode: "none" }), {});
  // Already migrated: kept as is.
  const current = { image: { resize_mode: "max_width" } };
  assert.equal(migrateLegacySettings({ optionValues: current }), current);
});

test("typed numbers are drafts until they are whole and in bounds", () => {
  assert.deepEqual(parseNumberDraft(resizeWidth, ""), { value: null });
  assert.deepEqual(parseNumberDraft(resizeWidth, "  "), { value: null });
  assert.deepEqual(parseNumberDraft(resizeWidth, "1"), { value: 1 });
  assert.deepEqual(parseNumberDraft(resizeWidth, "16384"), { value: 16384 });
  assert.deepEqual(parseNumberDraft(resizeWidth, " 800 "), { value: 800 });
  for (const text of ["-1", "0", "16385"]) assert.deepEqual(parseNumberDraft(resizeWidth, text), { error: "range" }, text);
  for (const text of ["1.5", "1e3", "abc", "12px"]) assert.deepEqual(parseNumberDraft(resizeWidth, text), { error: "integer" }, text);
  // What a number field reports for text it cannot read: an empty value and badInput.
  assert.deepEqual(parseNumberDraft(resizeWidth, "", true), { error: "integer" });
});

const quickInfo = { family: "image", target: "jpg", options: [quality, resizeMode, resizeWidth] };

test("the + window sends its longest side as a fit-inside box, or no resize when empty", () => {
  assert.deepEqual(quickRequest(quickInfo, {}, "512"), {
    ok: true,
    options: { quality: 90, resize_mode: "fit_box", resize_width: 512, resize_height: 512 },
  });
  assert.deepEqual(quickRequest(quickInfo, {}, ""), {
    ok: true,
    options: { quality: 90, resize_mode: "none", resize_width: null, resize_height: null },
  });
});

test("the + window refuses a longest side it cannot send instead of converting at full size", () => {
  // Before: -1, 0 and unreadable text all became "no resize" without a word.
  assert.deepEqual(quickRequest(quickInfo, {}, "-1"), { ok: false, error: "range", min: 1, max: 16384 });
  assert.deepEqual(quickRequest(quickInfo, {}, "0"), { ok: false, error: "range", min: 1, max: 16384 });
  assert.deepEqual(quickRequest(quickInfo, {}, "", true), { ok: false, error: "integer", min: 1, max: 16384 });
  // An @N past the engine's maximum, prefilled from the name, is shown as invalid too.
  assert.deepEqual(quickRequest(quickInfo, {}, "20000"), { ok: false, error: "range", min: 1, max: 16384 });
});

test("a target with no resize ignores the longest side", () => {
  const audio = { family: "audio", target: "mp3", options: [bitrate, channels] };
  assert.deepEqual(quickRequest(audio, {}, "whatever"), { ok: true, options: { bitrate_kbps: 320 } });
});

test("a typed-number error stays until its option leaves the panel, not when the field unmounts", () => {
  const png = { family: "image", target: "png", specs: [resizeMode, resizeWidth] };
  const values = withValue({}, resizeMode, "image", "png", "max_width");
  const key = draftKey("image", "png", resizeWidth);
  const drafts = new Map([[key, { text: "20000", error: "range" }]]);
  // Folding the rail unmounts the field; the panel's sections do not change.
  assert.equal(liveDrafts(drafts, [png], values), drafts, "the error still blocks Convert");
  assert.deepEqual(liveDrafts(drafts, [png], values).get(key), { text: "20000", error: "range" });
  // The option hidden by its switch, or another target: the error goes.
  assert.equal(liveDrafts(drafts, [png], withValue(values, resizeMode, "image", "png", "none")).size, 0);
  assert.equal(liveDrafts(drafts, [{ family: "image", target: "jpg", specs: [quality, resizeMode, resizeWidth] }], values).size, 0);
  assert.equal(liveDrafts(drafts, [], values).size, 0);
});

test("conditional unset numbers block Convert while visible and empty", () => {
  const maxHeight = { key: "max_height", type: "integer", control: "number", min: 144, max: 4320, presets: [1080, 720], default: null, unit: "p", scope: "format", quick: true };
  assert.equal(isRequiredWhenShown(resizeWidth), true);
  assert.equal(isRequiredWhenShown(maxHeight), false, "unswitched optional numbers keep null as Original");
  assert.equal(isRequiredWhenShown(bitrate), false);

  const section = [{ family: "image", target: "png", specs: [resizeMode, resizeWidth] }];
  assert.deepEqual(missingRequiredSpecs(section, {}), [], "hidden while resize_mode is none");

  const switchedOn = withValue({}, resizeMode, "image", "png", "max_width");
  assert.deepEqual(missingRequiredSpecs(section, switchedOn), [{ family: "image", target: "png", spec: resizeWidth }]);

  const filled = withValue(switchedOn, resizeWidth, "image", "png", 1024);
  assert.deepEqual(missingRequiredSpecs(section, filled), []);
});
