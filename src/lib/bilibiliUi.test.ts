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
  join(SRC, "components", "YoutubeVideoPanel.tsx"),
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
const workbenchStatus = readFileSync(
  join(SRC, "lib", "bilibiliWorkbenchStatus.ts"),
  "utf8",
);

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
    /if \(bilibiliView === view\) \{\s*pendingHideFocusRef\.current = view;\s*setBilibiliView\(null\);\s*return;\s*\}/,
  );
  assert.match(
    open,
    /if \(bilibiliView === null\) \{\s*const main = heroRef\.current\?\.closest<HTMLElement>\("\.main"\) \?\? null;\s*bilibiliSourceScrollRef\.current = main\?\.scrollTop \?\? 0;\s*\}/,
  );
  assert.match(open, /pendingHideFocusRef\.current = null;/);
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
    /const handleHideBilibiliView = useCallback\(\(\) => \{\s*const closingView = bilibiliViewRef\.current;\s*if \(closingView === null\) return;\s*pendingHideFocusRef\.current = closingView;\s*setBilibiliView\(null\);\s*\}, \[\]\);/,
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
  assert.match(collections, /if \(event\.key === "Enter" && !isImeComposing\(event\.nativeEvent\)\)/);
  assert.match(collections, /api\.bilibiliFavoritesFolders\(\)/);
  assert.match(collections, /api\.bilibiliWatchlater\(order, keyword\)/);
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
    /if \(value === "" && keyword !== ""\) \{[\s\S]{0,240}clearSearch\(\);\s*\}/,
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
    /\.bili-batch-bar\s*\{[^}]*position: sticky;[^}]*bottom: var\(--update-prompt-offset, 0px\);/,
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

test("HomePage restores source scroll and entry focus after an explicit hide", () => {
  assert.match(home, /const heroRef = useRef<HTMLDivElement>\(null\);/);
  assert.match(home, /const favoritesEntryRef = useRef<HTMLButtonElement>\(null\);/);
  assert.match(home, /const watchlaterEntryRef = useRef<HTMLButtonElement>\(null\);/);
  assert.match(home, /const bilibiliSourceScrollRef = useRef\(0\);/);
  assert.match(
    home,
    /const pendingHideFocusRef = useRef<BilibiliViewKind \| null>\(null\);/,
  );
  assert.match(
    home,
    /const wasCollectionsOpenRef = useRef\(collectionsOpen\);/,
  );
  assert.match(
    home,
    /const needsSourceScrollRestoreRef = useRef\(false\);/,
  );
  assert.match(home, /const bilibiliViewRef = useRef<BilibiliViewKind \| null>\(bilibiliView\);/);
  assert.match(home, /bilibiliViewRef\.current = bilibiliView;/);
  const restore = /useLayoutEffect\(\(\) => \{([\s\S]*?)\n  \}, \[collectionsOpen, active\]\);/.exec(
    home,
  )?.[1] ?? "";
  assert.ok(restore, "hide restore layout effect present");
  assert.match(restore, /const wasOpen = wasCollectionsOpenRef\.current;/);
  assert.match(restore, /if \(collectionsOpen\) \{\s*needsSourceScrollRestoreRef\.current = false;\s*return;\s*\}/);
  assert.match(restore, /if \(wasOpen\) \{\s*needsSourceScrollRestoreRef\.current = true;\s*\}/);
  assert.match(restore, /if \(!needsSourceScrollRestoreRef\.current \|\| !active\) return;/);
  assert.match(restore, /needsSourceScrollRestoreRef\.current = false;/);
  assert.match(restore, /const main = heroRef\.current\?\.closest<HTMLElement>\("\.main"\) \?\? null;/);
  assert.match(restore, /main\.scrollTop = bilibiliSourceScrollRef\.current;/);
  assert.match(restore, /const focusView = pendingHideFocusRef\.current;/);
  assert.match(restore, /pendingHideFocusRef\.current = null;/);
  assert.match(restore, /if \(focusView === null\) return;/);
  assert.match(restore, /focusView === "watchlater"/);
  assert.match(restore, /watchlaterEntryRef\.current/);
  assert.match(restore, /favoritesEntryRef\.current/);
  assert.match(restore, /entry\?\.focus\(\{ preventScroll: true \}\);/);
  assert.match(home, /<div className="hero-group" ref=\{heroRef\}>/);
  assert.match(home, /ref=\{favoritesEntryRef\}/);
  assert.match(home, /ref=\{watchlaterEntryRef\}/);
  // Only the explicit user gesture (same entry toggle / hide button / Esc)
  // asks for focus back; resolve, auth expiry and 新建下载 must restore the
  // page scroll without moving focus.
  assert.deepEqual(
    [...home.matchAll(/pendingHideFocusRef\.current = ([^;]+);/g)].map(
      (match) => match[1].trim(),
    ),
    ["null", "view", "null", "closingView"],
  );
});

