import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join } from "node:path";

const SRC = join(import.meta.dirname, "..");
const home = readFileSync(join(SRC, "pages", "HomePage.tsx"), "utf8");
const favorites = readFileSync(
  join(SRC, "components", "BilibiliFavoritesView.tsx"),
  "utf8",
);
const watchlater = readFileSync(
  join(SRC, "components", "BilibiliWatchLaterView.tsx"),
  "utf8",
);
const space = readFileSync(join(SRC, "components", "SpaceListView.tsx"), "utf8");
const api = readFileSync(join(SRC, "lib", "tauri.ts"), "utf8");
const authUi = readFileSync(join(SRC, "lib", "authUi.ts"), "utf8");

test("HomePage hides favorites entries unless auth is confirmed logged_in", () => {
  assert.match(home, /canUseBilibiliAuth/);
  assert.match(home, /status: "loading"/);
  assert.match(home, /runtime\.id === "bilibili" && authUsable/);
  assert.match(home, /data-action="open-bilibili-favorites"/);
  assert.match(home, /data-action="open-bilibili-watchlater"/);
  assert.match(home, /setBilibiliViewRevision\(\(n\) => n \+ 1\)/);
  assert.match(home, /authUsable && bilibiliView === "favorites"/);
  assert.match(home, /authUsable && bilibiliView === "watchlater"/);
  assert.match(home, /key=\{\`favorites:\$\{bilibiliViewRevision\}\`\}/);
  assert.match(home, /key=\{\`watchlater:\$\{bilibiliViewRevision\}\`\}/);
  assert.match(home, /!meta && !space && !youtubeCollection && !bilibiliView/);
  assert.match(authUi, /export function hasUsableCookies/);
  assert.match(authUi, /export function canUseBilibiliAuth/);
});

test("HomePage clears the Bilibili view on resolve, discard, auth loss, and new download", () => {
  const resolveBody = /\): Promise<boolean> => \{([\s\S]{0,300})/.exec(home)?.[1] ?? "";
  assert.match(resolveBody, /setBilibiliView\(null\);/);
  assert.match(home, /const discardResolve = useCallback\(\(\) => \{\s*setBilibiliView\(null\);/);
  assert.match(home, /if \(!authUsable\) \{\s*setBilibiliView\(null\);/);
  assert.match(home, /!hasUsableCookies\(next\)[\s\S]{0,120}setBilibiliView\(null\)/);
  const resets = home.match(/setBilibiliView\(null\);/g) ?? [];
  assert.ok(resets.length >= 6, `expected view resets in all paths, got ${resets.length}`);
  assert.match(home, /onUrlChange=\{\(next\) => \{[\s\S]{0,120}setBilibiliView\(null\)/);
  assert.match(home, /setAuthState\(expired\)/);
  assert.match(home, /toLoadState\(\(\) => api\.getAuthStatus\(\)\)/);
  assert.match(home, /authRefreshRef\.current !== generation/);
  assert.match(home, /authRefreshRef\.current \+= 1/);
});

test("favorites view implements folder list, pagination, validation, and guarded enqueue", () => {
  assert.match(favorites, /api\.bilibiliFavoritesFolders\(\)/);
  assert.match(favorites, /api\.bilibiliFavoriteVideos\(/);
  assert.match(favorites, /api\.bilibiliEnqueueBatch\(\{/);
  assert.match(favorites, /FAVORITE_PAGE_REQUEST_GAP_MS/);
  assert.match(favorites, /if \(inFlightRef\.current\) return;/);
  assert.match(favorites, /if \(requestIdRef\.current !== requestId\) return;/);
  assert.match(favorites, /failedReqRef\.current = \{ pn, append \};/);
  assert.match(favorites, /loadPage\(failed\.pn, failed\.append, keyword, order\)/);
  assert.match(favorites, /useBilibiliSelection\(items\)/);
  assert.match(favorites, /validateFavoriteKeyword\(value\)/);
  assert.match(favorites, /limit_reached/);
  assert.match(favorites, /skipped_count/);
  assert.match(favorites, /page\.folder_total/);
  assert.match(favorites, /pacingRef/);
  assert.match(favorites, /setSearchError\(null\)/);
  assert.match(favorites, /已跳过 \{skippedTotal\} 项/);
  assert.match(favorites, /已加载到 100 页上限/);
  assert.match(favorites, /data-action="favorites-back"/);
  assert.match(favorites, /data-action="favorites-load-more"/);
  assert.match(favorites, /data-action="favorites-batch-download"/);
  assert.match(favorites, /uploader: item\.uploader/);
  assert.match(favorites, /open=\{dialogOpen && active\}/);
  assert.equal(
    (favorites.match(/isAuthExpiredError\(err\)/g) ?? []).length,
    3,
    "folder list, page load, and batch submit must all route -101 to onAuthInvalid",
  );
  assert.equal(
    (favorites.match(/onAuthInvalid\(\)/g) ?? []).length,
    3,
    "each -101 branch must invoke onAuthInvalid",
  );
  assert.match(favorites, /role="status"/);
  assert.match(favorites, /role="alert"/);
});

test("watch-later view loads the full list and reuses selection and batch enqueue", () => {
  assert.match(watchlater, /api\.bilibiliWatchlater\(\)/);
  assert.match(watchlater, /api\.bilibiliEnqueueBatch\(\{/);
  assert.match(watchlater, /useBilibiliSelection\(items\)/);
  assert.match(watchlater, /uploader: item\.uploader/);
  assert.match(watchlater, /open=\{dialogOpen && active\}/);
  assert.match(watchlater, /data-action="watchlater-batch-download"/);
  assert.equal(
    (watchlater.match(/isAuthExpiredError\(err\)/g) ?? []).length,
    2,
    "watch-later load and batch submit must both route -101 to onAuthInvalid",
  );
  assert.equal(
    (watchlater.match(/onAuthInvalid\(\)/g) ?? []).length,
    2,
    "each -101 branch must invoke onAuthInvalid",
  );
  assert.match(watchlater, /skipped_count/);
  assert.match(
    watchlater,
    /setSkippedCount\(page\.skipped_count\);\s*clearSelection\(\);/,
  );
  assert.match(watchlater, /if \(requestIdRef\.current !== requestId\) return;/);
});

test("SpaceListView shares the capped selection hook and renamed batch command", () => {
  assert.match(space, /useBilibiliSelection\(items\)/);
  assert.match(space, /api\.bilibiliEnqueueBatch\(\{/);
  assert.match(space, /selectionNotice/);
  assert.match(space, /selectionAfterFilterChange\(selectedRef\.current\)/);
  assert.doesNotMatch(space, /spaceEnqueueBatch/);
});

test("API bindings expose favorites, watch-later, and batch commands", () => {
  assert.match(api, /invoke<FavoriteFolder\[\]>\("bilibili_favorites_folders"\)/);
  assert.match(
    api,
    /invoke<FavoritePage>\("bilibili_favorite_videos", \{\s*mediaId,\s*pn,\s*order,\s*keyword,\s*\}\)/,
  );
  assert.match(api, /invoke<WatchLaterPage>\("bilibili_watchlater"\)/);
  assert.match(
    api,
    /invoke<BatchEnqueueResult>\("bilibili_enqueue_batch", \{ args \}\)/,
  );
});
