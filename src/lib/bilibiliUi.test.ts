import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join } from "node:path";

const SRC = join(import.meta.dirname, "..");
const home = readFileSync(join(SRC, "pages", "HomePage.tsx"), "utf8");
const collections = readFileSync(
  join(SRC, "components", "BilibiliCollectionsView.tsx"),
  "utf8",
);
const space = readFileSync(join(SRC, "components", "SpaceListView.tsx"), "utf8");
const youtube = readFileSync(
  join(SRC, "components", "YoutubeCollectionView.tsx"),
  "utf8",
);
const videoCard = readFileSync(join(SRC, "components", "VideoCard.tsx"), "utf8");
const coverThumb = readFileSync(
  join(SRC, "components", "CoverThumb.tsx"),
  "utf8",
);
const api = readFileSync(join(SRC, "lib", "tauri.ts"), "utf8");
const authUi = readFileSync(join(SRC, "lib", "authUi.ts"), "utf8");
const authChip = readFileSync(join(SRC, "components", "AuthChip.tsx"), "utf8");
const pagesCss = readFileSync(join(SRC, "styles", "pages.css"), "utf8");
const shellCss = readFileSync(join(SRC, "styles", "shell.css"), "utf8");
const urlBar = readFileSync(join(SRC, "components", "UrlBar.tsx"), "utf8");

