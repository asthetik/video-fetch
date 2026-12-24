import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join } from "node:path";

const read = (rel: string) =>
  readFileSync(join(import.meta.dirname, "..", rel), "utf8");

const pageTransition = read("components/PageTransition.tsx");
const shellCss = read("styles/shell.css");

// Source guards for the page-switch jitter fix: the transition is opacity-only
// (no page-shell translation), .main reserves the scrollbar gutter, and each
// top-level page keeps its own .main scroll offset across swaps.
test("page switches fade only and remember each page's scroll offset", () => {
  assert.match(
    pageTransition,
    /animate=\{\{ opacity: visible \? 1 : 0 \}\}/,
    "the page shell must fade without vertical translation",
  );
  assert.doesNotMatch(pageTransition, /\by:\s*visible\s*\?/);
  assert.match(
    pageTransition,
    /const savedScrollRef = useRef\(new Map<AppPage, number>\(\)\);/,
  );
  assert.match(
    pageTransition,
    /const captureScroll = useCallback\(\(forPage: AppPage\) => \{\s*const main = shellRef\.current\?\.closest<HTMLElement>\("\.main"\);\s*if \(!main\) \{\s*return;\s*\}[\s\S]{0,260}?savedScrollRef\.current\.set\(forPage, main\.scrollTop\);/,
    "the outgoing page's scrollTop must be captured before the swap",
  );
  assert.match(
    pageTransition,
    /useLayoutEffect\(\(\) => \{[\s\S]{0,320}?const target = savedScrollRef\.current\.get\(displayed\) \?\? 0;[\s\S]{0,240}?main\.scrollTop = target;[\s\S]{0,420}?if \(\s*target > 0 &&\s*!sourceDisplayed &&\s*main\.scrollHeight - main\.clientHeight < target,?\s*\) \{\s*pendingScrollRef\.current = \{ page: displayed, top: target \};\s*\}\s*\}, \[displayed, sourceDisplayed\]\);/,
    "the incoming page must restore its own scroll offset before paint",
  );
  assert.match(
    pageTransition,
    /if \(!visible\) \{\s*captureScroll\(displayed\);\s*if \(displayed !== page\) \{\s*setDisplayed\(page\);\s*\}\s*setVisible\(true\);/,
    "the animated swap must capture the outgoing page's scroll first",
  );
  assert.match(
    pageTransition,
    /if \(reduced\) \{\s*if \(displayed !== page\) \{\s*captureScroll\(displayed\);\s*setDisplayed\(page\);\s*\}\s*setVisible\(true\);/,
    "reduced motion must also capture the outgoing page's scroll",
  );

  const mainRule = /^\.main \{([\s\S]*?)\}/m.exec(shellCss)?.[1] ?? "";
  assert.match(mainRule, /overflow-y: auto;/);
  assert.match(
    mainRule,
    /scrollbar-gutter: stable;/,
    ".main must reserve its custom scrollbar so page height changes cannot shift content",
  );
});

test("a scroll restore clamped by a short first frame waits for the page's content-ready signal", () => {
  assert.match(
    pageTransition,
    /const pendingScrollRef = useRef<\{ page: AppPage; top: number \} \| null>\(null\);/,
  );
  assert.match(
    pageTransition,
    /if \(\s*target > 0 &&\s*!sourceDisplayed &&\s*main\.scrollHeight - main\.clientHeight < target,?\s*\) \{\s*pendingScrollRef\.current = \{ page: displayed, top: target \};\s*\}/,
    "only a target beyond a ready-signalling page's first frame stays pending",
  );
  assert.match(
    pageTransition,
    /!sourceDisplayed &&\s*main\.scrollHeight - main\.clientHeight < target/,
    "source pages that never report readiness must not arm a pending restore",
  );
  assert.match(
    pageTransition,
    /const contentReady = useCallback\(\(\) => \{\s*const pending = pendingScrollRef\.current;\s*if \(!pending \|\| pending\.page !== displayed\) \{\s*return;\s*\}\s*const main = shellRef\.current\?\.closest<HTMLElement>\("\.main"\);\s*pendingScrollRef\.current = null;\s*if \(main\) \{\s*main\.scrollTop = pending\.top;\s*\}\s*\}, \[displayed\]\);/,
    "the content-ready signal must apply the pending offset and clear it",
  );
  assert.match(
    pageTransition,
    /if \(pendingScrollRef\.current\?\.page === forPage\) \{\s*return;\s*\}\s*savedScrollRef\.current\.set\(forPage, main\.scrollTop\);/,
    "leaving before a pending restore lands must not overwrite it with the clamped frame",
  );
  assert.match(
    pageTransition,
    /<PageContentReadyContext\.Provider value=\{contentReady\}>\s*\{children\(displayed\)\}\s*<\/PageContentReadyContext\.Provider>/,
    "the displayed page must receive the readiness signal",
  );
  const history = read("pages/HistoryPage.tsx");
  assert.match(
    history,
    /import \{ usePageContentReady \} from "\.\.\/components\/PageTransition";/,
  );
  assert.match(
    history,
    /const markPageContentReady = usePageContentReady\(\);\s*useLayoutEffect\(\(\) => \{\s*if \(!loading\) \{\s*markPageContentReady\(\);\s*\}\s*\}, \[loading, markPageContentReady\]\);/,
    "HistoryPage must report readiness in a layout effect once the loading line is replaced by the list",
  );
});
