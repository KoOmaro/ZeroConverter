/**
 * What the `+` window needs before it can show anything: the parked job and the
 * values last chosen in the main window. Pure, tested with node:test.
 */

/**
 * Waits for both, so the fields never show the engine's defaults first and then
 * jump (or overwrite what the user typed meanwhile). Saved values that cannot be
 * read mean the engine's defaults; a job that cannot be read is gone.
 *
 * `maxSide` is the text the longest-side field starts with: the `@N` typed in
 * the new name, if any. The window's choice is what runs (the engine drops the
 * name's `@N` when the window sends a resize).
 */
export async function loadQuickState(info, savedValues) {
  const [job, saved] = await Promise.allSettled([info, savedValues]);
  const parked = job.status === "fulfilled" ? job.value : null;
  if (!parked) return { status: "gone", info: null, values: {}, maxSide: "" };
  const values = saved.status === "fulfilled" && saved.value ? saved.value : {};
  const maxSide = typeof parked.max_size === "number" ? String(parked.max_size) : "";
  return { status: "ready", info: parked, values, maxSide };
}
