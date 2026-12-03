import test from "node:test";
import assert from "node:assert/strict";
import { draftKey, liveDrafts } from "./outputOptions.mjs";
import {
  applyIcoFit256,
  buildRuleOptions,
  folderBaseName,
  icoNeedsFit256,
  inferTargetFromFolderPath,
  optionValuesFromRule,
  primaryFamilyForTarget,
  ruleForSave,
  writableTargetsByFamily,
} from "./watchFolderRules.mjs";

const resizeSpecs = [
  {
    key: "resize_mode",
    type: "string",
    control: "choice",
    values: ["none", "max_width", "max_height", "fit_box"],
    default: "none",
    scope: "family",
    quick: false,
  },
  {
    key: "resize_width",
    type: "integer",
    control: "number",
    min: 1,
    max: 16384,
    presets: [],
    default: null,
    unit: "px",
    scope: "family",
    quick: false,
    show_when: { key: "resize_mode", values: ["max_width", "fit_box"] },
  },
  {
    key: "resize_height",
    type: "integer",
    control: "number",
    min: 1,
    max: 16384,
    presets: [],
    default: null,
    unit: "px",
    scope: "family",
    quick: false,
    show_when: { key: "resize_mode", values: ["max_height", "fit_box"] },
  },
];

const sampleCapabilities = {
  families: [
    {
      family: "image",
      descriptors: [
        {
          id: "png",
          canonical_extension: "png",
          aliases: [],
          can_read: true,
          can_write: true,
          options: resizeSpecs,
        },
        {
          id: "webp",
          canonical_extension: "webp",
          aliases: [],
          can_read: true,
          can_write: true,
          options: [
            {
              key: "webp_mode",
              type: "string",
              control: "choice",
              values: ["lossless", "lossy"],
              default: "lossless",
              scope: "format",
              quick: true,
            },
            {
              key: "quality",
              type: "integer",
              control: "slider",
              min: 1,
              max: 100,
              default: 90,
              scope: "format",
              quick: true,
              show_when: { key: "webp_mode", values: ["lossy"] },
            },
            ...resizeSpecs,
          ],
        },
        {
          id: "ico",
          canonical_extension: "ico",
          aliases: [],
          can_read: true,
          can_write: true,
          options: resizeSpecs,
        },
        {
          id: "pdf",
          canonical_extension: "pdf",
          aliases: [],
          can_read: false,
          can_write: true,
          options: resizeSpecs,
        },
        {
          id: "mp4",
          canonical_extension: "mp4",
          aliases: [],
          can_read: false,
          can_write: true,
          needs_ffmpeg: true,
          options: [],
        },
      ],
      routes: [],
    },
    {
      family: "audio",
      descriptors: [
        {
          id: "mp3",
          canonical_extension: "mp3",
          aliases: [],
          can_read: true,
          can_write: true,
          options: [],
        },
      ],
      routes: [],
    },
    {
      family: "video",
      descriptors: [
        {
          id: "mp4",
          canonical_extension: "mp4",
          aliases: [],
          can_read: true,
          can_write: true,
          needs_ffmpeg: true,
          options: [],
        },
        {
          id: "mp3",
          canonical_extension: "mp3",
          aliases: [],
          can_read: false,
          can_write: true,
          options: [],
        },
      ],
      routes: [],
    },
  ],
};

test("writableTargetsByFamily deduplicates shared formats under their primary family", () => {
  assert.equal(primaryFamilyForTarget(sampleCapabilities, "mp4")?.family, "video");
  assert.equal(primaryFamilyForTarget(sampleCapabilities, "mp3")?.family, "audio");
  assert.equal(primaryFamilyForTarget(sampleCapabilities, "pdf")?.family, "image");

  const groups = writableTargetsByFamily(sampleCapabilities);
  assert.deepEqual(
    groups.map((g) => [g.family, g.formats.map((f) => f.id)]),
    [
      ["image", ["png", "webp", "ico", "pdf"]],
      ["audio", ["mp3"]],
      ["video", ["mp4"]],
    ]
  );
});

