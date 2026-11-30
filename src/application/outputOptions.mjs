/**
 * Output options as the engine declares them (`options` on each writable
 * format in get_app_capabilities). Nothing here knows a format or an option
 * by name: which controls exist, their bounds and defaults all come from the
 * engine. Runtime-independent and tested with node:test.
 *
 * Values the user picked are kept per scope: an option with scope "family"
 * (resize, sample rate) is shared by every target of that family, one with
 * scope "format" (quality, bitrate) is remembered for each target.
 */

const humanize = (key) => key.replace(/_/g, " ").replace(/^\w/, (c) => c.toUpperCase());

/** Translated label for `spec`, falling back to a readable form of its key. */
export function optionLabel(t, spec) {
  return t(`option.${spec.key}.label`, { defaultValue: humanize(spec.key) });
}

/** True when a number field switched on by another option must be filled in. */
export function isRequiredWhenShown(spec) {
  return spec.control === "number" && spec.default === null && Boolean(spec.show_when);
}

/**
 * Visible options in `sections` ({ family, target, specs }) that still need a
 * number before Convert can run, in display order.
 */
export function missingRequiredSpecs(sections, values) {
  const missing = [];
  for (const { family, target, specs } of sections) {
    for (const spec of specs) {
      if (
        isRequiredWhenShown(spec) &&
        isVisible(spec, specs, values, family, target) &&
        valueOf(spec, values, family, target) === null
      ) {
        missing.push({ family, target, spec });
      }
    }
  }
  return missing;
}

/** The specs for converting a `family` file to `target`, in display order. */
export function optionSpecsFor(capabilities, family, target) {
  const fam = capabilities?.families.find((f) => f.family === family);
  const descriptor = fam?.descriptors.find((d) => d.id === target && d.can_write);
  return descriptor?.options ?? [];
}

export function scopeKey(spec, family, target) {
  return spec.scope === "family" ? family : `${family}:${target}`;
}

/** True when `value` is one the spec allows (null means "leave it to the engine"). */
export function isAllowed(spec, value) {
  if (value === undefined) return false;
  switch (spec.control) {
    case "slider":
    case "number":
      return value === null
        ? spec.default === null
        : Number.isInteger(value) && value >= spec.min && value <= spec.max;
    case "choice":
      return spec.values.some((v) => v === value);
    case "toggle":
      return typeof value === "boolean";
    default:
      return false;
  }
}

/** The value in effect: the user's, when still allowed, else the engine's default. */
export function valueOf(spec, values, family, target) {
  const stored = values?.[scopeKey(spec, family, target)]?.[spec.key];
  return isAllowed(spec, stored) ? stored : spec.default;
}

/** A new values object with `spec` set to `value`; the input is not changed. */
export function withValue(values, spec, family, target, value) {
  const scope = scopeKey(spec, family, target);
  return { ...values, [scope]: { ...(values?.[scope] ?? {}), [spec.key]: value } };
}

/** Whether a spec is in play given the others (resize width only for "max width"). */
export function isVisible(spec, specs, values, family, target) {
  if (!spec.show_when) return true;
  const switchSpec = specs.find((s) => s.key === spec.show_when.key);
  if (!switchSpec) return false;
  return spec.show_when.values.includes(valueOf(switchSpec, values, family, target));
}

/** Request fields for one file: every option in play, with its value. */
export function requestOptions(specs, values, family, target) {
  const out = {};
  for (const spec of specs) {
    if (isVisible(spec, specs, values, family, target)) {
      out[spec.key] = valueOf(spec, values, family, target);
    }
  }
  return out;
}

/**
 * What a typed number means for `spec`: `{ value }` (null when the field is
 * empty, which leaves the choice to the engine) or `{ error }`, "integer" for
 * text that is not a whole number and "range" for one outside the spec's
 * bounds. `badInput` is the field's own "cannot read this" flag. The text is
 * kept as a draft until it parses, so nothing invalid is stored or sent.
 */
