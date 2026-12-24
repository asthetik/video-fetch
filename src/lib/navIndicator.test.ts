import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join } from "node:path";

// Guards the sidebar navigation against the regressions the top-bar guard
// used to cover, in its new shell-C form:
//
// 1. The selected row must paint the same quiet fill as hover (harness main
//    sidebar: the #ebeef2 selected row is settings-only) — not a brighter
//    accent that would make selection shout.
// 2. Reduced motion must cover `.nav-item.active` too: it sets its own
//    transition, so listing only `.nav-item` leaves the active row fading.
// 3. Collapsing changes the sidebar width (180 ↔ 56) and nothing else: the
//    pages stay mounted (App wires every source unconditionally).
const SHELL_CSS = join(import.meta.dirname, "..", "styles", "shell.css");
const css = readFileSync(SHELL_CSS, "utf8").replace(/\/\*[\s\S]*?\*\//g, "");
const TOKENS_CSS = join(import.meta.dirname, "..", "styles", "tokens.css");
const tokens = readFileSync(TOKENS_CSS, "utf8").replace(/\/\*[\s\S]*?\*\//g, "");
const APP_TSX = join(import.meta.dirname, "..", "App.tsx");
const app = readFileSync(APP_TSX, "utf8");

function cssBlock(source: string, selector: string): string {
  // The selector has to be a whole member of a top-level rule's selector
  // list. A substring search finds `.nav-item` inside `.nav-item.active`.
  let depth = 0;
  let ruleStart = 0;
  for (let i = 0; i < source.length; i++) {
    const ch = source[i];
    if (ch === "{") {
      const wanted =
        depth === 0 &&
        source
          .slice(ruleStart, i)
          .split(",")
          .some((part) => part.trim() === selector);
      depth++;
      if (!wanted) continue;
      let end = i + 1;
      let inner = 1;
      while (end < source.length && inner > 0) {
        if (source[end] === "{") inner++;
        else if (source[end] === "}") inner--;
        end++;
      }
      assert.equal(inner, 0, `unterminated ${selector} block`);
      return source.slice(i + 1, end - 1);
    }
    if (ch === "}") {
      depth--;
      if (depth === 0) ruleStart = i + 1;
    }
  }
  throw new Error(`no top-level ${selector} rule in the stylesheet`);
}

function mediaBlocks(source: string): string[] {
  const blocks: string[] = [];
  let from = 0;
  for (;;) {
    const at = source.indexOf("@media", from);
    if (at === -1) return blocks;
    const open = source.indexOf("{", at);
    assert.notEqual(open, -1, "unterminated @media prelude");
    let depth = 1;
    let end = open + 1;
    while (end < source.length && depth > 0) {
      if (source[end] === "{") depth++;
      else if (source[end] === "}") depth--;
      end++;
    }
    assert.equal(depth, 0, "unterminated @media block");
    blocks.push(source.slice(open + 1, end - 1));
    from = end;
  }
}

test(".nav-item.active paints the same quiet fill as hover", () => {
  assert.match(
    cssBlock(css, ".nav-item:hover"),
    /background:\s*var\(--hover\)/,
    "hover must use the hover token",
  );
  assert.match(
    cssBlock(css, ".nav-item.active"),
    /background:\s*var\(--hover\)/,
    ".nav-item.active must share the hover fill (harness main sidebar selection)",
  );
});

test("the old travelling top-bar indicator is gone", () => {
  for (const dead of [".nav-btn", ".nav-indicator", ".app-header", ".app-nav"]) {
    assert.equal(css.includes(dead), false, `${dead} belongs to the removed top bar`);
  }
  assert.equal(app.includes("nav-indicator"), false, "App.tsx still renders the removed indicator");
  assert.equal(app.includes("app-header"), false, "App.tsx still renders the removed top bar");
});

test("sidebar width is 180px expanded and 56px collapsed (80px on macOS), with no narrow-width override", () => {
  const app = cssBlock(css, ".app");
  assert.match(app, /--sidebar-w:\s*180px;/);
  assert.match(app, /--sidebar-rail-w:\s*56px;/);
  assert.match(
    cssBlock(css, "html.is-macos .app"),
    /--sidebar-rail-w:\s*80px;/,
    "macOS widens the collapsed rail to hold the native traffic lights",
  );
  assert.match(cssBlock(css, ".sidebar"), /width:\s*var\(--sidebar-w\);/);
  assert.match(
    cssBlock(css, ".sidebar.collapsed"),
    /width:\s*var\(--sidebar-rail-w\);/,
  );
  assert.doesNotMatch(
    css,
    /\.sidebar\s*\{\s*width:\s*236px;/,
    "180px is already compact; the old <=960px 236px override is gone",
  );
});

test("no media query overrides the sidebar width", () => {
  for (const block of mediaBlocks(css)) {
    assert.doesNotMatch(
      block,
      /\.sidebar(?:\s*,[^{}]*)?\s*\{[^}]*\bwidth\s*:/,
      "the sidebar keeps 180px at every viewport width",
    );
  }
});

test("sidebar collapse phases the fade, rail swap and 300ms slide", () => {
  assert.match(
    cssBlock(css, ".app"),
    /--sidebar-motion:\s*width 0\.3s var\(--ease\);/,
    "the shared motion stays on the sidebar so the titlebar plate can match it",
  );
  const sidebar = cssBlock(css, ".sidebar");
  assert.match(sidebar, /overflow:\s*hidden;/);
  assert.match(sidebar, /transition:\s*var\(--sidebar-motion\);/);
  const inner = cssBlock(css, ".sidebar-inner");
  assert.match(
    inner,
    /width:\s*var\(--sidebar-w\);/,
    "expanded content holds its expanded width while it fades inside the sliding column",
  );
  assert.match(inner, /padding:\s*0 8px 6px;/);
  assert.match(
    cssBlock(css, ".sidebar-inner:not(.rail) > *"),
    /animation:\s*wide-in 200ms/,
    "expanding brings the wide content back with a 200ms fade-in",
  );
  const fading = cssBlock(css, ".sidebar-inner.fading");
  assert.match(fading, /opacity:\s*0;/);
  assert.match(fading, /transition:\s*opacity 150ms/);
  const rail = cssBlock(css, ".sidebar-inner.rail");
  assert.match(rail, /width:\s*var\(--sidebar-rail-w\);/);
  assert.match(rail, /padding:\s*0 10px 6px;/);
  for (const selector of [
    ".new-task > svg",
    ".nav-item > svg",
    ".sidebar-inner.rail .new-task > svg",
    ".sidebar-inner.rail .nav-item > svg",
  ]) {
    assert.match(
      cssBlock(css, selector),
      /width:\s*20px;\s*height:\s*20px;/,
      `${selector} draws 20px sidebar icons`,
    );
  }
  const railItem = cssBlock(css, ".sidebar-inner.rail .nav-item");
  assert.match(railItem, /padding:\s*0;/);
  assert.match(
    railItem,
    /justify-content:\s*center;/,
    "rail nav rows clear the expanded padding so 20px icons center in the 36px control",
  );
  const sidebarIconSizing = [...css.matchAll(/([^{}]+)\{([^{}]*)\}/g)]
    .filter(([, selector, body]) => {
      const trimmed = selector.trim();
      return (
        (/(?:^|\s)(?:\.sidebar-inner(?:\.rail)?\s+)?(?:\.new-task|\.nav-item)\s*>\s*svg$/.test(
          trimmed,
        ) ||
          trimmed.endsWith(".nav-glyph")) &&
        /(?:^|;)\s*(?:width|height)\s*:/.test(body)
      );
    })
    .map(([, selector]) => selector.trim())
    .sort();
  assert.deepEqual(
    sidebarIconSizing,
    [
      ".nav-item > svg",
      ".new-task > svg",
      ".sidebar-inner.rail .nav-item > svg",
      ".sidebar-inner.rail .new-task > svg",
    ],
    "sidebar icon sizes come only from these four rules, all at 20px",
  );
  assert.match(
    cssBlock(css, ".sidebar-toggle"),
    /padding:\s*0;/,
    "the sidebar toggle clears the UA button padding so its 20px icon fits the 28px button",
  );
  assert.match(
    cssBlock(css, ".sidebar-inner.rail-in > *"),
    /animation:\s*rail-in 150ms/,
  );
  assert.match(
    cssBlock(css, ".sidebar-inner.rail-in > .foot-area"),
    /animation-name:\s*rail-fade-in;/,
  );
  for (const key of ["wide-in", "rail-in", "rail-fade-in"]) {
    assert.ok(css.includes(`@keyframes ${key}`), `missing @keyframes ${key}`);
  }
  const railInFrom =
    /@keyframes rail-in\s*\{\s*from\s*\{([^}]*)\}/.exec(css)?.[1] ?? "";
  assert.match(railInFrom, /opacity:\s*0;/, "rail-in fades in from transparent");
  assert.match(
    railInFrom,
    // calc() requires whitespace around +; \s+ keeps the guard from accepting
    // the invalid calc(var(--sidebar-rail-w) / 2 +18px) form.
    /translateX\(\s*calc\(\s*var\(--sidebar-rail-w\)\s*\/\s*2\s+\+\s+18px\s*\)\s*\)/,
    "rail-in starts the centered 36px column with its left edge on the rail's right edge (46px at 56px, 58px at the macOS 80px rail)",
  );
  // Vertical anchors mirror the expanded layout: new-task centre 72, first nav
  // centre 122, footer bottom-pinned with the same 6px foot.
  assert.match(
    cssBlock(css, ".sidebar-inner.rail .new-task-row"),
    /margin:\s*-2px 0 14px;/,
  );
  assert.match(cssBlock(css, ".sidebar-inner.rail .nav"), /padding:\s*0 0 8px;/);
  assert.match(cssBlock(css, ".sidebar-inner.rail .logo-row"), /padding:\s*0;/);
});

test("Sidebar swaps to the rail layout at the 150ms fade settle", () => {
  const sidebar = readFileSync(
    join(import.meta.dirname, "..", "components", "Sidebar.tsx"),
    "utf8",
  );
  assert.match(sidebar, /const COLLAPSE_SETTLE_MS = 150;/);
  assert.match(sidebar, /const wide = !collapsed \|\| !settled;/);
  assert.match(sidebar, /"rail-in"/);
  assert.match(sidebar, /"fading"/);
  assert.match(sidebar, /prefers-reduced-motion: reduce/);
  assert.match(
    sidebar,
    /useLayoutEffect\(\(\) => \{[\s\S]{0,120}?if \(!collapsed\) \{[\s\S]{0,120}?setSettled\(false\);/,
    "the settle timer must run before paint so reduced motion swaps without a clipped expanded frame",
  );
  assert.match(
    sidebar,
    /window\.setTimeout\(\(\) => setSettled\(true\), COLLAPSE_SETTLE_MS\);/,
  );
  assert.match(sidebar, /return \(\) => window\.clearTimeout\(timer\);/);
  assert.match(sidebar, /const animateRail = useRef\(!collapsed\);/);
  const iconSizes = [...sidebar.matchAll(/\bsize=\{(\d+)\}/g)].map((m) => Number(m[1]));
  assert.ok(iconSizes.length >= 7, "Sidebar.tsx declares its lucide icon sizes");
  assert.ok(
    iconSizes.every((size) => size === 20),
    "every sidebar icon draws at 20px in both expanded and rail states",
  );
});

test("sidebar paints its fill from --sidebar-fill, not a hardcoded layer", () => {
  const block = cssBlock(css, ".sidebar");
  assert.match(block, /background-color:\s*var\(--sidebar-fill\);/);
  assert.doesNotMatch(
    block,
    /#f9fafb|#1b1b1c/i,
    "the sidebar fill must come from the token the contrast guard checks",
  );
  const dark = cssBlock(css, 'html[data-theme="dark"] .sidebar');
  assert.doesNotMatch(
    dark,
    /background-color\s*:/,
    "the dark override may only adjust the tint gradient, not the fill token",
  );
});

test("the global logs page fills the viewport without collapsing the scrolling pages", () => {
  const block = cssBlock(css, ".page.global > .logs-page");
  assert.match(block, /flex:\s*1;/);
  assert.match(block, /height:\s*auto;/);
  assert.match(block, /min-height:\s*0;/);
});

test("prefers-reduced-motion disables the active row's own transition too", () => {
  const at = css.indexOf("@media (prefers-reduced-motion: reduce)");
  assert.notEqual(at, -1, "shell.css lost its reduced-motion block");
  const zone = css.slice(at);
  const noneAt = zone.indexOf("transition: none");
  assert.notEqual(noneAt, -1, "the reduced-motion block no longer sets transition: none");
  assert.ok(
    zone.slice(0, noneAt).includes(".nav-item.active"),
    "the reduced-motion block lists .nav-item but not .nav-item.active — the more"
      + " specific rule outranks it, so the active row still fades",
  );
});

test("sidebar motion tokens are defined", () => {
  const root = cssBlock(tokens, ":root");
  for (const token of ["--nav-transition-ms", "--micro-ms", "--ease"]) {
    assert.match(
      root,
      new RegExp(`${token}\\s*:`),
      `tokens.css :root is missing ${token}, which the sidebar transitions need`,
    );
  }
});

test("source pages stay mounted across navigation", () => {
  // Collapsing or navigating must not unmount the source page: its
  // listeners and in-flight resolve live in HomePage. App always passes the
  // sources map; hiding is the render function's active flag.
  assert.match(app, /sources=\{Object\.fromEntries\(/);
  assert.match(app, /SOURCE_IDS\.map\(\(id\) =>/);
  assert.match(app, /<HomePage[\s\S]*?active=\{active\}/);
});
