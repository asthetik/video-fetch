import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join } from "node:path";

const SRC = join(import.meta.dirname, "..");
const home = readFileSync(join(SRC, "pages", "HomePage.tsx"), "utf8");
const container = readFileSync(
  join(SRC, "components", "YoutubeCollectionView.tsx"),
  "utf8",
);
const view = readFileSync(
  join(SRC, "components", "YoutubeVideoPanel.tsx"),
  "utf8",
);
const playlists = readFileSync(
  join(SRC, "components", "YoutubePlaylistsPanel.tsx"),
  "utf8",
);
const backTop = readFileSync(
  join(SRC, "components", "BackToTopButton.tsx"),
  "utf8",
);
const dialog = readFileSync(
  join(SRC, "components", "BatchFormatDialog.tsx"),
  "utf8",
);
const api = readFileSync(join(SRC, "lib", "tauri.ts"), "utf8");
const sources = readFileSync(join(SRC, "lib", "sources.ts"), "utf8");
const pagesCss = readFileSync(join(SRC, "styles", "pages.css"), "utf8");

test("HomePage routes YouTube playlist/channel kinds into the collection view", () => {
  assert.match(home, /kind\.kind === "youtube_playlist"/);
  assert.match(home, /kind\.kind === "youtube_channel"/);
  assert.match(home, /kind\.kind === "invalid_youtube_link"/);
  assert.match(home, /<YoutubeCollectionView/);
  assert.match(home, /url: nextUrl\.trim\(\)/);
  assert.match(
    home,
    /kind\.kind === "youtube_channel" \? kind\.channel : undefined/,
  );
  assert.match(home, /kind\.kind === "youtube_channel" \? kind\.tab : undefined/);
  assert.match(home, /channel=\{youtubeCollection\.channel\}/);
  assert.match(home, /initialTab=\{youtubeCollection\.tab\}/);
  assert.match(home, /kind=\{youtubeCollection\.kind\}/);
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

test("channel view renders the tab bar and drills into playlists in place", () => {
  assert.match(container, /YOUTUBE_CHANNEL_TABS\.map/);
  assert.match(container, /role="group" aria-label="频道栏目"/);
  assert.match(container, /aria-pressed=\{tab === id\}/);
  assert.match(container, /data-action="youtube-channel-tab"/);
  assert.match(container, /normalizeChannelTab\(initialTab\)/);
  assert.match(container, /const isChannel = kind === "channel";/);
  assert.match(container, /header="playlist"/);
  assert.match(container, /<YoutubePlaylistsPanel/);
  assert.match(container, /onOpen=\{openPlaylist\}/);
  assert.match(container, /<YoutubeVideoPanel/);
  assert.match(
    container,
    /header=\{drilldown \? "channel-playlist" : "channel-tab"\}/,
  );
  assert.match(container, /onBackToPlaylists=\{backToPlaylists\}/);
  assert.match(container, /drilldown\s*\?\s*playlistUrl\(drilldown\.listId\)\s*:\s*channelTabUrl\(channel \?\? "", tab\)/);
  assert.match(container, /if \(next === tab\) \{\s*\/\/[\s\S]*?if \(drilldown\) \{\s*setEntered\(null\);\s*\}\s*return;\s*\}/);
  // A new list identity restarts at the top of the `.main` scroller.
  assert.match(container, /scroller\.scrollTop = 0;/);
  assert.match(container, /closest<HTMLElement>\("\.main"\)/);
  assert.match(container, /\}, \[listKey\]\);/);
});