export function parseNumberDraft(spec, text, badInput = false) {
  if (badInput) return { error: "integer" };
  const trimmed = String(text ?? "").trim();
  if (trimmed === "") return { value: null };
  if (!/^-?\d+$/.test(trimmed)) return { error: "integer" };
  const n = Number(trimmed);
  if ((spec.min !== undefined && n < spec.min) || (spec.max !== undefined && n > spec.max)) return { error: "range" };
  return { value: n };
}

/** Where a typed number that cannot be sent is kept: per family, target and option. */
export function draftKey(family, target, spec) {
  return `${family}:${target}:${spec.key}`;
}

/**
 * The typed-number errors still in play: those whose option is shown in one
 * of `sections` ({ family, target, specs }) with `values`. An error is kept
 * while its field is only out of sight (the rail folded) and goes when the
 * option leaves the panel (another target, or hidden by its switch). Returns
 * `drafts` itself when nothing went, so a state update can be skipped.
 */
export function liveDrafts(drafts, sections, values) {
  const live = new Set();
  for (const { family, target, specs } of sections) {
    for (const spec of specs) {
      if (isVisible(spec, specs, values, family, target)) live.add(draftKey(family, target, spec));
    }
  }
  const kept = new Map([...drafts].filter(([key]) => live.has(key)));
  return kept.size === drafts.size ? drafts : kept;
}

/**
 * The `+` window's request: the quick options with their values, and the
 * longest side as a fit-inside box when the target can be resized (empty
 * means original size). `{ ok: false }` with the error and bounds when the
 * longest side cannot be sent.
 */
export function quickRequest(info, values, maxSideText, badInput = false) {
  const quick = info.options.filter((spec) => spec.quick);
  const options = requestOptions(quick, values, info.family, info.target);
  if (!info.options.some((spec) => spec.key === "resize_mode")) return { ok: true, options };
  // The side is sent as the width (and height), so the width's bounds apply.
  const bounds = info.options.find((spec) => spec.key === "resize_width") ?? { min: 1 };
  const draft = parseNumberDraft(bounds, maxSideText, badInput);
  if (draft.error) return { ok: false, error: draft.error, min: bounds.min, max: bounds.max };
  const side = draft.value;
  const resize = side !== null;
  return {
    ok: true,
    options: { ...options, resize_mode: resize ? "fit_box" : "none", resize_width: resize ? side : null, resize_height: resize ? side : null },
  };
}

/** Values from settings saved before the engine declared its options (0.1.x). */
export function migrateLegacySettings(saved) {
  if (!saved || saved.optionValues) return saved?.optionValues ?? {};
  const values = {};
  const put = (scope, key, value) => {
    if (value === undefined) return;
    values[scope] = { ...(values[scope] ?? {}), [key]: value };
  };
  // 80 was the app's own default, never a choice; the engine's is 90.
  const quality = saved.familyQualities?.image ?? saved.quality;
  if (typeof quality === "number" && quality !== 80) {
    for (const target of ["jpg", "avif"]) put(`image:${target}`, "quality", quality);
  }
  if (saved.resizeMode && saved.resizeMode !== "none") {
    put("image", "resize_mode", saved.resizeMode);
    put("image", "resize_width", saved.resizeWidth ?? null);
    put("image", "resize_height", saved.resizeHeight ?? null);
  }
  const fo = saved.formatOptions ?? {};
  for (const [target, kbps] of Object.entries(fo.bitrates ?? {})) {
    put(`audio:${target}`, "bitrate_kbps", kbps);
    put(`video:${target}`, "bitrate_kbps", kbps);
  }
  if (fo.sampleRate) for (const fam of ["audio", "video"]) put(fam, "sample_rate", fo.sampleRate);
  if (fo.mono) for (const fam of ["audio", "video"]) put(fam, "channels", 1);
  if (fo.ddsFormat && fo.ddsFormat !== "bc7") put("image:dds", "dds_format", fo.ddsFormat);
  if (fo.ddsMipmaps) put("image:dds", "dds_mipmaps", true);
  return values;
}