test("D workbench renders sticky header controls and guarded scroll keys", () => {
  assert.match(collections, /import \{ BackToTopButton \} from "\.\/BackToTopButton";/);
  assert.match(collections, /Clock,\s*Lock,\s*PanelRightClose,\s*Search/);
  assert.match(collections, /isEscapeBlockedTarget/);
  assert.match(collections, /isImeComposing/);
  assert.match(collections, /isWorkbenchHeadStuck/);
  assert.match(collections, /shouldCloseWorkbenchOnEscape/);
  assert.match(collections, /workbenchOffsetTop/);
  assert.match(collections, /const \[headStuck, setHeadStuck\] = useState\(false\);/);
  assert.match(collections, /const \[scrollRestoreSignal, setScrollRestoreSignal\] = useState\(0\);/);
  assert.match(collections, /const \[restoreMinHeight, setRestoreMinHeight\] = useState<number \| null>\(null\);/);
  assert.match(collections, /const rootRef = useRef<HTMLElement>\(null\);/);
  assert.match(collections, /const headRef = useRef<HTMLDivElement>\(null\);/);
  assert.match(collections, /const titleRef = useRef<HTMLHeadingElement>\(null\);/);
  assert.match(collections, /const pendingTitleFocusRef = useRef\(false\);/);
  assert.match(collections, /const searchInputRef = useRef<HTMLInputElement>\(null\);/);
  assert.match(collections, /const pageScrollRef = useRef\(0\);/);
  assert.match(collections, /const pendingScrollTopRef = useRef<number \| null>\(null\);/);
  assert.match(
    collections,
    /const pendingRestoreRef = useRef<\{\s*requestId: number;\s*top: number;\s*settled: boolean;\s*\} \| null>\(\s*null,?\s*\);/,
  );
  assert.match(
    collections,
    /const failedRestoreTopRef = useRef<number \| null>\(null\);/,
  );
  assert.match(collections, /armPending = false,/);
  assert.match(
    collections,
    /const targetTop = Math\.max\(0, top\);\s*main\.scrollTop = targetTop;\s*pageScrollRef\.current = targetTop;\s*if \(armPending\) \{\s*pendingScrollTopRef\.current = targetTop;\s*pendingRestoreRef\.current = null;/,
  );
  assert.match(
    collections,
    /else if \(\s*pendingRestoreRef\.current &&\s*!pendingRestoreRef\.current\.settled\s*\) \{[\s\S]{0,300}pendingRestoreRef\.current\.top = targetTop;\s*pendingScrollTopRef\.current = null;/,
  );
  // The reset effect binds a pending target to the exact reload request and
  // preserves card height while rows are cleared; each matching loader finally
  // marks it settled and signals a layout-effect restore after rows commit.
  assert.match(
    collections,
    /const pendingTop = pendingScrollTopRef\.current;[\s\S]{0,700}setRestoreMinHeight\(\s*pendingTop !== null && cardHeight > 0 \? Math\.ceil\(cardHeight\) : null,\s*\);/,
  );
  assert.match(
    collections,
    /pendingRestoreRef\.current = \{\s*requestId: requestIdRef\.current,\s*top: pendingTop,\s*settled: activeTarget === null,\s*\};/,
  );
  const loaderSignal =
    /finally \{[\s\S]{0,260}if \(requestIdRef\.current === requestId\) \{[\s\S]{0,260}if \(pendingRestoreRef\.current\?\.requestId === requestId\) \{\s*if \(failed\) \{\s*failedRestoreTopRef\.current = pendingRestoreRef\.current\.top;\s*\}\s*pendingRestoreRef\.current\.settled = true;\s*setScrollRestoreSignal\(\(n\) => n \+ 1\);\s*\}/;
  const pacingWait =
    /const elapsed = Math\.max\(\s*0,\s*Date\.now\(\) - pacingRef\.current\.lastRequestAt,\s*\);\s*const wait = Math\.max\(\s*0,\s*Math\.min\(\s*FAVORITE_PAGE_REQUEST_GAP_MS,\s*FAVORITE_PAGE_REQUEST_GAP_MS - elapsed,\s*\),\s*\);\s*if \(wait > 0\) \{\s*await new Promise<void>\(\(resolve\) => setTimeout\(resolve, wait\)\);\s*\}\s*if \(requestIdRef\.current !== requestId\) return;\s*pacingRef\.current\.lastRequestAt = Date\.now\(\);/;
  const watchLaterLoader =
    /const loadWatchLater = useCallback\([\s\S]*?\n  \}, \[onAuthInvalid, clearSelection, order, keyword\]\);/.exec(
      collections,
    )?.[0] ?? "";
  const folderLoader =
    /const loadFolderPage = useCallback\([\s\S]*?\n  \);/.exec(collections)?.[0] ?? "";
  assert.ok(watchLaterLoader && folderLoader);
  assert.match(watchLaterLoader, loaderSignal);
  assert.match(folderLoader, loaderSignal);
  assert.match(watchLaterLoader, pacingWait);
  assert.match(folderLoader, pacingWait);
  assert.match(watchLaterLoader, /failed = true;\s*setError\(message\);/);
  assert.match(
    folderLoader,
    /failedReqRef\.current = \{ pn, append \};\s*failed = true;\s*if \(append\) \{\s*setMoreError\(message\);\s*\} else \{\s*setError\(message\);\s*\}/,
  );
  const resetEffect =
    /useEffect\(\(\) => \{\s*const pendingTop[\s\S]*?\}, \[activeTarget, keyword, order\]\);/.exec(
      collections,
    )?.[0] ?? "";
  assert.ok(resetEffect);
  const bindingIndex = resetEffect.indexOf("pendingRestoreRef.current = {");
  const watchLaterCall = resetEffect.indexOf("loadWatchLaterRef.current()");
  const folderCall = resetEffect.indexOf("loadFolderPageRef.current(");
  assert.ok(watchLaterCall >= 0, "reset effect must invoke loadWatchLater");
  assert.ok(folderCall >= 0, "reset effect must invoke loadFolderPage");
  assert.ok(bindingIndex > watchLaterCall);
  assert.ok(bindingIndex > folderCall);
  assert.match(
    collections,
    /useLayoutEffect\(\(\) => \{\s*const pending = pendingRestoreRef\.current;\s*if \(!pending \|\| !pending\.settled \|\| !activeRef\.current\) return;\s*pendingRestoreRef\.current = null;[\s\S]*?main\.scrollTop = pending\.top;\s*pageScrollRef\.current = pending\.top;\s*setRestoreMinHeight\(null\);\s*updateScrollUi\(\);\s*\}, \[scrollRestoreSignal, active, updateScrollUi\]\);/,
  );
  assert.match(
    collections,
    /useLayoutEffect\(\(\) => \{\s*if \(!pendingTitleFocusRef\.current\) return;\s*pendingTitleFocusRef\.current = false;\s*titleRef\.current\?\.focus\(\{ preventScroll: true \}\);\s*\}, \[activeTarget\]\);/,
  );
  assert.match(
    collections,
    /style=\{\s*restoreMinHeight !== null\s*\? \{ minHeight: restoreMinHeight \}\s*: undefined\s*\}/,
  );
  assert.match(
    collections,
    /<section\s+className="bilibili-workbench"\s+aria-label="B 站收藏工作台"\s+ref=\{rootRef\}/,
  );
  assert.match(
    collections,
    /className=\{`bili-wb-head\$\{headStuck \? " is-stuck" : ""\}`\}\s+ref=\{headRef\}/,
  );
  assert.match(collections, /className="bili-wb-head-copy"/);
  assert.match(
    collections,
    /<h2 className="bili-wb-title" ref=\{titleRef\} tabIndex=\{-1\}>/,
  );
  assert.match(collections, /className="bili-wb-head-actions"/);
  // Back-to-top is the shared floating control used by YouTube collections.
  assert.match(
    collections,
    /<BackToTopButton active=\{active\} lifted=\{selected\.size > 0\} \/>/,
  );
  assert.doesNotMatch(collections, /bili-top-btn|collections-scroll-top/);
  assert.match(collections, /title="隐藏收藏夹（Esc）"/);
  assert.match(collections, /aria-keyshortcuts="Escape"/);
  assert.match(collections, /<PanelRightClose size=\{14\} strokeWidth=\{1\.8\} aria-hidden="true" \/>/);
  assert.match(
    collections,
    /const scrollToWorkbench = useCallback\([\s\S]*?main\.scrollTop = targetTop;[\s\S]*?titleRef\.current\?\.focus\(\{ preventScroll: true \}\);/,
  );
  assert.match(
    collections,
    /const scheduleScrollUi = useCallback\(\(\) => \{[\s\S]*?window\.requestAnimationFrame\(/,
  );
  assert.match(collections, /computeWorkbenchGeometry\(\{/);
  assert.match(collections, /pageShellTransformOffset\(/);
  assert.match(
    collections,
    /root\.closest<HTMLElement>\("\.page-shell"\)/,
  );
  assert.match(
    collections,
    /main\.addEventListener\("scroll", onScroll, \{ passive: true \}\);/,
  );
  assert.match(collections, /pageScrollRef\.current = main\.scrollTop;/);
  assert.match(collections, /window\.addEventListener\("resize", scheduleScrollUi\);/);
  assert.match(collections, /const mountedRef = useRef\(false\);/);
  assert.match(
    collections,
    /if \(!mountedRef\.current\) \{\s*mountedRef\.current = true;\s*if \(active && main\) \{\s*main\.scrollTop = 0;\s*pageScrollRef\.current = 0;\s*\}/,
  );
  assert.match(
    collections,
    /\} else if \(active && !wasActive\) \{\s*if \(main\) \{\s*main\.scrollTop = pageScrollRef\.current;\s*\}/,
  );
  // Leaving the shared scroller for another page must not hand the workbench
  // scroll offset to YouTube / history / logs.
  assert.match(
    collections,
    /\} else if \(!active && wasActive\) \{\s*if \(main\) \{\s*main\.scrollTop = 0;\s*\}/,
  );
  assert.match(collections, /if \(!active\) \{\s*setHeadStuck\(\(prev\) => \(prev \? false : prev\)\);/);
  assert.match(
    collections,
    /shouldCloseWorkbenchOnEscape\(\{[\s\S]*?collectionsActive: activeRef\.current,[\s\S]*?dialogOpen: dialogOpenRef\.current,[\s\S]*?appInert: Boolean\(root\?\.closest\("\[inert\]"\)\),[\s\S]*?blockedTarget: isEscapeBlockedTarget\(event\.target\),/,
  );
  assert.match(collections, /isComposing: isImeComposing\(event\),/);
  assert.match(collections, /event\.preventDefault\(\);\s*onHideRef\.current\(\);/);
  assert.match(collections, /document\.addEventListener\("keydown", handleKeyDown\);/);
  assert.match(collections, /document\.removeEventListener\("keydown", handleKeyDown\);/);
  // Search input Escape and native clear keep the current scroll position;
  // only the explicit 清除搜索 button and Enter submit reset to the top.
  assert.match(
    collections,
    /if \(event\.key === "Escape"\) \{\s*if \(isImeComposing\(event\.nativeEvent\)\) return;\s*if \(event\.currentTarget\.value !== "" \|\| keyword !== ""\) \{\s*event\.preventDefault\(\);\s*event\.stopPropagation\(\);\s*clearSearch\(\{ focusSearch: true \}\);\s*\}\s*return;\s*\}/,
  );
  assert.match(
    collections,
    /if \(event\.key === "Enter" && !isImeComposing\(event\.nativeEvent\)\)/,
  );
  assert.match(
    collections,
    /if \(value === "" && keyword !== ""\) \{[\s\S]{0,240}clearSearch\(\);\s*\}/,
  );
  assert.match(
    collections,
    /function clearSearch\(\{\s*scrollTop = false,\s*focusSearch = false,\s*\}: \{ scrollTop\?: boolean; focusSearch\?: boolean \} = \{\}\) \{[\s\S]*?const keywordChanged = keyword !== "";[\s\S]*?if \(scrollTop\) \{\s*scrollToWorkbench\(\{\s*focusTitle: false,\s*armPending: keywordChanged,\s*\}\);\s*\} else if \(keywordChanged\) \{[\s\S]*?pendingScrollTopRef\.current = Math\.max\(0, main\?\.scrollTop \?\? 0\);[\s\S]*?setKeyword\(""\);[\s\S]*?setSearchInput\(""\);[\s\S]*?setSearchError\(null\);[\s\S]*?if \(focusSearch\) \{\s*searchInputRef\.current\?\.focus\(\{ preventScroll: true \}\);\s*\}/,
  );
  assert.match(
    collections,
    /onClick=\{\(\) => clearSearch\(\{ scrollTop: true, focusSearch: true \}\)\}/,
  );
  // Selectors, ordering, search and top-entry switches reset to the top.
  assert.match(
    collections,
    /function selectFolder\(folder: FavoriteFolder\) \{[\s\S]*?setActiveTarget\(folder\.id\);\s*pendingTitleFocusRef\.current = true;\s*scrollToWorkbench\(\{ armPending: true, focusTitle: false \}\);/,
  );
  assert.match(
    collections,
    /function selectWatchLater\(\) \{[\s\S]*?setActiveTarget\("watchlater"\);\s*pendingTitleFocusRef\.current = true;\s*scrollToWorkbench\(\{ armPending: true, focusTitle: false \}\);/,
  );
  assert.match(
    collections,
    /function selectOrder\(value: FavoriteOrder\) \{\s*if \(order === value\) return;\s*setOrder\(value\);\s*scrollToWorkbench\(\{ armPending: true, focusTitle: false \}\);\s*\}/,
  );
  assert.match(collections, /onClick=\{\(\) => selectOrder\(value\)\}/);
  assert.match(
    collections,
    /const keywordChanged = result\.keyword !== keyword;\s*setSearchError\(null\);\s*setKeyword\(result\.keyword\);\s*scrollToWorkbench\(\{\s*focusTitle: false,\s*armPending: keywordChanged,\s*\}\);/,
  );
  assert.match(
    collections,
    /const top = workbenchOffsetTop\(\s*mainRect\.top \+ main\.clientTop,\s*rootRect\.top - transformOffset,\s*main\.scrollTop,\s*\);/,
  );
  assert.match(
    collections,
    /pendingScrollTopRef\.current = null;\s*pendingRestoreRef\.current = null;[\s\S]{0,200}main\.scrollTop = 0;\s*pageScrollRef\.current = 0;/,
  );
  const loadMore =
    /function loadMore\(\) \{[\s\S]*?\n  \}/.exec(collections)?.[0] ?? "";
  assert.ok(loadMore);
  assert.doesNotMatch(loadMore, /scrollToWorkbench/);
  assert.match(collections, /ref=\{searchInputRef\}/);
  // Layout and reduced-motion rules for the sticky header and top control.
  assert.match(
    pagesCss,
    /\.bili-wb-head\s*\{[^}]*position: sticky;[^}]*top: 0;[^}]*z-index: 3;/,
  );
  assert.match(
    pagesCss,
    /\.bili-wb-head\.is-stuck\s*\{[^}]*border-radius: 0;[^}]*box-shadow:/,
  );
  assert.doesNotMatch(pagesCss, /\.bili-top-btn/);
  // Keyboard focus must stay clear of the sticky header when the browser
  // scrolls a tabbable control into view.
  assert.match(
    pagesCss,
    /\.bilibili-workbench \.space-row input\[type="checkbox"\],\s*\.bilibili-workbench \.segment-item,\s*\.bilibili-workbench \.space-search,\s*\.bilibili-workbench \.bili-wb-scroll \.btn,\s*\.bilibili-workbench \.bili-wb-scroll summary,\s*\.bilibili-workbench \.bili-batch-bar \.btn\s*\{\s*scroll-margin-top: 72px;/,
  );
  // Header title line stays single-line (badge never wraps the header taller).
  assert.match(
    pagesCss,
    /\.bili-wb-title-line\s*\{[^}]*flex-wrap: nowrap;/,
  );
  assert.match(
    pagesCss,
    /\.private-badge\s*\{[^}]*flex: none;/,
  );
  // The programmatically focused heading keeps the global keyboard focus ring
  // instead of suppressing it: programmatic focus is perceivable context.
  assert.doesNotMatch(pagesCss, /\.bili-wb-title:focus\s*\{\s*outline: none;/);
  assert.match(
    pagesCss,
    /@media \(prefers-reduced-motion: reduce\) \{\s*\.bili-wb-head \{\s*transition: none;/,
  );
  assert.match(
    pagesCss,
    /@media \(max-width: 820px\) \{[\s\S]*?\.bili-wb-head \{\s*margin: -14px -12px 0;\s*padding: 11px 12px 9px;\s*\}/,
  );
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

test("Watch Later reuses the favorites search and sort toolbar", () => {
  assert.match(collections, /api\.bilibiliWatchlater\(order, keyword\)/);
  assert.match(
    collections,
    /const loadWatchLater = useCallback\([\s\S]*?\n  \}, \[onAuthInvalid, clearSelection, order, keyword\]\);/,
  );
  assert.match(collections, /const showToolbar = activeFolder !== null \|\| isWatch;/);
  assert.match(
    collections,
    /\{showToolbar && \(\s*<div className="space-toolbar bili-wb-toolbar">/,
  );
  assert.match(
    collections,
    /import \{[\s\S]{0,80}folderListErrorText,[\s\S]{0,80}railFolderErrorRole,[\s\S]{0,80}railFolderLoadingRole,[\s\S]{0,80}workbenchSubtitle,[\s\S]{0,80}\} from "\.\.\/lib\/bilibiliWorkbenchStatus";/,
  );
  assert.match(collections, /const sub = workbenchSubtitle\(\{/);
  assert.match(
    collections,
    /workbenchSubtitle\(\{\s*foldersError,\s*isWatch,\s*loading,\s*error,\s*watchTotal,\s*keyword,\s*itemCount: items\.length,\s*hasActiveFolder: activeFolder !== null,\s*folderTotal,\s*foldersLoading,\s*foldersCount: folders\.length,\s*\}\);/,
  );
  assert.match(
    collections,
    /<p className="bili-wb-sub" role="status">\{sub\}<\/p>/,
  );
  assert.match(
    collections,
    /\{loading && \(\s*<p className="loading-text">\s*\{isWatch \? "正在获取稍后再看…" : "正在获取收藏夹视频…"\}\s*<\/p>\s*\)\}/,
  );
  assert.doesNotMatch(collections, /className="loading-text" role="status"/);
  assert.match(
    collections,
    /isWatch\s*\? "稍后再看内搜索…（回车触发）"\s*: "收藏夹内搜索…（回车触发）"/,
  );
  assert.match(
    collections,
    /value === "mtime"\s*\? isWatch\s*\? "最近添加"\s*: "最近收藏"\s*: "最多播放"/,
  );
  assert.match(
    collections,
    /\(isWatch \|\| activeFolder\) &&\s*items\.length === 0 &&\s*!keyword/,
  );
  assert.match(
    collections,
    /\(isWatch \|\| activeFolder\) &&\s*items\.length === 0 &&\s*keyword/,
  );
  const retryLoad =
    /function retryLoad\(\) \{[\s\S]*?\n  \}/.exec(collections)?.[0] ?? "";
  assert.ok(retryLoad);
  assert.match(retryLoad, /const restoreTop = failedRestoreTopRef\.current;/);
  assert.match(
    retryLoad,
    /const previousRequestId = requestIdRef\.current;\s*void loadWatchLater\(\);\s*if \(requestIdRef\.current !== previousRequestId\) \{\s*failedRestoreTopRef\.current = null;\s*if \(restoreTop !== null\) \{\s*pendingRestoreRef\.current = \{\s*requestId: requestIdRef\.current,\s*top: restoreTop,\s*settled: false,\s*\};\s*\}\s*\}/,
  );
  assert.match(
    retryLoad,
    /const previousRequestId = requestIdRef\.current;\s*void loadFolderPage\([\s\S]{0,200}if \(requestIdRef\.current !== previousRequestId\) \{\s*failedRestoreTopRef\.current = null;/,
  );
  assert.match(
    collections,
    /const pendingTop = pendingScrollTopRef\.current;[\s\S]*?pendingScrollTopRef\.current = null;\s*pendingRestoreRef\.current = null;\s*failedRestoreTopRef\.current = null;/,
  );
});

test("workbench status wiring uses the shared helper and scoped rail role", () => {
  assert.match(collections, /<p className="bili-wb-sub" role="status">\{sub\}<\/p>/);
  assert.match(
    collections,
    /<p\s+className="bili-rail-status"\s+role=\{railFolderLoadingRole\(isWatch, activeFolder !== null\)\}\s*>\s*正在获取收藏夹…\s*<\/p>/,
  );
  assert.match(
    collections,
    /\{foldersError && \(\s*<p\s+className="bili-rail-status error"\s+role=\{railFolderErrorRole\(isWatch, activeFolder !== null\)\}\s*>\s*\{folderListErrorText\(foldersError\)\}/,
  );
  assert.match(
    workbenchStatus,
    /if \(foldersError\) return folderListErrorText\(foldersError\);/,
  );
  assert.doesNotMatch(collections, /bili-rail-status error" role="alert"/);
});

test("switching sort order keeps keyboard focus on the sort control", () => {
  const selectOrder =
    /function selectOrder\(value: FavoriteOrder\) \{[\s\S]*?\n  \}/.exec(
      collections,
    )?.[0] ?? "";
  assert.ok(selectOrder, "selectOrder body present");
  assert.match(
    selectOrder,
    /scrollToWorkbench\(\{ armPending: true, focusTitle: false \}\);/,
    "sorting must not move focus from the segmented control to the title",
  );
  // The default focusTitle=true path stays reserved for folder/Watch Later
  // switches, which announce the newly displayed collection heading.
  assert.doesNotMatch(selectOrder, /scrollToWorkbench\(\{ armPending: true \}\)/);
});

test("batch enqueue replies only apply to the panel that submitted them", () => {
  for (const live of [
    "const activeTargetRef = useRef(activeTarget);\n  activeTargetRef.current = activeTarget;",
    "const keywordRef = useRef(keyword);\n  keywordRef.current = keyword;",
    "const orderRef = useRef(order);\n  orderRef.current = order;",
  ]) {
    assert.ok(
      collections.includes(live),
      `live panel ref missing: ${live.split("\n")[0]}`,
    );
  }
  const submit =
    /async function handleBatchSubmit\([\s\S]*?\n  \}/.exec(collections)?.[0] ??
    "";
  assert.ok(submit, "handleBatchSubmit missing");
  // Everything the reply must compare against is captured before the await.
  assert.match(
    submit,
    /const submittedItems = \[\.\.\.selectedRef\.current\.values\(\)\];/,
  );
  assert.match(
    submit,
    /const submittedBvids = submittedItems\.map\(\(item\) => item\.bvid\);/,
  );
  assert.match(submit, /const submittedTarget = activeTarget;/);
  assert.match(submit, /const submittedKeyword = keyword;/);
  assert.match(submit, /const submittedOrder = order;/);
  assert.match(
    submit,
    /const stillShowingPanel = \(\) =>\s*activeTargetRef\.current === submittedTarget &&\s*keywordRef\.current === submittedKeyword &&\s*orderRef\.current === submittedOrder;/,
    "reply must compare the submitted panel identity with the displayed one",
  );
  const replyBranch = submit.slice(submit.indexOf("const stillShowingPanel"));
  assert.equal(
    (replyBranch.match(/setSummary\(/g) ?? []).length,
    1,
    "summary written once",
  );
  assert.equal(
    (replyBranch.match(/setFailedItems\(/g) ?? []).length,
    1,
    "failure detail written once",
  );
  const apply =
    /\n      if \(stillShowingPanel\(\)\) \{\s*const failedNote =[\s\S]*?setFailedItems\(result\.failed\);\s*\}/.exec(
      submit,
    )?.[0] ?? "";
  assert.ok(
    apply,
    "summary and failure detail must be gated on the same panel",
  );
  // Only the submitted rows leave the selection; the queue callback still
  // reports the enqueued count after a panel switch.
  assert.match(
    submit,
    /\n      clearSubmittedSelection\(submittedBvids\);\s*onEnqueued\(result\.enqueued\);/,
  );
  assert.doesNotMatch(submit, /clearSelection\(\)/);
  const clear =
    /function clearSubmittedSelection\(bvids: readonly string\[\]\) \{[\s\S]*?\n  \}/.exec(
      collections,
    )?.[0] ?? "";
  assert.ok(clear, "clearSubmittedSelection missing");
  assert.match(
    clear,
    /const current = selectedRef\.current;\s*if \(!bvids\.some\(\(bvid\) => current\.has\(bvid\)\)\) return;/,
  );
  assert.match(
    clear,
    /const next = new Map\(current\);\s*for \(const bvid of bvids\) next\.delete\(bvid\);\s*updateSelected\(next, false\);/,
    "must delete only the submitted bvids from the live selection",
  );
  assert.doesNotMatch(clear, /new Map\(\)/);
  // A late rejection also stays out of the panel the user switched to, while
  // an auth-expired rejection still reconciles the session.
  assert.match(
    submit,
    /if \(stillShowingPanel\(\)\) \{\s*setEnqueueError\(message\);\s*\}\s*if \(isAuthExpiredError\(err\)\) \{\s*onAuthInvalid\(\);\s*\}/,
  );
});

test("-101 keeps a retryable error when auth reconcile reports logged in", () => {
  const folders =
    /const loadFolders = useCallback\(async \(\) => \{[\s\S]*?\n  \}, \[onAuthInvalid\]\);/.exec(
      collections,
    )?.[0] ?? "";
  assert.ok(folders, "loadFolders body present");
  assert.match(
    folders,
    /setFoldersError\(message\);\s*if \(isAuthExpiredError\(err\)\) \{\s*onAuthInvalid\(\);\s*\}/,
    "folder-list -101 must leave an error + retry before reconciling auth",
  );
  const watch =
    /const loadWatchLater = useCallback\([\s\S]*?\n  \}, \[onAuthInvalid, clearSelection, order, keyword\]\);/.exec(
      collections,
    )?.[0] ?? "";
  assert.ok(watch, "loadWatchLater body present");
  assert.match(
    watch,
    /failed = true;\s*setError\(message\);\s*if \(isAuthExpiredError\(err\)\) \{\s*onAuthInvalid\(\);\s*\}/,
    "Watch Later -101 must leave the pane error before reconciling auth",
  );
  const folder =
    /const loadFolderPage = useCallback\([\s\S]*?\n  \);/.exec(collections)?.[0] ??
    "";
  assert.ok(folder, "loadFolderPage body present");
  assert.match(
    folder,
    /failedReqRef\.current = \{ pn, append \};\s*failed = true;\s*if \(append\) \{\s*setMoreError\(message\);\s*\} else \{\s*setError\(message\);\s*\}\s*if \(isAuthExpiredError\(err\)\) \{\s*onAuthInvalid\(\);\s*\}/,
    "folder -101 must leave an error + retry before reconciling auth",
  );
  const submit =
    /async function handleBatchSubmit\([\s\S]*?\n  \}/.exec(collections)?.[0] ??
    "";
  assert.ok(submit, "handleBatchSubmit body present");
  assert.match(
    submit,
    /if \(stillShowingPanel\(\)\) \{\s*setEnqueueError\(message\);\s*\}\s*if \(isAuthExpiredError\(err\)\) \{\s*onAuthInvalid\(\);\s*\}/,
    "enqueue -101 must surface the error before reconciling auth",
  );
});

test("selection-cap notice sits in the sticky batch bar without scrolling the list", () => {
  assert.match(
    collections,
    /<div className="bili-batch-bar">\s*<span>\s*已选 <b>\{selected\.size\}<\/b> 项\s*<\/span>\s*\{selectionNotice && \(\s*<p className="url-hint error" role="alert">\s*\{selectionNotice\}\s*<\/p>\s*\)\}/,
    "the notice must render inside the sticky batch bar",
  );
  assert.equal(
    (collections.match(/\{selectionNotice &&/g) ?? []).length,
    1,
    "one notice instance, always in view while the bar sticks",
  );
  assert.doesNotMatch(
    collections,
    /selectionNoticeRef/,
    "the cap notice no longer needs a scroll target",
  );
  assert.match(
    collections,
    /useEffect\(\(\) => \{\s*const el = enqueueErrorRef\.current;\s*if \(!el\) return;\s*el\.scrollIntoView\(\{ block: "nearest" \}\);[\s\S]{0,200}?revealAboveBatchBar\(el\);\s*\}, \[enqueueError\]\);/,
    "only the enqueue error scrolls; hitting the cap must not jump a long list",
  );
  assert.doesNotMatch(collections, /selectionNotice[^;]{0,120}scrollIntoView/);
});

test("SpaceListView renders the cap notice in its sticky batch bar", () => {
  assert.match(
    space,
    /<div className="space-batch-bar">\s*<span>已选 \{selected\.size\} 个<\/span>\s*\{selectionNotice && \(\s*<p className="url-hint error" role="alert">\s*\{selectionNotice\}\s*<\/p>\s*\)\}/,
    "the notice must render inside the sticky batch bar",
  );
  assert.equal(
    (space.match(/\{selectionNotice &&/g) ?? []).length,
    1,
    "one notice instance, visible wherever the bar sticks",
  );
  assert.doesNotMatch(space, /selectionNoticeRef/);
  assert.doesNotMatch(space, /selectionNotice[^;]{0,120}scrollIntoView/);
});

test("load-more failures render at the load-more slot in the Bilibili lists", () => {
  for (const [name, src] of [
    ["space list", space],
    ["collections workbench", collections],
  ] as const) {
    assert.match(
      src,
      /if \(append\) \{\s*setMoreError\(message\);\s*\} else \{\s*setError\(message\);\s*\}/,
      `${name}: append failures must not reuse the above-list error`,
    );
    assert.ok(
      (src.match(/setMoreError\(null\)/g) ?? []).length >= 2,
      `${name}: load start and list reset must clear a stale load-more error`,
    );
    const listEnd = src.indexOf("</ul>");
    const topError = src.indexOf("{error && (");
    const moreError = src.indexOf("{!loading && moreError && (");
    assert.ok(
      listEnd > 0 && topError > 0 && moreError > 0,
      `${name}: markers missing`,
    );
    assert.ok(topError < listEnd, `${name}: initial error stays above the list`);
    assert.ok(
      moreError > listEnd,
      `${name}: load-more error must render after the list, at the load-more slot`,
    );
    const block = src.slice(moreError, moreError + 420);
    assert.match(block, /className="space-more"/);
    assert.match(block, /\{moreError\}/);
    assert.match(block, /role="alert"/);
    assert.match(block, /重试/);
    assert.match(
      block,
      // SpaceListView retries through its helper; the workbench reuses retryLoad.
      /onClick=\{retryLoad\}|onClick=\{retryFailedRequest\}/,
    );
    assert.match(
      src,
      /\{!loading && !error && !moreError && /,
      `${name}: load-more button must yield its slot to the error block`,
    );
  }
  assert.match(
    space,
    /function retryFailedRequest\(\) \{\s*titleRef\.current\?\.focus\(\{ preventScroll: true \}\);\s*const failed = failedReqRef\.current;\s*void loadPage\(failed\.pn, failed\.append, keyword, order\);\s*\}/,
    "both list retries move focus to the heading before their alert unmounts",
  );
  assert.match(
    space,
    /<h2 className="page-title" tabIndex=\{-1\} ref=\{titleRef\}>/,
    "the space list heading must accept the focus",
  );
  // The append-error slot lives inside the scroll column of the workbench
  // (after the list), matching the YouTube panels.
  assert.match(
    collections,
    /<div className="bili-wb-scroll">[\s\S]*<\/ul>[\s\S]*\{!loading && moreError && \(/,
  );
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
  assert.match(
    api,
    /bilibiliWatchlater: \(order: string, keyword: string\) =>\s*invoke<WatchLaterPage>\("bilibili_watchlater", \{ order, keyword \}\)/,
  );
  assert.match(
    api,
    /invoke<BatchEnqueueResult>\("bilibili_enqueue_batch", \{ args \}\)/,
  );
});
