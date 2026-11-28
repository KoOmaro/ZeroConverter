import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { spawnSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';
import { SOURCE, violations } from './check-frontend-boundaries.mjs';

test('JavaScript sources are scanned too', () => {
  for (const name of ['a.ts', 'a.tsx', 'a.js', 'a.jsx', 'a.mjs', 'a.mts', 'a.cjs']) {
    assert.ok(SOURCE.test(name), name);
  }
  assert.ok(!SOURCE.test('a.css'));
});

test('a component may not import Tauri', () => {
  const found = violations(
    '/repo/src/components/Button.jsx',
    "import { invoke } from '@tauri-apps/api/core';\n",
  );
  assert.ok(found.length > 0);
});

test('the IPC gateway may call invoke', () => {
  const found = violations(
    '/repo/src/platform/tauri/ipc.ts',
    "import { invoke } from '@tauri-apps/api/core';\nawait invoke('x');\n",
  );
  assert.deepEqual(found, []);
});

test('a comment that names an API is not an import', () => {
  const found = violations(
    '/repo/src/application/store.mjs',
    "// Calls go through invoke( in platform/tauri, never @tauri-apps here.\n",
  );
  assert.deepEqual(found, []);
});

// Reached through a symlink (a junction or a subst drive on Windows), the
// script must still run its check, not exit 0 without checking.
test('the check runs when the script is reached through a symlinked folder', () => {
  const here = path.dirname(fileURLToPath(import.meta.url));
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'zc-bounds-link-'));
  const link = path.join(tmp, 'scripts');
  fs.symlinkSync(here, link, process.platform === 'win32' ? 'junction' : 'dir');
  const run = spawnSync(process.execPath, [path.join(link, 'check-frontend-boundaries.mjs')], {
    cwd: path.dirname(here),
    encoding: 'utf8',
  });
  fs.rmSync(tmp, { recursive: true, force: true });
  assert.equal(run.status, 0, run.stderr);
  assert.match(run.stdout, /boundary checks passed/, 'nothing was checked');
});
