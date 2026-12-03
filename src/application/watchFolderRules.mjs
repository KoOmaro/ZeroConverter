/**
 * Pure engine-driven target-format & option helpers for Auto-Convert ("Watch")
 * folders. Runtime-independent and tested with `node:test`.
 */
import {
  isAllowed,
  missingRequiredSpecs,
  requestOptions,
  scopeKey,
  withValue,
} from "./outputOptions.mjs";

const FAMILY_ORDER = ["image", "audio", "video"];

const EXT_ALIASES = {
  jpeg: "jpg",
  jpe: "jpg",
  jfif: "jpg",
  tif: "tiff",
  aif: "aiff",
  aifc: "aiff",
  m4b: "m4a",
  m4v: "mp4",
  qt: "mov",
  oga: "ogg",
};

/**
 * Resolves the primary owning family for a writable target format id.
 * Prefers the family where `id` is both readable and writable (`mp4` -> `video`,
 * `mp3` -> `audio`), falling back to write-only targets (`pdf` -> `image`).
 */
export function primaryFamilyForTarget(capabilities, target) {
  if (!capabilities?.families?.length || !target) return null;
  const id = String(target).toLowerCase();
  for (const fam of capabilities.families) {
    const desc = fam.descriptors.find((d) => d.id === id && d.can_write && d.can_read);
    if (desc) return { family: fam.family, descriptor: desc };
  }
  for (const fam of capabilities.families) {
    const desc = fam.descriptors.find((d) => d.id === id && d.can_write);
    if (desc) return { family: fam.family, descriptor: desc };
  }
  return null;
}

/**
 * Lists every unique writable target format grouped under its primary family.
 */
export function writableTargetsByFamily(capabilities) {
  if (!capabilities?.families?.length) return [];
  const seen = new Set();
  const byFamily = new Map();

  const orderedFamilies = [...capabilities.families].sort((a, b) => {
    const ai = FAMILY_ORDER.indexOf(a.family);
    const bi = FAMILY_ORDER.indexOf(b.family);
    return (ai === -1 ? 99 : ai) - (bi === -1 ? 99 : bi);
  });

  const allIds = [];
  for (const fam of orderedFamilies) {
    for (const desc of fam.descriptors) {
      if (desc.can_write && !seen.has(desc.id)) {
        seen.add(desc.id);
        allIds.push(desc.id);
      }
    }
  }

  for (const id of allIds) {
    const primary = primaryFamilyForTarget(capabilities, id);
    if (!primary) continue;
    if (!byFamily.has(primary.family)) byFamily.set(primary.family, []);
    byFamily.get(primary.family).push({
      id: primary.descriptor.id,
      needsFfmpeg: Boolean(primary.descriptor.needs_ffmpeg),
      options: primary.descriptor.options ?? [],
    });
  }

  const groups = [];
  for (const fam of orderedFamilies) {
    const list = byFamily.get(fam.family);
    if (list?.length) groups.push({ family: fam.family, formats: list });
  }
  return groups;
}

/** Leaf display name of a Windows or POSIX folder path. */
export function folderBaseName(folderPath) {
  const trimmed = String(folderPath ?? "").replace(/[\\/]+$/, "");
  const parts = trimmed.split(/[\\/]/);
  return parts[parts.length - 1] || trimmed;
}

/**
 * Picks an initial target format for a newly added folder: if the folder name
 * ends with `.ext` (or `.ext!`) matching a writable format, selects that format;
 * otherwise prefers `preferred` (`"webp"`) or the first writable format.
 */
export function inferTargetFromFolderPath(folderPath, capabilities, preferred = "webp") {
  const groups = writableTargetsByFamily(capabilities);
  const writable = new Set(groups.flatMap((g) => g.formats.map((f) => f.id)));
  const leaf = folderBaseName(folderPath).replace(/[!+&]+$/, "");
  const dot = leaf.lastIndexOf(".");
  if (dot > 0 && dot < leaf.length - 1) {
    const rawExt = leaf.slice(dot + 1).toLowerCase();
    const alias = EXT_ALIASES[rawExt] ?? rawExt;
    if (writable.has(alias)) return alias;
  }
  if (writable.has(preferred)) return preferred;
  return groups[0]?.formats[0]?.id ?? preferred;
}

/**
 * Projects a rule's flat `options` map into scoped `OptionValues` for `<OptionFields />`.
 * Only pass `savedDefaults` when seeding a brand-new folder or switching targets;
 * rendering an existing rule must omit `savedDefaults` so `rule.options` + engine
 * defaults reflect what the backend actually runs.
 */
export function optionValuesFromRule(specs, family, target, ruleOptions, savedDefaults = {}) {
  const out = {};
  for (const spec of specs ?? []) {
    const scope = scopeKey(spec, family, target);
    if (!out[scope]) out[scope] = {};
    const fromRule = ruleOptions?.[spec.key];
    const fromSaved = savedDefaults?.[scope]?.[spec.key];
    if (isAllowed(spec, fromRule)) {
      out[scope][spec.key] = fromRule;
    } else if (isAllowed(spec, fromSaved)) {
      out[scope][spec.key] = fromSaved;
    } else {
      out[scope][spec.key] = spec.default;
    }
  }
  return out;
}

/**
 * Converts scoped `OptionValues` back into a flat `rule.options` object ready
 * to persist on `WatchFolderRule`, or reports missing required fields.
 */
export function buildRuleOptions(specs, values, family, target) {
  const missing = missingRequiredSpecs([{ family, target, specs: specs ?? [] }], values);
  if (missing.length > 0) {
    return { ok: false, missing: missing.map((m) => m.spec) };
  }
  return {
    ok: true,
    options: requestOptions(specs ?? [], values, family, target),
  };
}

/**
 * True when an `ICO` watch-folder rule does not yet constrain both dimensions
 * within 256x256 (`fit_box` <= 256x256), meaning larger source images would fail
 * ICO validation unless fitted.
 */
export function icoNeedsFit256(specs, values, family, target) {
  if (String(target).toLowerCase() !== "ico") return false;
  const built = buildRuleOptions(specs, values, family, target);
  if (!built.ok) return true;
  const { resize_mode: mode, resize_width: w, resize_height: h } = built.options;
  return !(
    mode === "fit_box" &&
    typeof w === "number" &&
    w >= 1 &&
    w <= 256 &&
    typeof h === "number" &&
    h >= 1 &&
    h <= 256
  );
}

/** Applies `resize_mode = "fit_box"` with `256x256` to `values` for an `ICO` rule. */
export function applyIcoFit256(specs, values, family, target) {
  let next = values;
  const patches = [
    ["resize_mode", "fit_box"],
    ["resize_width", 256],
    ["resize_height", 256],
  ];
  for (const [key, val] of patches) {
    const spec = (specs ?? []).find((s) => s.key === key);
    if (spec) next = withValue(next, spec, family, target, val);
  }
  return next;
}

/**
 * The rule to save for a change (`patch`) made while a debounced option save
 * may still be waiting. Built from the latest rule, and the waiting options
 * ride along in the same save, so a toggle never writes older options over
 * newer ones (two saves racing used to do exactly that).
 */
export function ruleForSave(base, patch, pendingOptions = null) {
  return {
    id: base.id,
    enabled: base.enabled,
    path: base.path,
    dir_id: base.dir_id ?? null,
    target_format: base.target_format,
    recycle_original: base.recycle_original,
    overwrite: base.overwrite,
    allow_large: base.allow_large,
    options: pendingOptions ?? base.options ?? {},
    ...patch,
  };
}
