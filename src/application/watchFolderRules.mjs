/**
 * Pure engine-driven target-format & option helpers for Auto-Convert ("Watch")
 * folders. Runtime-independent and tested with `node:test`.
 */
import {
  isAllowed,
  missingRequiredSpecs,
  requestOptions,
  scopeKey,
} from "./outputOptions.mjs";

const FAMILY_ORDER = ["image", "audio", "video"];

/**
 * Resolves the primary owning family for a writable target format id.
 * Prefers the family where `id` is both readable and writable (`mp4` -> `video`,
 * `mp3` -> `audio`), falling back to write-only targets (`pdf` -> `image`,
 * `gif` -> `video`).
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

  // Collect every writable id across all families, then assign each to its primary family.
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
    const alias = rawExt === "jpeg" ? "jpg" : rawExt === "tif" ? "tiff" : rawExt;
    if (writable.has(alias)) return alias;
  }
  if (writable.has(preferred)) return preferred;
  return groups[0]?.formats[0]?.id ?? preferred;
}

/**
 * Projects a rule's flat `options` map into scoped `OptionValues` for `<OptionFields />`,
 * seeding any unset option from `savedDefaults` or the engine's own defaults.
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
 * to persist on `WatchFolderRule`, or reports missing required fields (e.g.
 * `resize_mode = "fit_box"` before dimensions are typed).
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
