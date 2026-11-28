// Whether a script module is the one node was started with, so it runs its
// check only then (and not when a test imports it).
//
// Both sides are compared as real paths. Node loads the module from its real
// path (through symlinks, junctions and subst drives), while process.argv[1]
// keeps the path as typed; comparing them as given would skip the check and
// exit 0 whenever the checkout is reached through a link.
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

function real(file) {
  let resolved;
  try {
    resolved = fs.realpathSync.native(file);
  } catch {
    resolved = path.resolve(file);
  }
  return process.platform === "win32" ? resolved.toLowerCase() : resolved;
}

export function isMain(moduleUrl, argv1 = process.argv[1]) {
  return Boolean(argv1) && real(fileURLToPath(moduleUrl)) === real(path.resolve(argv1));
}
