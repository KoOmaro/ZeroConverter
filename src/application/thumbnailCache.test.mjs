import test from "node:test";
import assert from "node:assert/strict";
import { createThumbnailCache } from "./thumbnailCache.mjs";

test("a file added again asks the backend again, so new bytes get a new preview", () => {
  const cache = createThumbnailCache(10);
  cache.set(200, "C:\\a.png", "asset://old");
  cache.set(64, "C:\\a.png", "asset://old-small");
  cache.set(200, "C:\\b.png", "asset://b");
  cache.forget(["C:\\a.png"]);
  assert.equal(cache.get(200, "C:\\a.png"), undefined, "every size of the path is forgotten");
  assert.equal(cache.get(64, "C:\\a.png"), undefined);
  assert.equal(cache.get(200, "C:\\b.png"), "asset://b", "other files keep theirs");
});

test("the cache keeps at most its capacity, dropping the least recently used", () => {
  const cache = createThumbnailCache(3);
  cache.set(200, "a", "1");
  cache.set(200, "b", "2");
  cache.set(200, "c", "3");
  assert.equal(cache.get(200, "a"), "1"); // a is now the most recent
  cache.set(200, "d", "4");
  assert.equal(cache.size, 3);
  assert.equal(cache.get(200, "b"), undefined, "b was the least recently used");
  assert.equal(cache.get(200, "a"), "1");
  assert.equal(cache.get(200, "d"), "4");
});

test("100,000 files stay within the bound", () => {
  const cache = createThumbnailCache(2000);
  for (let i = 0; i < 100_000; i++) cache.set(200, `C:\\f${i}.png`, `asset://${i}`);
  assert.equal(cache.size, 2000);
  assert.equal(cache.get(200, "C:\\f99999.png"), "asset://99999");
});

test("an answer for a forgotten file is not stored", () => {
  const cache = createThumbnailCache(10);
  const ticket = cache.ticket(200, "C:\\a.png");
  cache.forget(["C:\\a.png"]); // the file was added again while the old request ran
  cache.set(200, "C:\\a.png", "asset://old", ticket);
  assert.equal(cache.get(200, "C:\\a.png"), undefined);
  const fresh = cache.ticket(200, "C:\\a.png");
  cache.set(200, "C:\\a.png", "asset://new", fresh);
  assert.equal(cache.get(200, "C:\\a.png"), "asset://new");
});
