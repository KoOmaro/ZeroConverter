import test from "node:test";
import assert from "node:assert/strict";
import {
  buildRuleOptions,
  folderBaseName,
  inferTargetFromFolderPath,
  optionValuesFromRule,
  primaryFamilyForTarget,
  writableTargetsByFamily,
} from "./watchFolderRules.mjs";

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
          options: [
            {
              key: "resize_mode",
              type: "string",
              control: "choice",
              values: ["none", "fit_box"],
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
              show_when: { key: "resize_mode", values: ["fit_box"] },
            },
          ],
        },
        {
          id: "webp",
          canonical_extension: "webp",
          aliases: [],
          can_read: true,
          can_write: true,
          options: [
            {
              key: "quality",
              type: "integer",
              control: "slider",
              min: 1,
              max: 100,
              default: 90,
              scope: "format",
              quick: true,
            },
          ],
        },
        {
          id: "pdf",
          canonical_extension: "pdf",
          aliases: [],
          can_read: false,
          can_write: true,
          options: [],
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
      ["image", ["png", "webp", "pdf"]],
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

test("optionValuesFromRule and buildRuleOptions roundtrip and guard required dimensions", () => {
  const pngSpecs = sampleCapabilities.families[0].descriptors[0].options;
  const values = optionValuesFromRule(pngSpecs, "image", "png", { resize_mode: "fit_box" });
  const incomplete = buildRuleOptions(pngSpecs, values, "image", "png");
  assert.equal(incomplete.ok, false);

  const validValues = optionValuesFromRule(pngSpecs, "image", "png", {
    resize_mode: "fit_box",
    resize_width: 1080,
  });
  const built = buildRuleOptions(pngSpecs, validValues, "image", "png");
  assert.deepEqual(built, {
    ok: true,
    options: { resize_mode: "fit_box", resize_width: 1080 },
  });
});
