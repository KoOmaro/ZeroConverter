// Lists every third-party package that ends up in the app or the command line,
// with its license and license text, and refuses licenses we cannot ship.
//
//   node scripts/licenses.mjs           writes licenses/THIRD_PARTY_LICENSES.txt
//   node scripts/licenses.mjs --check   only checks the licenses (CI)
//
// Rust: everything the app and the CLI link on Windows x64 (cargo metadata,
// normal and build dependencies). JavaScript: the runtime dependencies in
// package.json and everything they pull in. Identical license texts are
// printed once, with the packages that use them.
import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import fs from "node:fs";
import path from "node:path";
import { isMain } from "./is-main.mjs";

const root = process.cwd();
const checkOnly = process.argv.includes("--check");
const out = path.join(root, "licenses", "THIRD_PARTY_LICENSES.txt");

// GPL and AGPL (any version) cannot be linked into an MIT app we ship as a
// binary. LGPL is fine as used here (see THIRD_PARTY_NOTICES.md).
const forbidden = /(^|[^L])\b(A?GPL)-/i;
const licenseFile = /^(licen[cs]e|copying|notice|unlicense|copyright)([-._].*)?$/i;

// Crates that keep their notice below the crate root, where the scan of the
// top-level files cannot see it. name -> version -> files relative to the crate.
// A version bump of a listed crate fails the run so that a person re-checks
// what the new version bundles.
export const extraNotices = {
  "aotuv_lancer_vorbis_sys": {
    "0.1.6": ["ogg_vendor/COPYING", "vorbis_vendor/COPYING", "vorbis_vendor/debian/copyright"],
  },
  "libwebp-sys": { "0.14.4": ["vendor/COPYING", "vendor/PATENTS"] },
  "ogg_next_sys": { "0.1.5": ["ogg_vendor/COPYING"] },
};

// Crates that publish no license file but whose upstream license text names a
// copyright holder we must reproduce: a copy of that text is kept in this
// repository. name -> version -> files relative to the repository root. As
// with extraNotices, a version bump fails the run until a person re-checks.
export const repoNotices = {
  // BSD-3-Clause, taken from the v0.5.6 tag of ComunidadAylas/vorbis-rs.
  "vorbis_rs": { "0.5.6": ["licenses/notices/vorbis_rs-0.5.6-LICENSE.txt"] },
};

// Packages that legitimately publish no license file, by name@version (as
// extraNotices is by version): a new version may bundle other code or change
// its license, so it fails the run until a person looks again. Each needs a
// reason; a shipped package that is neither here nor carries a text fails.
const NO_FILE = "Published without a license file; the manifest declares the license.";
export const reviewedNoText = Object.fromEntries(
  [
    "alloc-stdlib@0.2.2", "alloc-stdlib@0.3.0", "atomig-macro@0.4.0", "convert_case@0.4.0", "fax@0.2.6", "fax_derive@0.2.0",
    "fxhash@0.2.1", "mac@0.1.1", "match_token@0.1.0", "phf@0.8.0", "phf@0.10.1", "phf_codegen@0.8.0",
    "phf_generator@0.8.0", "phf_generator@0.10.0", "phf_macros@0.10.0", "phf_shared@0.8.0",
    "phf_shared@0.10.0", "profiling@1.0.17", "profiling-procmacros@1.0.17", "selectors@0.24.0",
    "selectors@0.38.0", "simd_helpers@0.1.0", "symphonia@0.5.5", "symphonia-bundle-flac@0.5.5",
    "symphonia-bundle-mp3@0.5.5", "symphonia-codec-aac@0.5.5", "symphonia-codec-adpcm@0.5.5",
    "symphonia-codec-alac@0.5.5", "symphonia-codec-pcm@0.5.5", "symphonia-codec-vorbis@0.5.5",
    "symphonia-core@0.5.5", "symphonia-format-isomp4@0.5.5", "symphonia-format-mkv@0.5.5",
    "symphonia-format-ogg@0.5.5", "symphonia-format-riff@0.5.5", "symphonia-metadata@0.5.5",
    "symphonia-utils-xiph@0.5.5", "tauri-plugin@2.7.2", "webview2-com@0.39.1",
    "webview2-com-macros@0.8.1", "webview2-com-sys@0.39.1", "zune-inflate@0.2.54",
  ].map((n) => [n, NO_FILE]),
);

