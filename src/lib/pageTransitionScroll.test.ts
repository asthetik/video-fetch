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
    /const captureScroll = useCallback\(\(forPage: AppPage\) => \{\s*const main = shellRef\.current\?\.closest<HTMLElement>\("\.main"\);\s*if \(main\) \{\s*savedScrollRef\.current\.set\(forPage, main\.scrollTop\);/,
    "the outgoing page's scrollTop must be captured before the swap",
  );
  assert.match(
    pageTransition,
    /useLayoutEffect\(\(\) => \{\s*const main = shellRef\.current\?\.closest<HTMLElement>\("\.main"\);\s*if \(!main\) return;\s*main\.scrollTop = savedScrollRef\.current\.get\(displayed\) \?\? 0;\s*\}, \[displayed\]\);/,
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
