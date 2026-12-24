import test from "node:test";
import assert from "node:assert/strict";
import {
  SOURCE_CONFIGS,
  SOURCE_IDS,
  SOURCE_NAV,
  bumpSourceSignal,
  isSourcePage,
  sourceIdForUrl,
  sourceLabelForPlatform,
  sourceRejectionForUrl,
} from "./sources.ts";

test("enabled source registry is internally consistent", () => {
  for (const id of SOURCE_IDS) {
    const config = SOURCE_CONFIGS[id];
    assert.ok(config, `missing config for enabled source ${id}`);
    assert.equal(config.id, id);
    assert.ok(config.label.length > 0);
    assert.ok(config.placeholder.length > 0);
  }
  assert.equal(SOURCE_NAV.length, SOURCE_IDS.length);
  for (const entry of SOURCE_NAV) {
    assert.equal(SOURCE_CONFIGS[entry.id]?.label, entry.label);
    assert.equal(SOURCE_CONFIGS[entry.id]?.icon, entry.icon);
  }
});

test("YouTube is registered as a no-auth source with its own copy", () => {
  const youtube = SOURCE_CONFIGS.youtube;
  assert.ok(youtube);
  assert.equal(youtube.hasAuth, false);
  assert.match(youtube.placeholder, /YouTube/);
  assert.match(youtube.placeholder, /播放列表/);
});

test("new-download reset signal only bumps its target source", () => {
  const initial = { bilibili: 0, youtube: 0 };
  const afterYoutube = bumpSourceSignal(initial, "youtube");
  assert.deepEqual(afterYoutube, { bilibili: 0, youtube: 1 });
  assert.deepEqual(initial, { bilibili: 0, youtube: 0 });
  const afterBilibili = bumpSourceSignal(afterYoutube, "bilibili");
  assert.deepEqual(afterBilibili, { bilibili: 1, youtube: 1 });
});

test("isSourcePage accepts only enabled sources", () => {
  assert.equal(isSourcePage("bilibili"), true);
  assert.equal(isSourcePage("history"), false);
  assert.equal(isSourcePage("logs"), false);
  assert.equal(isSourcePage("youtube"), true);
});

test("sourceLabelForPlatform maps known platform ids to their source labels", () => {
  assert.equal(sourceLabelForPlatform("bilibili"), "哔哩哔哩");
  assert.equal(sourceLabelForPlatform("youtube"), "YouTube");
  assert.equal(sourceLabelForPlatform(""), null);
  assert.equal(sourceLabelForPlatform(null), null);
  assert.equal(sourceLabelForPlatform(undefined), null);
  assert.equal(sourceLabelForPlatform("history"), null);
});

test("sourceIdForUrl routes exact host allowlists and rejects foreign/unsupported URLs", () => {
  assert.equal(sourceIdForUrl("https://www.bilibili.com/video/BV1xx411c7mD"), "bilibili");
  assert.equal(sourceIdForUrl("https://space.bilibili.com/470995011/video"), "bilibili");
  assert.equal(sourceIdForUrl("https://youtu.be/dQw4w9WgXcQ"), "youtube");
  assert.equal(sourceIdForUrl("https://music.youtube.com/watch?v=dQw4w9WgXcQ"), "youtube");
  assert.equal(sourceIdForUrl("https://youtube.com.evil.test/watch?v=x"), null);
  assert.equal(sourceIdForUrl("file:///tmp/x"), null);
  assert.equal(sourceIdForUrl("not a url"), null);
  assert.equal(sourceIdForUrl("--version"), null);
});

test("source page rejection enforces ownership and rejects unknown hosts", () => {
  assert.equal(
    sourceRejectionForUrl("bilibili", "https://www.bilibili.com/video/BV1xx411c7mD"),
    null,
  );
  assert.equal(
    sourceRejectionForUrl("youtube", "https://youtu.be/dQw4w9WgXcQ"),
    null,
  );
  assert.match(
    sourceRejectionForUrl("youtube", "https://space.bilibili.com/470995011") ?? "",
    /哔哩哔哩/,
  );
  assert.match(
    sourceRejectionForUrl("bilibili", "https://www.youtube.com/watch?v=dQw4w9WgXcQ") ?? "",
    /YouTube/,
  );
  assert.match(
    sourceRejectionForUrl("bilibili", "https://example.com/x") ?? "",
    /请粘贴/,
  );
  assert.match(
    sourceRejectionForUrl("youtube", "【分享】https://youtu.be/dQw4w9WgXcQ") ?? "",
    /请粘贴/,
  );
});