// Standard license texts shipped in licenses/ (next to the app), by SPDX id.
const SHIPPED_TEXTS = { "MPL-2.0": "MPL-2.0.txt" };

// What the inventory says for a package that carries no license text: where
// the declared license's text is, the shipped copy when there is one.
export function noTextBody(pkg) {
  const shipped = Object.entries(SHIPPED_TEXTS)
    .filter(([id]) => pkg.license.split(/[\s/()]+/).includes(id))
    .map(([, file]) => `licenses/${file}`);
  const where = shipped.length
    ? `the text is in ${shipped.join(" and ")}, shipped with ZeroConverter`
    : "the standard texts are at https://spdx.org/licenses/";
  return `No license file is included in this package. Its manifest declares ${pkg.license}; ${where}.`;
}

// Resolves the manifest entry of one package: the files to add, or errors.
export function extraNoticeFiles(pkg, dir, manifest = extraNotices) {
  const entry = manifest[pkg.name];
  if (!entry) return { files: [], errors: [] };
  const files = entry[pkg.version];
  if (!files) {
    const listed = Object.keys(entry).join(", ");
    return { files: [], errors: [`${pkg.name} ${pkg.version}: re-check bundled notices for ${pkg.name} (extraNotices lists ${listed}).`] };
  }
  const errors = files
    .filter((f) => !fs.existsSync(path.resolve(dir, f)))
    .map((f) => `${pkg.name} ${pkg.version}: bundled notice ${f} is missing.`);
  return { files: files.map((f) => path.resolve(dir, f)), errors };
}

// Packages that ship no license text and have no reviewed entry.
export function unreviewedNoText(packages, reviewed = reviewedNoText) {
  return packages.filter((p) => p.texts.length === 0 && !(p.kind === "Rust crate" && reviewed[`${p.name}@${p.version}`]));
}

export function texts(dir, extra) {
  const extras = extra ? (Array.isArray(extra) ? extra : [extra]) : [];
  const files = new Set(extras.map((e) => path.resolve(dir, e)));
  for (const name of fs.existsSync(dir) ? fs.readdirSync(dir) : []) {
    if (licenseFile.test(name) && fs.statSync(path.join(dir, name)).isFile()) files.add(path.join(dir, name));
  }
  return [...files].filter((f) => fs.existsSync(f)).sort().map((f) => fs.readFileSync(f, "utf8").replace(/\r\n/g, "\n").trim());
}

export function rustPackages(errors = []) {
  const meta = JSON.parse(
    execFileSync(
      "cargo",
      ["metadata", "--format-version", "1", "--locked", "--filter-platform", "x86_64-pc-windows-msvc"],
      { cwd: path.join(root, "src-tauri"), maxBuffer: 256 << 20 },
    ).toString(),
  );
  const byId = new Map(meta.packages.map((p) => [p.id, p]));
  const nodes = new Map(meta.resolve.nodes.map((n) => [n.id, n]));
  const seen = new Set();
  const stack = meta.packages.filter((p) => ["zero-converter", "zeroconverter-cli"].includes(p.name)).map((p) => p.id);
  while (stack.length) {
    const id = stack.pop();
    if (seen.has(id)) continue;
    seen.add(id);
    for (const dep of nodes.get(id).deps) {
      if (dep.dep_kinds.some((k) => k.kind === null || k.kind === "build")) stack.push(dep.pkg);
    }
  }
  return [...seen]
    .map((id) => byId.get(id))
    .filter((p) => p.source) // workspace members are ours
    .map((p) => {
      const dir = path.dirname(p.manifest_path);
      const extra = extraNoticeFiles(p, dir);
      const copied = extraNoticeFiles(p, root, repoNotices);
      errors.push(...extra.errors, ...copied.errors);
      return {
        name: p.name,
        version: p.version,
        license: p.license ?? "(see license text)",
        url: p.repository ?? "",
        texts: texts(dir, [p.license_file, ...extra.files, ...copied.files].filter(Boolean)),
      };
    });
}

