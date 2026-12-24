import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join } from "node:path";

// The logs page shipped a local formatBytes capped at MB (log files grow
// past that; a 2 GB log rendered as "2048.0 MB") while the shared
// src/lib/format.ts already covers B..TB. And the log viewer had no way
// back to the bottom once you scrolled up in a live log. Node tests cannot
// mount React/DOM, so both are pinned in source + CSS.
const PAGE = join(import.meta.dirname, "..", "pages", "LogsPage.tsx");
const CSS = join(import.meta.dirname, "..", "styles", "pages.css");
const SHELL = join(import.meta.dirname, "..", "styles", "shell.css");
const APP = join(import.meta.dirname, "..", "App.tsx");
const page = readFileSync(PAGE, "utf8");
const css = readFileSync(CSS, "utf8");
const shell = readFileSync(SHELL, "utf8");
const app = readFileSync(APP, "utf8");

test("log file sizes use the shared B..TB formatBytes", () => {
  assert.doesNotMatch(
    page,
    /function formatBytes/,
    "the local MB-capped copy must go; it hides GB-scale files behind MB numbers",
  );
  assert.match(
    page,
    /import \{ formatBytes \} from "\.\.\/lib\/format";/,
    "sizes come from the shared formatter (GB/TB tiers included)",
  );
  assert.match(
    page,
    /formatBytes\(f\.size\)/,
    "the file select still renders each size",
  );
});

test("the log viewer offers a jump-to-bottom control", () => {
  assert.match(
    page,
    /data-action="logs-jump-bottom"/,
    "the viewer must render a jump-to-bottom button",
  );
  assert.match(
    page,
    /回到底部/,
    "the button labels itself 回到底部",
  );
  assert.match(
    page,
    /scrollHeight - el\.scrollTop - el\.clientHeight > SCROLL_BOTTOM_THRESHOLD_PX/,
    "visibility is derived from distance to the bottom",
  );
  assert.match(
    page,
    /\[lines, updateJumpVisibility\]/,
    "line-list changes must recompute visibility, or the button goes stale after a refresh",
  );
});

test("the jump wiring is pinned end to end", () => {
  assert.match(
    page,
    /ref=\{logViewRef\}/,
    "the scroll container must be the measured element",
  );
  assert.match(
    page,
    /onScroll=\{updateJumpVisibility\}/,
    "scrolling is what toggles the button; without the handler it never appears",
  );
  assert.match(
    page,
    /el\.scrollTop = el\.scrollHeight;/,
    "the click must actually scroll to the bottom",
  );
  assert.match(
    page,
    /new ResizeObserver\(\(\) => updateJumpVisibility\(\)\)/,
    "a resize changes clientHeight without a scroll event; the observer keeps the button honest",
  );
});

test("the jump button floats over the viewer", () => {
  assert.match(
    css,
    /\.logs-viewer \{[\s\S]{0,400}?position: relative;/,
    "the viewer is the button's positioning context",
  );
  assert.match(
    css,
    /\.logs-jump-bottom \{[\s\S]{0,200}?position: absolute;/,
    "the button floats inside the viewer instead of shifting the layout",
  );
});

test("log rows carry their level class for message coloring", () => {
  assert.match(page, /className=\{`log-line \$\{level\}`\}/);
  assert.match(
    page,
    /className="log-time" title=\{parts\.timestamp\}[\s\S]{0,80}?\{logTimeLabel\(parts\.timestamp\)\}/,
    "rows show the compact timestamp with the full timestamp kept in a tooltip",
  );
  assert.match(
    page,
    /className="logs-line-count"[\s\S]{0,120}?最近 \{lines\.length\} 行/,
    "the toolbar names the loaded tail count, not a file total that truncation would falsify",
  );
  assert.doesNotMatch(
    page,
    /logs-line-count">\s*\{lines\.length\} 行/,
    "a bare N 行 label would claim the capped tail is the whole file",
  );
  assert.match(
    page,
    /className="log-msg" title=\{parts\.message\}/,
    "log messages keep the full text in a tooltip",
  );
});

test("switching log files drops the previous file's lines and count until the new tail lands", () => {
  assert.match(
    page,
    /const lines =\s*tail !== null && tail\.file === selected \? tail\.lines : NO_LINES;/,
    "lines must be derived against the selected file so a switch renders the new file immediately, not the previous tail",
  );
  assert.match(
    page,
    /const loadingTail =\s*selected !== "" && \(tail === null \|\| tail\.file !== selected\);/,
  );
  assert.match(
    page,
    /if \(!cancelled\) setTail\(\{ file: selected, lines: next \}\);/,
    "a tail response is stored with the file it was read for so late responses cannot label another file",
  );
  assert.match(
    page,
    /\{loadingTail \? \(\s*<p className="logs-viewer-empty">加载中…<\/p>/,
    "the viewer shows a loading line instead of empty-state copy while the new tail is in flight",
  );
  assert.match(
    page,
    /\{selected && !loadingTail && \(/,
    "the line-count stat hides until the selected file's tail has loaded",
  );
});

test("closing the clear-logs confirmation returns focus to its trigger", () => {
  assert.match(page, /const clearButtonRef = useRef<HTMLButtonElement>\(null\);/);
  assert.match(
    page,
    /data-action="clear-logs"[\s\S]{0,80}?ref=\{clearButtonRef\}/,
  );
  assert.match(
    page,
    /<ConfirmDialog\s+open=\{confirmOpen\}\s+opener=\{clearButtonRef\.current\}/,
    "the clear dialog takes an explicit opener so dismissing it cannot strand focus on body",
  );
});

test("long log messages wrap instead of truncating", () => {
  assert.match(
    css,
    /\.log-msg \{[\s\S]{0,300}?white-space: pre-wrap;/,
    "single-line ellipsis hid long errors and stack lines from keyboard/touch users",
  );
});

test("the log view can shrink inside the fixed-height logs wrapper", () => {
  assert.match(
    css,
    /\.log-view \{[\s\S]{0,300}?min-height: 0;/,
    "a 240px floor lets short windows clip the log view under overflow: hidden",
  );
});

test("the logs wrapper fixes the page height so the viewer scrolls internally", () => {
  assert.match(
    app,
    /page-\$\{p\}/,
    "the page wrapper must carry the page-specific class",
  );
  assert.match(
    shell,
    /\.page\.global\.page-logs \{[\s\S]{0,120}?height: 100%;/,
    "without a fixed wrapper height a long log grows the .main scroller and the jump button never appears",
  );
});