test("HomePage hides favorites entries unless auth is confirmed logged_in", () => {
  assert.match(home, /canUseBilibiliAuth/);
  assert.match(home, /status: "loading"/);
  assert.match(home, /runtime\.id === "bilibili" && authUsable/);
  assert.match(home, /data-action="open-bilibili-favorites"/);
  assert.match(home, /data-action="open-bilibili-watchlater"/);
  assert.match(home, /bilibiliView === "favorites"/);
  assert.match(home, /bilibiliView === "watchlater"/);
  assert.match(
    home,
    /!meta && !space && !youtubeCollection && !bilibiliView/,
  );
  assert.match(home, /<BilibiliCollectionsView/);
  assert.match(
    home,
    /key=\{\`collections:\$\{bilibiliViewRevision\}\`\}/,
  );
  assert.match(home, /view=\{collectionsView\}/);
  assert.match(home, /viewRequest=\{bilibiliViewRequest\}/);
  assert.match(home, /onHide=\{handleHideBilibiliView\}/);
  assert.match(home, /onEntryChange=\{handleCollectionEntryChange\}/);
  assert.match(home, /cancelPendingSignal=\{pendingResolveCancelSignal\}/);
  assert.match(authUi, /export function hasUsableCookies/);
  assert.match(authUi, /export function canUseBilibiliAuth/);
});

test("HomePage defaults to no collection view and entry click toggles show/hide", () => {
  assert.match(
    home,
    /const \[bilibiliView, setBilibiliView\] = useState<BilibiliViewKind \| null>\(\s*null,?\s*\);/,
  );
  const open =
    /const handleOpenBilibiliView = useCallback\(([\s\S]*?)\n  \);/.exec(
      home,
    )?.[1] ?? "";
  assert.match(
    open,
    /if \(bilibiliView === view\) \{\s*setBilibiliView\(null\);\s*return;\s*\}/,
  );
  assert.match(open, /setBilibiliView\(view\);/);
  assert.match(open, /setPendingResolveCancelSignal\(\(n\) => n \+ 1\)/);
  assert.match(open, /setBilibiliViewRequest\(\(n\) => n \+ 1\)/);
  assert.match(open, /if \(bilibiliView === null\) \{\s*setBilibiliViewRevision\(\(n\) => n \+ 1\);/);
  assert.doesNotMatch(
    open,
    /setMeta\(null\)|setSpace\(null\)|setYoutubeCollection\(null\)|discardResolve\(/,
    "opening a collection view must keep the underlying resolved result and UrlBar gate intact",
  );
  assert.match(
    home,
    /const handleHideBilibiliView = useCallback\(\(\) => \{\s*setBilibiliView\(null\);/,
  );
  assert.match(
    urlBar,
    /cancelPendingSignal\?: number;/,
  );
  assert.match(
    urlBar,
    /lastCancelRef\.current === cancelPendingSignal[\s\S]{0,500}clearTimeout\(debounceRef\.current\)/,
  );
  assert.match(
    urlBar,
    /shouldCancelPendingDebounce\(\s*debounceCancelSignalRef\.current,\s*cancelPendingSignal,\s*\)/,
  );
  assert.match(
    urlBar,
    /gateRef\.current = gateInputChange\(gateRef\.current, urlRef\.current\)\.gate;/,
  );
  assert.match(urlBar, /useLayoutEffect\(\(\) => \{/);
  assert.match(urlBar, /collectionsOpen\?: boolean;/);
  assert.match(urlBar, /cancelledUrlRef\.current = pendingUrl \|\| null;/);
  assert.match(
    urlBar,
    /if \(cancelled && urlRef\.current\.trim\(\) === cancelled\) \{\s*scheduleResolve\(cancelled\);/,
  );
  assert.match(home, /collectionsOpen=\{collectionsOpen\}/);
  assert.match(shellCss, /\.bilibili-entry-btn\[aria-pressed="true"\]/);
  assert.match(shellCss, /\.workspace-spacer/);
});

test("HomePage keeps the shown collection view across page switches and clears on user actions", () => {
  const discard =
    /const discardResolve = useCallback\(\(\) => \{([\s\S]*?)\}, \[\]\);/.exec(
      home,
    )?.[1] ?? "";
  assert.ok(discard, "discardResolve body present");
  assert.doesNotMatch(
    discard,
    /setBilibiliView\(null\)/,
    "source switching must not hide an explicitly shown collection view",
  );
  const resolveBody =
    /\): Promise<boolean> => \{([\s\S]{0,300})/.exec(home)?.[1] ?? "";
  assert.match(resolveBody, /setBilibiliView\(null\);/);
  assert.doesNotMatch(
    home,
    /onUrlChange=\{\(next\) => \{[\s\S]{0,120}setBilibiliView\(null\)/,
    "typing in the composer must not dismiss the collections workbench",
  );
  assert.match(home, /onUrlChange=\{\(next\) => \{\s*setUrl\(next\);\s*\}\}/);
  assert.match(home, /if \(!authUsable\) \{\s*setBilibiliView\(null\);/);
  const newDownload =
    /if \(newDownloadSignal === lastNewDownloadRef\.current\)[\s\S]{0,600}/.exec(
      home,
    )?.[0] ?? "";
  assert.match(newDownload, /setBilibiliView\(null\);/);
  assert.doesNotMatch(home, /setAuthState\(expired\)/);
  assert.match(home, /toLoadState\(\(\) => api\.getAuthStatus\(\)\)/);
  assert.match(home, /authRefreshRef\.current !== generation/);
  assert.match(home, /authRefreshRef\.current \+= 1/);
});

test("HomePage keeps the source view mounted and hidden while collections are open", () => {
  assert.match(home, /const collectionsView = authUsable \? bilibiliView : null;/);
  assert.match(home, /"source-view source-view-hidden"/);
  assert.match(home, /key="source-view" className=\{sourceViewClass\}/);
  assert.match(home, /active=\{active && !collectionsOpen\}/);
  assert.match(home, /<VideoCard[\s\S]{0,220}active=\{active\}\n/);
  assert.match(shellCss, /\.source-view\s*\{\s*display: contents;/);
  assert.match(
    shellCss,
    /\.source-view\.source-view-hidden\s*\{\s*display: none;/,
  );
});

test("auth refresh applies fresh reads and reconciles possibly_expired events", () => {
  const invalid = /const handleAuthInvalid = useCallback\([\s\S]*?\n  \);/.exec(
    home,
  )?.[0] ?? "";
  assert.ok(invalid, "handleAuthInvalid body present");
  assert.doesNotMatch(invalid, /hasUsableCookies\(next\.data\)/);
  assert.doesNotMatch(invalid, /possibly_expired|setBilibiliView\(null\)/);
  assert.match(invalid, /applyAuthUpdate\(next\);/);
  const apply =
    /const applyAuthUpdate = useCallback\([\s\S]*?\n  \);/.exec(home)?.[0] ?? "";
  assert.match(apply, /setAuthState\(next\);\s*authRef\.current = next;/);
  assert.match(apply, /if \(!nextUsable\) \{\s*setBilibiliView\(null\);/);
  assert.match(apply, /prevUsable !== nextUsable/);
  assert.match(apply, /handleResolve\(urlRef\.current\.trim\(\), false, false\)/);
  assert.match(home, /if \(next === "possibly_expired"\)/);
  assert.match(home, /<AuthChip onStatusChange=\{handleChipStatusChange\}/);
  assert.match(authChip, /onStatusChange\?: \(status: AuthStatusType\) => void;/);
  assert.match(authChip, /useAuthActions\(onStatusChange\)/);
  assert.match(
    home,
    /const handleChipStatusChange = useCallback\([\s\S]*?applyAuthUpdate\(\{ status: "ready", data: status \}\);/,
  );
  assert.match(collections, /Math\.min\(\s*FAVORITE_PAGE_REQUEST_GAP_MS/);
});

test("D workbench defaults to folder rail with no auto-selected folder and supports watch later", () => {
  assert.match(
    collections,
    /view === "watchlater" \? "watchlater" : null/,
  );
  assert.match(collections, /useState\(view === "watchlater"\)/);
  assert.match(collections, /viewRequest: number;/);
  assert.match(collections, /if \(viewRequest === lastViewRequestRef\.current\) return;/);
  assert.match(
    collections,
    /useEffect\(\(\) => \{\s*if \(!active\) \{\s*setDialogOpen\(false\);\s*\}\s*\}, \[active\]\);/,
  );
  assert.match(collections, /if \(event\.key === "Enter" && !event\.nativeEvent\.isComposing\)/);
  assert.match(collections, /api\.bilibiliFavoritesFolders\(\)/);
  assert.match(collections, /api\.bilibiliWatchlater\(\)/);
  assert.match(collections, /api\.bilibiliFavoriteVideos\(/);
  assert.match(collections, /data-action="collections-watchlater"/);
  assert.match(collections, /data-action="collections-folder"/);
  assert.match(collections, /data-action="collections-hide"/);
  assert.match(collections, /从左侧选择一个收藏夹开始浏览视频/);
  assert.match(collections, /bili-rail-tile/);
  assert.match(collections, /folderInitial\(folder\.title\)/);
  assert.match(collections, /private-badge/);
  const viewRequestEffect =
    /const lastViewRequestRef = useRef\(viewRequest\);[\s\S]*?\}, \[viewRequest, view, clearSelection\]\);/.exec(
      collections,
    )?.[0] ?? "";
  assert.match(viewRequestEffect, /clearSelection\(\);\s*resetQuery\(\);/);
  assert.match(
    collections,
    /if \(value === "" && keyword !== ""\) \{\s*setKeyword\(""\);/,
  );
  assert.match(
    collections,
    /source: isWatch \? "watchlater" : "favorites"/,
  );
});

test("D workbench guards pagination, filters, errors, selection, and enqueue", () => {
  assert.match(collections, /FAVORITE_PAGE_REQUEST_GAP_MS/);
  assert.match(collections, /if \(inFlightRef\.current\) return;/);
  assert.match(collections, /if \(requestIdRef\.current !== requestId\) return;/);
  assert.match(collections, /failedReqRef\.current = \{ pn, append \};/);
  assert.match(
    collections,
    /loadFolderPage\(\s*activeTarget,\s*failed\.pn,\s*failed\.append,/,
  );
  assert.match(collections, /useBilibiliSelection\(items\)/);
  assert.match(collections, /validateFavoriteKeyword\(value\)/);
  assert.match(collections, /limit_reached/);
  assert.match(collections, /page\.folder_total/);
  assert.match(collections, /已加载到 100 页上限/);
  assert.match(collections, /data-action="collections-load-more"/);
  assert.match(collections, /data-action="collections-batch-download"/);
  assert.match(collections, /uploader: item\.uploader/);
  assert.match(collections, /open=\{dialogOpen && active\}/);
  assert.match(collections, /setDialogOpen\(false\)/);
  assert.equal(
    (collections.match(/isAuthExpiredError\(err\)/g) ?? []).length,
    4,
    "folder list, watch later, folder page, and batch submit must route -101",
  );
  assert.equal(
    (collections.match(/onAuthInvalid\(\)/g) ?? []).length,
    4,
    "each -101 branch must invoke onAuthInvalid",
  );
  assert.match(collections, /role="status"/);
  assert.match(collections, /role="alert"/);
  assert.match(collections, /skippedTotal/);
  assert.match(collections, /setWatchTotal\(page\.total\)/);
  assert.match(
    collections,
    /setWatchTotal\(page\.total\);\s*setSkippedTotal\(page\.skipped_count\);\s*clearSelection\(\);/,
  );
  assert.match(
    collections,
    /function selectFolder\(folder: FavoriteFolder\) \{[\s\S]{0,160}clearSelection\(\);\s*resetQuery\(\);/,
  );
  assert.match(
    collections,
    /function resetQuery\(\) \{\s*setKeyword\(""\);\s*setSearchInput\(""\);\s*setSearchError\(null\);\s*setOrder\("mtime"\);\s*\}/,
  );
  assert.match(
    collections,
    /\}, \[activeTarget, keyword, order\]\);/,
  );
  assert.match(collections, /const loadFolderPageRef = useRef\(loadFolderPage\);/);
  assert.match(collections, /const loadWatchLaterRef = useRef\(loadWatchLater\);/);
  assert.match(collections, /const updateSelectedRef = useRef\(updateSelected\);/);
  assert.match(
    collections,
    /setActiveTarget\(\s*view === "watchlater" \? "watchlater" : lastFolderRef\.current,\s*\);/,
  );
});

test("D workbench grows with the page: one scroll region, sticky rail and batch bar", () => {
  // No fixed height and no inner scroller: the workbench grows with the list
  // so 「加载更多」 and the last rows are reachable by scrolling the page.
  assert.doesNotMatch(
    pagesCss,
    /\.bilibili-workbench\s*\{[^}]*height: clamp\(/,
  );
  assert.doesNotMatch(
    pagesCss,
    /\.bili-wb-scroll\s*\{[^}]*overflow-y: auto;/,
  );
  assert.match(
    pagesCss,
    /\.bili-wb-rail\s*\{[^}]*position: sticky;[^}]*overflow-y: auto;/,
  );
  assert.match(pagesCss, /\.bili-rail-item\s*\{[^}]*flex: none;/);
  // The primary action stays reachable from anywhere in a 300-item list.
  assert.match(
    pagesCss,
    /\.bili-batch-bar\s*\{[^}]*position: sticky;[^}]*bottom: 0;/,
  );
  assert.match(collections, /className="bili-batch-spacer"/);
  assert.match(
    pagesCss,
    /\.bilibili-workbench \.space-meta\s*\{[^}]*flex-wrap: wrap;/,
  );
  assert.match(
    pagesCss,
    /\.bilibili-workbench \.space-row \.space-thumb\s*\{\s*width: 72px;/,
  );
  assert.doesNotMatch(pagesCss, /\n  \.space-row \.space-thumb \{/);
});

test("cover thumbnails send no Referer: the B 站 CDN 403s every other Referer", () => {
  assert.match(coverThumb, /referrerPolicy="no-referrer"/);
  assert.match(coverThumb, /cover-thumb-fallback/);
  assert.match(collections, /<CoverThumb src=\{item\.cover\} \/>/);
  assert.match(space, /<CoverThumb src=\{item\.cover\} \/>/);
  assert.match(youtube, /<CoverThumb src=\{item\.cover\} \/>/);
  assert.match(videoCard, /<CoverThumb src=\{meta\.thumbnail\} variant="card" \/>/);
  assert.match(pagesCss, /\.cover-thumb-fallback\s*\{/);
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
