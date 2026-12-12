/**
 * What the probe said about newly added files, applied to the pending list.
 * Pure and runtime-independent, tested with node:test.
 *
 * Both helpers index once and look up per file, so a drop of 10,000 files costs
 * milliseconds on the UI thread instead of a scan per file (seconds).
 */

const normalize = (p) => p.replace(/\\/g, "/");

/**
 * `files` with each probed file updated from its metadata result. A probed file
 * the backend did not answer for becomes "Error"; every other file is returned
 * as the same object. `thumbnailUrl(path)` gives an image's preview URL.
 */
export function applyMetadata(files, results, probedPaths, thumbnailUrl = () => undefined) {
  const byPath = new Map();
  for (const m of results) {
    const key = normalize(m.path);
    if (!byPath.has(key)) byPath.set(key, m);
  }
  const probed = new Set(probedPaths);
  return files.map((file) => {
    const meta = byPath.get(normalize(file.path));
    if (meta) {
      return {
        ...file,
        sizeBytes: meta.size_bytes,
        kind: meta.kind,
        probeStatus: meta.probe_status,
        durationSeconds: meta.duration_seconds,
        status: meta.kind === "unknown" ? "Unsupported" : meta.probe_status === "Failed" ? "Error" : "Ready",
        thumbnailSrc: meta.kind === "image" ? thumbnailUrl(file.path) : undefined,
        sampleRate: meta.sample_rate,
        channels: meta.channels,
      };
    }
    if (probed.has(file.path)) return { ...file, status: "Error" };
    return file;
  });
}

/** After a failed probe call: the probed files still waiting become "Error". */
export function markProbeFailed(files, probedPaths) {
  const probed = new Set(probedPaths.map(normalize));
  return files.map((file) =>
    file.status === "Idle" && probed.has(normalize(file.path)) ? { ...file, status: "Error" } : file,
  );
}
