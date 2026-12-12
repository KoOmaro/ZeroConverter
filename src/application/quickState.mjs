import { isAllowed, withValue } from "./outputOptions.mjs";

// Large files also open this window on plain renames and menu conversions.
// The job doesn't distinguish those from an explicit +, so keep them separate.
function quickKey(info) {
  return info.large_bytes == null ? `quick:${info.family}:${info.target}` : null;
}

/** Only the validated quickRequest goes into settings, before the window closes. */
export async function saveQuickChoices(info, options, write) {
  const key = quickKey(info);
  if (key && Object.keys(options).length) await write(key, options);
}

/**
 * Wait for all starting values so late settings never overwrite a user's edit.
 * Only restore options the engine still offers in the + window.
 */
export async function loadQuickState(info, savedValues, read) {
  const [job, saved] = await Promise.allSettled([info, savedValues]);
  const parked = job.status === "fulfilled" ? job.value : null;
  if (!parked) return { status: "gone", info: null, values: {}, maxSide: "" };
  let values = saved.status === "fulfilled" && saved.value ? saved.value : {};
  const key = quickKey(parked);
  const last = key && read ? await read(key).catch(() => undefined) : undefined;
  for (const spec of parked.options) {
    if (spec.quick && isAllowed(spec, last?.[spec.key])) {
      values = withValue(values, spec, parked.family, parked.target, last[spec.key]);
    }
  }

  // Only a square fit box means the same thing as a longest-side limit.
  // An explicit @N stays visible even if out of range, so it can be corrected.
  const resize = last ?? (key ? values[parked.family] : undefined);
  const width = parked.options.find((spec) => spec.key === "resize_width");
  const side = width && resize?.resize_mode === "fit_box" && resize.resize_width === resize.resize_height
    && isAllowed(width, resize.resize_width) ? resize.resize_width : null;
  const maxSide = String(parked.max_size ?? side ?? "");
  return { status: "ready", info: parked, values, maxSide };
}
