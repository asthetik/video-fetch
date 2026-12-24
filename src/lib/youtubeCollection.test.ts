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
  assert.match(container, /onBackToPlaylists=\{\(\) => setEntered\(null\)\}/);
  assert.match(container, /drilldown\s*\?\s*playlistUrl\(drilldown\.listId\)\s*:\s*channelTabUrl\(channel \?\? "", tab\)/);
  assert.match(container, /if \(next === tab\) \{\s*\/\/[\s\S]*?if \(drilldown\) \{\s*setEntered\(null\);\s*\}\s*return;\s*\}/);
  // A new list identity restarts at the top of the `.main` scroller.
  assert.match(container, /scroller\.scrollTop = 0;/);
  assert.match(container, /closest<HTMLElement>\("\.main"\)/);
  assert.match(container, /\}, \[listKey\]\);/);
});

test("playlists tab lists playlist references through youtube_list_playlists", () => {
  assert.match(
    playlists,
    /api\.youtubeListPlaylists\(\s*channelTabUrl\(channel, "playlists"\),\s*page,\s*\)/,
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

test("video panel loads and enqueues through the backend APIs", () => {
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

test("back-to-top appears past the threshold and clears the measured batch bar", () => {
  assert.match(
    backTop,
    /import \{ batchBarFor, liftedBottomPx, shouldShowBackTop \} from "\.\.\/lib\/backTop";/,
  );
  assert.match(backTop, /button\?\.closest<HTMLElement>\("\.main"\)/);
  assert.match(backTop, /const bar = batchBarFor\(button\);/);
  assert.match(
    backTop,
    /liftedBottomPx\(window\.innerHeight, bar\.getBoundingClientRect\(\)\.top\)/,
  );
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
  assert.match(playlists, /<h2 className="page-title" tabIndex=\{-1\}>/);
  assert.match(view, /<h2 className="page-title" tabIndex=\{-1\}>/);
  assert.match(
    backTop,
    /button\.style\.bottom = bar\s*\?\s*`\$\{liftedBottomPx\(window\.innerHeight, bar\.getBoundingClientRect\(\)\.top\)\}px`\s*:\s*"";/,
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
    /invoke<YoutubePlaylistPage>\("youtube_list_playlists", \{ url, page \}\)/,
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
