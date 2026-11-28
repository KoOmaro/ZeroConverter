/**
 * Who owns a submission. Pure and runtime-independent, tested with node:test.
 */

/**
 * One submission at a time. `enter()` is checked and set synchronously, before
 * the first await, so a second click on Convert while the first waits (for the
 * large-file question, the FFmpeg card or the IPC) does nothing. `leave()`
 * goes in a `finally`.
 */
export function createSubmitGuard() {
  let busy = false;
  return {
    enter() {
      if (busy) return false;
      busy = true;
      return true;
    },
    leave() {
      busy = false;
    },
    isBusy: () => busy,
  };
}

/**
 * Whether converting `family` files to `target` runs FFmpeg, as the engine
 * says per format (`needs_ffmpeg`, e.g. WAV to M4A). An engine that does not
 * say yet is read as before: every video target does, nothing else.
 */
export function targetNeedsFfmpeg(capabilities, family, target) {
  const fam = capabilities?.families.find((f) => f.family === family);
  const descriptor = fam?.descriptors.find((d) => d.id === target && d.can_write);
  if (typeof descriptor?.needs_ffmpeg === "boolean") return descriptor.needs_ffmpeg;
  return family === "video";
}

/**
 * Whether a batch must ask for FFmpeg first, and how to word the question:
 * `null` when no target needs it, else `{ video, format }`: `video` when a
 * video file needs it (the card says video), else the first target that does
 * (the card names that format, never "video").
 */
export function ffmpegNeed(capabilities, items) {
  const needing = items.filter(({ family, target }) => targetNeedsFfmpeg(capabilities, family, target));
  if (needing.length === 0) return null;
  const video = needing.find(({ family }) => family === "video");
  return { video: !!video, format: (video ?? needing[0]).target };
}

/**
 * The files a successful submission takes off the list: those it converts
 * (`submitted`), and those that could not be read (Unsupported, Error) when
 * Convert was pressed. A file still being read then (Idle), even one that
 * became Ready while the submission waited, was not converted and stays.
 */
export function submittedIds(pending, submitted) {
  const ids = new Set(submitted.map((file) => file.id));
  for (const file of pending) {
    if (file.status === "Unsupported" || file.status === "Error") ids.add(file.id);
  }
  return ids;
}

/**
 * The pending list after a successful submission: the files in
 * `submittedIds` leave; everything else stays for the next Convert (files
 * still being read, and files added while it waited).
 */
export function submittedRemainder(pending, submittedIds) {
  return pending.filter((file) => !submittedIds.has(file.id));
}
