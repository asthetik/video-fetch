import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join } from "node:path";

const SRC = join(import.meta.dirname, "..");
const home = readFileSync(join(SRC, "pages", "HomePage.tsx"), "utf8");
const view = readFileSync(
  join(SRC, "components", "YoutubeCollectionView.tsx"),
  "utf8",
);
const dialog = readFileSync(
  join(SRC, "components", "BatchFormatDialog.tsx"),
  "utf8",
);
const api = readFileSync(join(SRC, "lib", "tauri.ts"), "utf8");
const sources = readFileSync(join(SRC, "lib", "sources.ts"), "utf8");

test("HomePage routes YouTube playlist/channel kinds into the collection view", () => {
  assert.match(home, /kind\.kind === "youtube_playlist"/);
  assert.match(home, /kind\.kind === "youtube_channel"/);
  assert.match(home, /kind\.kind === "invalid_youtube_link"/);
  assert.match(home, /<YoutubeCollectionView/);
  assert.match(home, /url: nextUrl\.trim\(\)/);
  assert.match(
    home,
    /key=\{\`\$\{youtubeCollection\.kind\}:\$\{youtubeCollection\.url\}:\$\{youtubeCollection\.revision\}\`\}/,
  );
  assert.match(home, /revision: requestId/);
  assert.match(home, /!meta && !space && !youtubeCollection/);
  const resets = home.match(/setYoutubeCollection\(null\);/g) ?? [];
  assert.ok(resets.length >= 5, `expected collection resets in all state paths, got ${resets.length}`);
  const branch = /kind\.kind === "youtube_playlist"[\s\S]*?return true;/.exec(home)?.[0] ?? "";
  assert.match(branch, /setSpace\(null\);/);
  assert.match(branch, /setMeta\(null\);/);
});

test("collection view loads and enqueues through the backend APIs", () => {
  assert.match(view, /api\.youtubeListVideos\(url, page\)/);
  assert.match(view, /api\.youtubeEnqueueBatch\(\{/);
  assert.match(view, /video_id: item\.video_id/);
  assert.match(view, /if \(requestIdRef\.current !== requestId\) return;/);
  assert.match(view, /requestIdRef\.current \+= 1;/);
  assert.match(
    view,
    /api\.youtubeListVideos\(url, page\);\s*if \(requestIdRef\.current !== requestId\) return;\s*pageRef\.current = page;\s*setError\(null\);/,
  );
  const submit = /async function handleBatchSubmit[\s\S]*?\n  }/.exec(view)?.[0] ?? "";
  assert.match(submit, /setEnqueueError\(toErrorMessage\(err\)\)/);
  assert.doesNotMatch(submit, /setError\(/);
  assert.match(view, /aria-label=\{[\s\S]{0,90}选择 \$\{item\.video_id\}/);
  assert.match(view, /role="status"/);
  assert.match(view, /role="alert"/);
  assert.match(view, /if \(inFlightRef\.current\) return;/);
  assert.match(view, /failedReqRef\.current = \{ page, append \};/);
  assert.match(view, /loadPage\(failed\.page, failed\.append\)/);
  assert.match(view, /scrollIntoView/);
  assert.match(view, /open=\{dialogOpen && active\}/);
  assert.match(view, /allowFlac=\{false\}/);
  assert.match(view, /data-action="youtube-batch-download"/);
  assert.match(view, /toggleCollectionSelection\(selectedRef\.current, item\)/);
  assert.match(view, /toggleVisibleCollectionSelection\(/);
  assert.match(view, /updateSelected\(result\.selected, result\.limited\)/);
});

test("YouTube collection batch dialog hides FLAC and keeps Bilibili default", () => {
  assert.match(dialog, /allowFlac\?: boolean;/);
  assert.match(dialog, /allowFlac = true/);
  assert.match(
    dialog,
    /AUDIO_TIERS\.filter\(\(tier\) => tier\.audioFormat !== "flac"\)/,
  );
  assert.match(dialog, /audioTiers\.map\(\(t, idx\)/);
});

test("frontend and backend batch caps stay in sync at 500", () => {
  const commands = readFileSync(
    join(SRC, "..", "src-tauri", "src", "commands.rs"),
    "utf8",
  );
  const selection = readFileSync(join(SRC, "lib", "youtubeSelection.ts"), "utf8");
  assert.match(commands, /const MAX_YOUTUBE_BATCH_ITEMS: usize = 500;/);
  assert.match(commands, /const MAX_BILIBILI_BATCH_ITEMS: usize = 500;/);
  assert.match(selection, /MAX_YOUTUBE_BATCH_SELECTION = 500;/);
});

test("API bindings expose the new commands and YouTube placeholder mentions lists", () => {
  assert.match(api, /invoke<YoutubeListPage>\("youtube_list_videos", \{ url, page \}\)/);
  assert.match(
    api,
    /invoke<YoutubeBatchEnqueueResult>\("youtube_enqueue_batch", \{ args \}\)/,
  );
  assert.match(
    api,
    /invoke<BatchEnqueueResult>\("bilibili_enqueue_batch", \{ args \}\)/,
  );
  assert.match(sources, /粘贴 YouTube 视频、播放列表或频道链接/);
});