test("folderBaseName and inferTargetFromFolderPath handle Windows paths and format hints", () => {
  assert.equal(folderBaseName("C:\\Users\\artist\\Drops\\A\\"), "A");
  assert.equal(inferTargetFromFolderPath("C:\\Drops\\A", sampleCapabilities), "webp");
  assert.equal(inferTargetFromFolderPath("C:\\Drops\\Exports.png", sampleCapabilities), "png");
  assert.equal(inferTargetFromFolderPath("C:\\Drops\\Podcast.MP3!", sampleCapabilities), "mp3");
});

test("optionValuesFromRule without savedDefaults reflects exact persisted backend defaults", () => {
  const webpSpecs = sampleCapabilities.families[0].descriptors[1].options;
  const savedDefaults = {
    "image:webp": { webp_mode: "lossy", quality: 45 },
    image: { resize_mode: "max_width", resize_width: 512 },
  };
  // Explorer-created rule has empty options `{}` -> lossless & Original size
  const displayed = optionValuesFromRule(webpSpecs, "image", "webp", {});
  assert.equal(displayed["image:webp"].webp_mode, "lossless");
  assert.equal(displayed.image.resize_mode, "none");

  // New folder seeding explicitly opts into savedDefaults
  const seeded = optionValuesFromRule(webpSpecs, "image", "webp", {}, savedDefaults);
  assert.equal(seeded["image:webp"].webp_mode, "lossy");
  assert.equal(seeded["image:webp"].quality, 45);
});

test("liveDrafts clears hidden dimension errors when resize_mode returns to none", () => {
  const pngSpecs = sampleCapabilities.families[0].descriptors[0].options;
  const widthSpec = pngSpecs[1];
  const drafts = new Map([
    [draftKey("image", "png", widthSpec), { text: "99999", error: "range" }],
  ]);
  const noneValues = optionValuesFromRule(pngSpecs, "image", "png", { resize_mode: "none" });
  const pruned = liveDrafts(drafts, [{ family: "image", target: "png", specs: pngSpecs }], noneValues);
  assert.equal(pruned.size, 0);
});

test("icoNeedsFit256 and applyIcoFit256 detect and apply 256x256 bounds", () => {
  const icoSpecs = sampleCapabilities.families[0].descriptors[2].options;
  const initial = optionValuesFromRule(icoSpecs, "image", "ico", {});
  assert.equal(icoNeedsFit256(icoSpecs, initial, "image", "ico"), true);
  assert.equal(icoNeedsFit256(icoSpecs, initial, "image", "png"), false);

  const fitted = applyIcoFit256(icoSpecs, initial, "image", "ico");
  assert.equal(icoNeedsFit256(icoSpecs, fitted, "image", "ico"), false);
  const built = buildRuleOptions(icoSpecs, fitted, "image", "ico");
  assert.deepEqual(built, {
    ok: true,
    options: { resize_mode: "fit_box", resize_width: 256, resize_height: 256 },
  });
});

test("ruleForSave sends waiting slider options with a toggle in one save", () => {
  const latest = {
    id: "r1",
    enabled: true,
    path: "D:\Inbox",
    dir_id: [1, 2],
    target_format: "webp",
    recycle_original: false,
    overwrite: false,
    allow_large: false,
    options: { quality: 80 },
    watching: true,
    active_jobs: 0,
  };
  // A quality drag is still waiting for its debounced save when the
  // folder is switched off: the one save carries both.
  const saved = ruleForSave(latest, { enabled: false }, { quality: 55 });
  assert.deepEqual(saved, {
    id: "r1",
    enabled: false,
    path: "D:\Inbox",
    dir_id: [1, 2],
    target_format: "webp",
    recycle_original: false,
    overwrite: false,
    allow_large: false,
    options: { quality: 55 },
  });
  // Nothing waiting: the rule's own options; status fields never leak.
  assert.deepEqual(ruleForSave(latest, { overwrite: true }).options, { quality: 80 });
  assert.equal("watching" in ruleForSave(latest, {}), false);
  assert.equal(ruleForSave({ ...latest, dir_id: undefined }, {}).dir_id, null);
});