test("playlist drill-in and return hand focus to the replaced panel instead of body", () => {
  // The activated playlist row / back button unmounts with its panel when
  // `listKey` changes; without a handoff focus falls to <body>.
  assert.match(
    container,
    /const pendingFocusRef = useRef<"panel-heading" \| "playlists-tab" \| null>\(/,
  );
  const open =
    /function openPlaylist\(playlist: YoutubePlaylistItem\) \{([\s\S]*?)\n  \}/.exec(
      container,
    )?.[1] ?? "";
  assert.match(open, /pendingFocusRef\.current = "panel-heading";/);
  assert.match(open, /setEntered\(\{ listId: playlist\.list_id, title: playlist\.title \}\);/);
  const back =
    /function backToPlaylists\(\) \{([\s\S]*?)\n  \}/.exec(container)?.[1] ?? "";
  assert.match(back, /pendingFocusRef\.current = "playlists-tab";/);
  assert.match(back, /setEntered\(null\);/);
  const effect =
    /useLayoutEffect\(\(\) => \{\s*const pending = pendingFocusRef\.current;[\s\S]*?\}, \[listKey\]\);/.exec(
      container,
    )?.[0] ?? "";
  assert.ok(effect, "focus handoff layout effect must key on the list identity");
  assert.match(effect, /pendingFocusRef\.current = null;/);
  assert.match(
    effect,
    /querySelector<HTMLButtonElement>\(\s*'\[data-action="youtube-channel-tab"\]\[data-tab="playlists"\]',\s*\)\s*\?\.focus\(\{ preventScroll: true \}\);/,
  );
  assert.match(
    effect,
    /querySelector<HTMLElement>\("\.space-header \.page-title"\)\s*\?\.focus\(\{ preventScroll: true \}\);/,
  );
  // Initial mount has no pending handoff, so the page does not steal focus.
  assert.match(effect, /if \(!pending\) return;/);
});

test("playlists tab lists playlist references through youtube_list_playlists", () => {
  assert.match(
    playlists,
    /const backendRequestId = await api\.nextResolveId\(\);\s*if \(requestIdRef\.current !== requestId\) return;\s*const result = await api\.youtubeListPlaylists\(\s*channelTabUrl\(channel, "playlists"\),\s*page,\s*backendRequestId,\s*\);/,
    "playlist pages must carry the backend request id allocated before dispatch",
  );
  assert.match(playlists, /data-action="youtube-playlist-row"/);
  assert.match(playlists, /key=\{item\.list_id\}/);
  assert.match(playlists, /<CoverThumb src=\{item\.cover\} \/>/);
  assert.match(playlists, /该频道暂无播放列表/);
  assert.match(playlists, /!loading && !error && items\.length === 0 && !hasMore &&/);
  assert.match(playlists, /<span className="space-row-main">/);
  assert.match(playlists, /<span className="space-title">\{item\.title\}<\/span>/);
  assert.match(playlists, /正在获取播放列表…/);
  assert.match(playlists, /if \(requestIdRef\.current !== requestId\) return;/);
  assert.match(playlists, /requestIdRef\.current \+= 1;/);
  assert.match(playlists, /if \(inFlightRef\.current\) return;/);
  assert.match(playlists, /failedReqRef\.current = \{ page, append \};/);
  assert.match(playlists, /onUploaderRef\.current\?\.\(result\.uploader\)/);
  assert.match(playlists, /<BackToTopButton active=\{active\} \/>/);
  assert.match(playlists, /加载更多（已加载/);
});

test("playlists header hides the zero count until the first page settles", () => {
  // While the first request is in flight or failed, `total` stays null;
  // rendering "已加载 0 个播放列表" would misread as an empty tab.
  assert.match(
    playlists,
    /const showCount =\s*items\.length > 0 \|\| total !== null \|\| \(!loading && !error\);/,
  );
  assert.match(
    playlists,
    /\{showCount && \(\s*<div className="space-header">\s*<h2 className="page-title" tabIndex=\{-1\} ref=\{titleRef\}>\s*\{total !== null\s*\? `共 \$\{total\} 个播放列表`\s*: `已加载 \$\{items\.length\} 个播放列表`\}\s*<\/h2>\s*<\/div>\s*\)\}/,
  );
  assert.equal(
    (playlists.match(/<div className="space-header">/g) ?? []).length,
    1,
    "the header must be gated, not rendered unconditionally",
  );
});

test("load-more failures render at the load-more position, not above the list", () => {
  for (const [name, src] of [
    ["video panel", view],
    ["playlists panel", playlists],
  ] as const) {
    const loadPage =
      /const loadPage = useCallback\([\s\S]*?\n  \);/.exec(src)?.[0] ?? "";
    assert.ok(loadPage, `${name}: loadPage missing`);
    // Append failures get their own state so the top error only covers the
    // first page (which replaces the list).
    assert.match(
      loadPage,
      /if \(append\) \{\s*setMoreError\(message\);\s*\} else \{\s*setError\(message\);\s*\}/,
      `${name}: append failures must not reuse the above-list error`,
    );
    const listEnd = src.indexOf("</ul>");
    const topError = src.indexOf("{error && (");
    const moreError = src.indexOf("{!loading && moreError && (");
    assert.ok(listEnd > 0 && topError > 0 && moreError > 0, `${name}: markers missing`);
    assert.ok(topError < listEnd, `${name}: initial error stays above the list`);
    assert.ok(
      moreError > listEnd,
      `${name}: load-more error must render after the list, at the load-more slot`,
    );
    const moreBlock = src.slice(moreError, moreError + 500);
    assert.match(moreBlock, /className="space-more"/);
    assert.match(moreBlock, /\{moreError\}/);
    assert.match(moreBlock, /重试/);
    assert.match(moreBlock, /onClick=\{retryFailedRequest\}/);
    // The load-more button yields the slot to the error block.
    assert.match(
      src,
      /\{!loading && !error && !moreError && hasMore && \(/,
      `${name}: load-more button must hide while the append error is shown`,
    );
    assert.match(
      src,
      /function retryFailedRequest\(\) \{\s*if \(titleRef\.current === null\) \{\s*pendingRetryFocusRef\.current = true;\s*\} else \{\s*titleRef\.current\.focus\(\{ preventScroll: true \}\);\s*\}\s*const failed = failedReqRef\.current;\s*void loadPage\(failed\.page, failed\.append\);\s*\}/,
      `${name}: retry must re-issue the exact failed request behind the focus hand-off`,
    );
  }
});

test("video panel loads and enqueues through the backend APIs", () => {
  assert.match(view, /api\.youtubeListVideos\(url, page, backendRequestId\)/);
  assert.match(view, /api\.youtubeEnqueueBatch\(\{/);
  assert.match(view, /video_id: item\.video_id/);
  assert.match(view, /if \(requestIdRef\.current !== requestId\) return;/);
  assert.match(view, /requestIdRef\.current \+= 1;/);
  assert.match(
    view,
    /const backendRequestId = await api\.nextResolveId\(\);\s*if \(requestIdRef\.current !== requestId\) return;\s*const result = await api\.youtubeListVideos\(url, page, backendRequestId\);\s*if \(requestIdRef\.current !== requestId\) return;\s*pageRef\.current = page;\s*setError\(null\);/,
    "list pages must allocate the backend request id before dispatch",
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
  assert.match(view, /data-action="youtube-back-to-playlists"/);
  assert.match(view, /返回播放列表/);
  assert.match(
    view,
    /const showCount =\s*items\.length > 0 \|\| total !== null \|\| \(!loading && !error\);/,
  );
  assert.match(view, /onUploaderRef\.current\?\.\(result\.uploader\)/);
  assert.match(view, /toggleCollectionSelection\(selectedRef\.current, item\)/);
  assert.match(view, /toggleVisibleCollectionSelection\(/);
  assert.match(view, /updateSelected\(result\.selected, result\.limited\)/);
});

test("back-to-top appears past the threshold and clears the measured obstructions", () => {
  assert.match(
    backTop,
    /import \{\s*BACK_TOP_EDGE_OFFSET_PX,\s*UPDATE_PROMPT_CHANGE_EVENT,\s*backTopBottomPx,\s*batchBarFor,\s*promptCardFor,\s*shouldShowBackTop,\s*\} from "\.\.\/lib\/backTop";/,
  );
  assert.match(backTop, /button\?\.closest<HTMLElement>\("\.main"\)/);
  assert.match(backTop, /const bar = batchBarFor\(button\);/);
  assert.match(
    backTop,
    /backTopBottomPx\(window\.innerHeight, \[\s*bar\?\.getBoundingClientRect\(\),\s*prompt\?\.getBoundingClientRect\(\),\s*\]\)/,
  );
  assert.match(
    backTop,
    /const nextPrompt = promptCardFor\(\);\s*if \(nextPrompt !== prompt\) \{\s*if \(prompt\) observer\?\.unobserve\(prompt\);\s*prompt = nextPrompt;\s*if \(prompt\) observer\?\.observe\(prompt\);\s*\}/,
  );
  assert.match(backTop, /window\.addEventListener\(UPDATE_PROMPT_CHANGE_EVENT, update\);/);
  assert.match(backTop, /window\.removeEventListener\(UPDATE_PROMPT_CHANGE_EVENT, update\);/);
  assert.match(backTop, /const nextVisible = shouldShowBackTop\(scroller\.scrollTop\);/);
  assert.match(
    backTop,
    /if \(!nextVisible && document\.activeElement === button\) \{\s*focusViewHeading\(button\);\s*\}/,
  );
  assert.match(
    backTop,
    /\.closest<HTMLElement>\(\s*"\.bilibili-workbench, \.space-list-block",?\s*\)/,
  );
  assert.match(
    backTop,
    /\.querySelector<HTMLElement>\(\s*"\.bili-wb-title, \.space-header \.page-title",?\s*\)/,
  );
  assert.match(backTop, /heading\.focus\(\{ preventScroll: true \}\)/);
  assert.match(
    backTop,
    /scroller\.scrollTo\(\{ top: 0, behavior: reduce \? "auto" : "smooth" \}\)/,
  );
  // Headings that receive the handoff focus must accept programmatic focus.
  assert.match(container, /<h2 className="page-title" tabIndex=\{-1\}>/);
  assert.match(playlists, /<h2 className="page-title" tabIndex=\{-1\} ref=\{titleRef\}>/);
  assert.match(view, /<h2 className="page-title" tabIndex=\{-1\} ref=\{titleRef\}>/);
  assert.match(
    backTop,
    /button\.style\.bottom =\s*bottom > BACK_TOP_EDGE_OFFSET_PX \? `\$\{bottom\}px` : "";/,
  );
  assert.match(backTop, /scroller\.addEventListener\("scroll", update, \{ passive: true \}\)/);
  assert.match(backTop, /scroller\.removeEventListener\("scroll", update\)/);
  assert.match(backTop, /new ResizeObserver\(update\)/);
  assert.match(backTop, /observer\?\.observe\(scroller\)/);
  assert.match(backTop, /if \(bar\) \{\s*observer\?\.observe\(bar\);\s*\}/);
  assert.match(backTop, /observer\?\.disconnect\(\)/);
  assert.match(backTop, /prefers-reduced-motion: reduce/);
  assert.match(backTop, /aria-label="回到顶部"/);
  assert.match(backTop, /ArrowUpToLine/);
  assert.match(backTop, /hidden=\{!visible\}/);
  assert.match(backTop, /setVisible\(false\)/);
  assert.match(view, /<BackToTopButton active=\{active\} lifted=\{selected\.size > 0\} \/>/);
  assert.match(pagesCss, /\.back-top \{\s*position: fixed;/);
  assert.match(pagesCss, /\.back-top\[hidden\] \{\s*display: none;\s*\}/);
});

test("playlist row separators survive the space-row last-child rule", () => {
  assert.match(
    pagesCss,
    /\.space-list > li > \.space-row-button \{\s*border-bottom: 0\.5px solid var\(--border-l2\);\s*\}/,
  );
  assert.match(
    pagesCss,
    /\.space-list > li:last-child > \.space-row-button \{\s*border-bottom: none;\s*\}/,
  );
});

test("playlist rows show an inset keyboard focus ring inside the clipped list", () => {
  // .space-list clips overflow, so the global outline (+2px offset) is cut
  // off at the list's edges; the row draws its ring inset like .part.
  assert.match(pagesCss, /\.space-list \{[^}]*overflow: hidden;/);
  assert.match(
    pagesCss,
    /\.space-row-button:focus-visible \{\s*outline-offset: -2px;\s*\}/,
  );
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
  assert.match(
    api,
    /invoke<YoutubeListPage>\("youtube_list_videos", \{ url, page, requestId \}\)/,
  );
  assert.match(
    api,
    /invoke<YoutubePlaylistPage>\("youtube_list_playlists", \{\s*url,\s*page,\s*requestId,\s*\}\)/,
  );
  assert.match(
    api,
    /invoke<SpacePage>\("space_list_videos", \{\s*mid,\s*pn,\s*keyword,\s*order,\s*requestId,\s*\}\)/,
  );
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
