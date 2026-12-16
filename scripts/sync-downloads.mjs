import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { readFileSync, writeFileSync } from "node:fs";
import { pathToFileURL } from "node:url";

const repo = "zerofoundry/ZeroConverter";
const releases = `https://github.com/${repo}/releases`;

async function downloadHash(url) {
  const response = await fetch(url, { signal: AbortSignal.timeout(180_000) });
  if (!response.ok) throw new Error(`Download failed: HTTP ${response.status}`);
  const hash = createHash("sha256");
  for await (const chunk of response.body) hash.update(chunk);
  return hash.digest("hex");
}

export async function renderDownloads(html, release, hashFile = downloadHash) {
  const tag = release.tag_name;
  assert.match(tag, /^v\d+\.\d+\.\d+$/);
  assert(!release.draft && !release.prerelease);
  const version = tag.slice(1);

  async function verify(name) {
    const asset = release.assets.find((a) => a.name === name);
    const url = `${releases}/download/${tag}/${name}`;
    assert.equal(asset?.browser_download_url, url, `Missing or unexpected URL for ${name}`);
    assert.match(asset.digest, /^sha256:[\da-fA-F]{64}$/);
    const sha = await hashFile(url);
    assert.equal(`sha256:${sha}`, asset.digest.toLowerCase(), `Checksum mismatch for ${name}`);
    return { url, sha };
  }

  const setup = await verify(`ZeroConverter_${version}_x64-setup.exe`);
  const cli = await verify(`zeroconverter-cli_${version}_x64.zip`);
  function replace(pattern, value, count) {
    assert.equal([...html.matchAll(pattern)].length, count, `Unexpected download markup: ${pattern}`);
    html = html.replace(pattern, (_, prefix) => prefix + value);
  }
  replace(/(data-download-link href=")[^"]+/g, setup.url, 3);
  replace(/(data-cli-link href=")[^"]+/g, cli.url, 1);
  replace(/(data-release-link href=")[^"]+/g, `${releases}/tag/${tag}`, 1);
  replace(/(data-version-label>)[^<]+/g, tag, 3);
  replace(/(id="installer-sha">)[^<]+/g, setup.sha, 1);
  return html;
}

if (import.meta.url === pathToFileURL(process.argv[1]).href) {
  const page = new URL("../docs/index.html", import.meta.url);
  const response = await fetch(`https://api.github.com/repos/${repo}/releases/latest`);
  if (!response.ok) throw new Error(`Latest release: HTTP ${response.status}`);
  const release = await response.json();
  const html = await renderDownloads(readFileSync(page, "utf8"), release);
  writeFileSync(page, html);
  console.log(`Verified ${release.tag_name} installer and CLI`);
}
