// Checks that text tokens in src/index.css are readable (WCAG AA, 4.5:1 for
// normal text) on every background they are used on, in every theme.
// Run: node scripts/check-contrast.mjs   (also tested by check-contrast.test.mjs)
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { isMain } from "./is-main.mjs";

/** Text tokens that carry readable text (disabled controls are exempt in WCAG). */
export const TEXTS = ["text-primary", "text-secondary", "text-tertiary", "text-section"];
/** Backgrounds that text sits on. */
export const BACKGROUNDS = ["bg-app", "bg-workspace", "bg-rail", "surface-1", "surface-2"];
export const AA = 4.5;

/** `--name: H S% L%` declarations per selector, in file order. */
export function parseBlocks(css) {
  const blocks = [];
  const clean = css.replace(/\/\*[\s\S]*?\*\//g, "");
  for (const m of clean.matchAll(/([^{}]+)\{([^{}]*)\}/g)) {
    const selectors = m[1].split(",").map((s) => s.trim());
    const vars = {};
    for (const d of m[2].matchAll(/--([\w-]+)\s*:\s*([^;]+);/g)) vars[d[1]] = d[2].trim();
    blocks.push({ selectors, vars });
  }
  return blocks;
}

/** Every theme's tokens: Graphite Steel (`dark`) is the base the others override. */
export function themes(css) {
  const blocks = parseBlocks(css);
  const names = new Set();
  for (const b of blocks) for (const s of b.selectors) {
    const t = s.match(/^:root\[data-theme="([\w-]+)"\]$/);
    if (t) names.add(t[1]);
  }
  const base = {};
  for (const b of blocks) if (b.selectors.includes(":root") && b.selectors.includes(':root[data-theme="dark"]')) Object.assign(base, b.vars);
  const out = {};
  for (const name of names) {
    const vars = { ...base };
    for (const b of blocks) if (b.selectors.includes(`:root[data-theme="${name}"]`)) Object.assign(vars, b.vars);
    // Section labels fall back to tertiary text (index.css: --color-text-section).
    if (!vars["text-section"]) vars["text-section"] = vars["text-tertiary"];
    out[name] = vars;
  }
  return out;
}

function hslToRgb(value) {
  const m = value.match(/^([\d.]+)\s+([\d.]+)%\s+([\d.]+)%$/);
  if (!m) throw new Error(`not an opaque HSL triplet: ${value}`);
  const [h, s, l] = [Number(m[1]), Number(m[2]) / 100, Number(m[3]) / 100];
  const k = (n) => (n + h / 30) % 12;
  const a = s * Math.min(l, 1 - l);
  const f = (n) => l - a * Math.max(-1, Math.min(k(n) - 3, Math.min(9 - k(n), 1)));
  return [f(0), f(8), f(4)];
}

function luminance(rgb) {
  const lin = (c) => (c <= 0.04045 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4);
  const [r, g, b] = rgb.map(lin);
  return 0.2126 * r + 0.7152 * g + 0.0722 * b;
}

export function contrast(fg, bg) {
  const [a, b] = [luminance(hslToRgb(fg)), luminance(hslToRgb(bg))].sort((x, y) => y - x);
  return (a + 0.05) / (b + 0.05);
}

/** Every text/background pair, with its ratio. */
export function report(css) {
  const rows = [];
  for (const [theme, vars] of Object.entries(themes(css))) {
    for (const text of TEXTS) for (const bg of BACKGROUNDS) {
      rows.push({ theme, text, bg, ratio: contrast(vars[text], vars[bg]) });
    }
  }
  return rows;
}

if (isMain(import.meta.url)) {
  const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
  const rows = report(fs.readFileSync(path.join(root, "src", "index.css"), "utf8"));
  const verbose = process.argv.includes("--all");
  const bad = rows.filter((r) => r.ratio < AA);
  for (const r of verbose ? rows : bad) console.log(`${r.ratio < AA ? "FAIL" : "ok  "} ${r.theme.padEnd(15)} ${r.text.padEnd(15)} on ${r.bg.padEnd(13)} ${r.ratio.toFixed(2)}:1`);
  if (bad.length) {
    console.error(`contrast: ${bad.length} pair(s) below ${AA}:1`);
    process.exit(1);
  }
  console.log(`contrast: ${rows.length} pairs, all at least ${AA}:1`);
}