export function npmPackages(errors = [], root = process.cwd()) {
  const pkg = JSON.parse(fs.readFileSync(path.join(root, "package.json"), "utf8"));
  const found = new Map();
  const visitDependencies = (manifest, dir) => {
    const optional = manifest.optionalDependencies ?? {};
    for (const dep of Object.keys({ ...manifest.dependencies, ...optional })) {
      visit(dep, dir, Object.hasOwn(optional, dep));
    }
  };
  const visit = (name, from, optional) => {
    // Node's lookup: the nearest node_modules up from the requiring package.
    let dir = from;
    let pdir;
    for (;;) {
      const candidate = path.join(dir, "node_modules", name);
      if (fs.existsSync(path.join(candidate, "package.json"))) {
        pdir = candidate;
        break;
      }
      const up = path.dirname(dir);
      if (dir === root || up === dir) {
        if (!optional) errors.push(`Required npm package ${name} is missing. Run npm ci.`);
        return;
      }
      dir = up;
    }
    if (found.has(pdir)) return;
    const p = JSON.parse(fs.readFileSync(path.join(pdir, "package.json"), "utf8"));
    const license = typeof p.license === "string" ? p.license : p.license?.type ?? "(see license text)";
    const url = typeof p.repository === "string" ? p.repository : p.repository?.url ?? "";
    found.set(pdir, { name: p.name, version: p.version, license, url, texts: texts(pdir) });
    visitDependencies(p, pdir);
  };
  visitDependencies(pkg, root);
  return [...found.values()];
}

function main() {
  const noticeErrors = [];
  const packages = [
    ...rustPackages(noticeErrors).map((p) => ({ ...p, kind: "Rust crate" })),
    ...npmPackages(noticeErrors).map((p) => ({ ...p, kind: "npm package" })),
  ].sort((a, b) => `${a.kind}${a.name}${a.version}`.localeCompare(`${b.kind}${b.name}${b.version}`));

  // An expression is fine when at least one OR-alternative is shippable.
  const refused = packages.filter((p) =>
    p.license
      .replace(/\//g, " OR ")
      .split(/\s+OR\s+/i)
      .every((alt) => forbidden.test(alt)),
  );
  if (refused.length) {
    console.error("Licenses that cannot ship with ZeroConverter:");
    for (const p of refused) console.error(`  ${p.kind} ${p.name} ${p.version}: ${p.license}`);
    process.exit(1);
  }
  if (noticeErrors.length) {
    console.error("Bundled license notices need a person to look:");
    for (const e of noticeErrors) console.error(`  ${e}`);
    process.exit(1);
  }
  const unreviewed = unreviewedNoText(packages);
  if (unreviewed.length) {
    console.error("Packages with no license text of their own and no reviewed entry (add the file to extraNotices, or a reason to reviewedNoText):");
    for (const p of unreviewed) console.error(`  ${p.kind} ${p.name} ${p.version}: ${p.license}`);
    process.exit(1);
  }
  const missing = packages.filter((p) => p.texts.length === 0);
  console.log(`${packages.length} third-party packages, licenses OK (${missing.length} reviewed as published without a license file).`);
  if (checkOnly) process.exit(0);

  // Group packages by identical license text so each text is printed once.
  const groups = new Map();
  for (const p of packages) {
    const body = p.texts.length
      ? p.texts.join("\n\n---\n\n")
      : noTextBody(p);
    const key = createHash("sha256").update(body).digest("hex");
    if (!groups.has(key)) groups.set(key, { body, users: [] });
    groups.get(key).users.push(p);
  }

  const lines = [
    "Third-party software in ZeroConverter",
    "=====================================",
    "",
    "ZeroConverter itself is MIT licensed (LICENSE.txt). It includes the packages",
    "below. THIRD_PARTY_NOTICES.md explains the ones with extra terms (LAME, FFmpeg).",
    "",
    "Packages",
    "--------",
    ...packages.map((p) => `${p.kind}: ${p.name} ${p.version} (${p.license})${p.url ? ` ${p.url}` : ""}`),
    "",
  ];
  for (const { body, users } of groups.values()) {
    lines.push("=".repeat(78));
    lines.push(`Used by: ${users.map((u) => `${u.name} ${u.version}`).join(", ")}`);
    lines.push("=".repeat(78), "", body, "");
  }
  fs.writeFileSync(out, lines.join("\n"));
  console.log(`Wrote ${path.relative(root, out)} (${groups.size} distinct license texts).`);
}

if (isMain(import.meta.url)) main();
