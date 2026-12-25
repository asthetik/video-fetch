import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join } from "node:path";

// The history page rendered every finished row at once — thousands of rows
// meant thousands of DOM nodes on one filter keystroke. The list now renders
// in bounded batches with a 显示更多 expander, the window resets when the
// filter scope changes, and the toolbar sticks to the viewport so the filters
// stay reachable deep into the list. Node tests cannot mount React, so the
// wiring is pinned in source.
const PAGE = join(import.meta.dirname, "..", "pages", "HistoryPage.tsx");
const CSS = join(import.meta.dirname, "..", "styles", "pages.css");
const page = readFileSync(PAGE, "utf8");
const css = readFileSync(CSS, "utf8");

test("the finished list renders in bounded batches", () => {
  assert.match(
    page,
    /const HISTORY_RENDER_BATCH = 100;/,
    "the first batch is 100 rows",
  );
  assert.match(
    page,
    /const shownFinished = useMemo\(\s*\(\) =>\s*finished\.slice\(0, renderLimit\)/,
    "the window is a slice of the full filtered list",
  );
  assert.match(
    page,
    /groupHistoryByDate\(shownFinished, \{ allJobs \}\)/,
    "grouping must consume the windowed slice while batch aggregates and classification read the raw list (paused rows included)",
  );
  assert.match(
    page,
    /data-action="history-load-more"/,
    "a 显示更多 control must expose the rest of the list",
  );
  assert.match(
    page,
    /onClick=\{\(\) => \{\s*const next = renderLimit \+ 200;\s*lastRenderLimit = next;\s*setRenderLimit\(next\);\s*\}\}/,
    "the expander widens the window by 200 rows per click and remembers the new width",
  );
});

test("the widened render window survives the page remount", () => {
  // The page remounts on every switch, so a fresh useState(100) clamped a
  // restored scroll offset past the first window to the window end.
  assert.match(
    page,
    /let lastRenderLimit = HISTORY_RENDER_BATCH;/,
    "the last window width must live at module scope, outside the remounted component",
  );
  assert.match(
    page,
    /const \[renderLimit, setRenderLimit\] = useState\(lastRenderLimit\);/,
    "a remount must start from the remembered width, not the first batch",
  );
  // The filter-scope reset stays component-local: a remounted page starts
  // unfiltered, so the reset must not write the remembered width back to 100.
  const reset = page.match(
    /if \(prevScopeRef\.current !== filterScope\) \{[\s\S]*?\n  \}/,
  );
  assert.ok(reset, "the filter-scope reset block must exist");
  assert.doesNotMatch(
    reset[0],
    /lastRenderLimit =/,
    "the filter-scope reset must not shrink the remembered window",
  );
});

test("changing the filter scope resets the window during render", () => {
  assert.match(
    page,
    /const prevScopeRef = useRef\(filterScope\);\n  if \(prevScopeRef\.current !== filterScope\) \{\n    prevScopeRef\.current = filterScope;\n    setRenderLimit\(HISTORY_RENDER_BATCH\);\n  \}/,
    "the reset must happen during render (prev-value compare): a late effect would paint the full list for a frame after the window was widened",
  );
});

test("the history toolbar sticks to the viewport", () => {
  assert.match(
    css,
    /\.history-toolbar \{[\s\S]{0,400}?top: 0;/,
    "the toolbar must pin to the top of the scrolling page",
  );
  assert.match(
    css,
    /\.history-toolbar \{[\s\S]{0,400}?background: var\(--bg-base\);/,
    "an opaque page-background fill keeps rows from showing through the pinned bar",
  );
});
