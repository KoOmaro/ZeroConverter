/**
 * The window's memory of finished thumbnail URLs. Pure and runtime-independent,
 * tested with node:test.
 *
 * - Bounded: at most `capacity` entries, the least recently used goes first, so
 *   a long session with many files does not grow without limit.
 * - `forget(paths)` drops every size of those files. Adding a file calls it, so
 *   a file re-exported under the same name asks the backend again; the backend's
 *   own cache key includes the size and modification time, so new bytes get a
 *   new preview.
 * - `ticket` / `set(..., ticket)`: an answer requested before the file was
 *   forgotten is not stored.
 */
export function createThumbnailCache(capacity) {
  // A Map keeps insertion order: the first key is the least recently used.
  const entries = new Map();
  // Bumped by forget; only paths that were forgotten have an entry.
  const generations = new Map();
  const key = (size, path) => `${size}::${path}`;

  return {
    get(size, path) {
      const k = key(size, path);
      const url = entries.get(k);
      if (url === undefined) return undefined;
      entries.delete(k);
      entries.set(k, url);
      return url;
    },
    /** What `set` needs to check that the file was not forgotten meanwhile. */
    ticket(_size, path) {
      return generations.get(path) ?? 0;
    },
    set(size, path, url, ticket) {
      if (ticket !== undefined && ticket !== (generations.get(path) ?? 0)) return;
      const k = key(size, path);
      entries.delete(k);
      entries.set(k, url);
      while (entries.size > capacity) entries.delete(entries.keys().next().value);
    },
    forget(paths) {
      const gone = new Set(paths);
      if (gone.size === 0) return;
      for (const path of gone) generations.set(path, (generations.get(path) ?? 0) + 1);
      for (const k of [...entries.keys()]) {
        if (gone.has(k.slice(k.indexOf("::") + 2))) entries.delete(k);
      }
    },
    get size() {
      return entries.size;
    },
  };
}
