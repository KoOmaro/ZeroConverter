import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import { renderDownloads } from "./sync-downloads.mjs";

const html = readFileSync(new URL("../docs/index.html", import.meta.url), "utf8");
const tag = "v0.2.6";
const base = "https://github.com/zerofoundry/ZeroConverter/releases";
const hash = (url) => (url.endsWith(".exe") ? "ab" : "cd").repeat(32);

function fixture() {
  return {
    tag_name: tag,
    assets: ["ZeroConverter_0.2.6_x64-setup.exe", "zeroconverter-cli_0.2.6_x64.zip"].map((name) => ({
      name,
      browser_download_url: `${base}/download/${tag}/${name}`,
      digest: "sha256:" + hash(name),
    })),
  };
}

test("updates all fallback fields together and is idempotent", async () => {
  const release = fixture();
  const page = await renderDownloads(html, release, hash);
  assert.equal(page.split(release.assets[0].browser_download_url).length - 1, 3);
  assert.ok(page.includes(release.assets[1].browser_download_url));
  assert.ok(page.includes(`data-release-link href="${base}/tag/${tag}"`));
  assert.equal(page.split("data-version-label>" + tag).length - 1, 3);
  assert.ok(page.includes('id="installer-sha">' + "ab".repeat(32)));
  assert.equal(await renderDownloads(page, release, hash), page);
});

for (const [reason, change] of Object.entries({
  "missing digest": (r) => delete r.assets[0].digest,
  "invalid digest": (r) => { r.assets[0].digest = "sha256:abc"; },
  "incorrect installer": (r) => { r.assets[0].digest = r.assets[1].digest; },
  "incorrect CLI": (r) => { r.assets[1].digest = r.assets[0].digest; },
  "missing CLI": (r) => r.assets.pop(),
  "wrong URL": (r) => { r.assets[0].browser_download_url += ".sig"; },
  "prerelease": (r) => { r.prerelease = true; },
})) {
  test("rejects " + reason, async () => {
    const release = fixture();
    change(release);
    await assert.rejects(renderDownloads(html, release, hash));
  });
}

test("rejects incomplete page markup", async () => {
  await assert.rejects(renderDownloads(html.replace("data-download-link", ""), fixture(), hash));
});
