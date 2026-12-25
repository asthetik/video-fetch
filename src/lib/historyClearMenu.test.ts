import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join } from "node:path";

// The clear-records dropdown declares role=menu, which tells assistive technology
// to operate it with arrow keys and Enter, not Tab. Node tests cannot mount
// React, so the keyboard wiring is pinned in source; each assertion names
// the behaviour its regression would break.
const SOURCE = join(import.meta.dirname, "..", "pages", "HistoryPage.tsx");
const src = readFileSync(SOURCE, "utf8");

function sliceBetween(startMarker: string, endMarker: string): string {
  const start = src.indexOf(startMarker);
  assert.notEqual(start, -1, `missing marker: ${startMarker}`);
  const end = src.indexOf(endMarker, start);
  assert.notEqual(end, -1, `missing end marker: ${endMarker}`);
  return src.slice(start, end);
}

test("the menu keeps its role only with the matching keyboard contract", () => {
  assert.match(
    src,
    /\{menuOpen && \(\s*<div\s+className="menu"\s+role="menu"\s+onMouseDown=\{\(event\) => \{[\s\S]*?\}\}\s*>/,
    "the menu is the pointer-press guard's scope: the trigger stays outside it",
  );
  for (const key of ["ArrowDown", "ArrowUp", "Home", "End"]) {
    assert.ok(
      src.includes(`case "${key}":`),
      `role=menu promises ${key} navigation between its items`,
    );
  }
  const move = sliceBetween(
    "function moveMenuFocus(",
    "// Counts, segmented totals and empty states exclude paused",
  );
  assert.match(
    move,
    /querySelectorAll<HTMLElement>\('\[role="menuitem"\]'\)/,
    "arrow navigation must walk the menuitems",
  );
  assert.match(
    move,
    /event\.preventDefault\(\);\s*items\[next\]\.focus\(\);/,
    "an arrow key must move focus, not scroll the page",
  );
  assert.match(
    move,
    /if \(items\.length === 0\) \{[\s\S]*?if \(event\.key === "ArrowDown" \|\| event\.key === "ArrowUp"\) \{\s*event\.preventDefault\(\);\s*setMenuOpen\(true\);\s*\}/,
    "an arrow on the closed trigger opens the menu and must not scroll the page under it",
  );
  assert.match(
    move,
    /\(current \+ 1\) % items\.length/,
    "ArrowDown wraps from the last item to the first",
  );
  assert.match(
    src,
    /className="menu-wrap"[\s\S]{0,120}?onKeyDown=\{moveMenuFocus\}/,
    "the wrapper owns key handling so the trigger and every item share it",
  );
});

test("opening the menu moves focus onto its first item", () => {
  assert.match(
    src,
    /useEffect\(\(\) => \{\s*if \(!menuOpen\) \{\s*return;\s*\}\s*menuRef\.current\s*\?\.querySelector<HTMLElement>\('\[role="menuitem"\]'\)\s*\?\.focus\(\);\s*\}, \[menuOpen\]\);/,
    "Enter on the trigger must land focus inside the menu, where the arrow keys act",
  );
  assert.match(
    src,
    /aria-haspopup="menu"\s+aria-expanded=\{menuOpen\}/,
    "the trigger announces the menu and its state",
  );
});

test("focus leaving the menu closes it, a press on its padding does not", () => {
  const wrap = sliceBetween('className="menu-wrap"', 'data-action="clear-finished"');
  assert.match(
    wrap,
    /onBlur=\{\(event\) => \{[\s\S]{0,260}?if \(focusLeftMenu\(event\.currentTarget, event\.relatedTarget\)\) \{\s*setMenuOpen\(false\);/,
    "Tab past the trigger or the last item must not leave the menu expanded behind",
  );
  // The open effect focuses the first item; a press on the padding or the
  // separator would blur it onto body (WebKit reports no relatedTarget) or
  // onto the focusable .page-shell (Chromium), and the menu would close
  // before the click lands. Only item presses keep the default.
  const menu = sliceBetween('className="menu"', 'data-action="clear-scope"');
  assert.match(
    menu,
    /onMouseDown=\{\(event\) => \{[\s\S]{0,400}?if \(menuPressKeepsFocus\(event\.target as Element\)\) \{\s*event\.preventDefault\(\);\s*\}\s*\}\}/,
    "a press outside the items must not move focus",
  );
});

test("Escape on the menu returns focus to the toolbar trigger", () => {
  // The menu unmounts with its focused item, so without an explicit restore
  // focus falls to <body> and the next Tab restarts at the top of the page.
  const escape = sliceBetween(
    "const onKeyDown = (event: KeyboardEvent) => {",
    "document.addEventListener(\"pointerdown\", onPointerDown);",
  );
  assert.match(
    escape,
    /if \(event\.key === "Escape"\) \{\s*setMenuOpen\(false\);\s*clearButtonRef\.current\?\.focus\(\);\s*\}/,
    "Escape must close the menu and refocus its opener",
  );
  assert.match(
    src,
    /data-action="clear-finished"[\s\S]{0,160}?ref=\{clearButtonRef\}/,
    "the refocused element is the trigger that opened the menu",
  );
});

test("Tab and Shift+Tab leave the menu and close it; items are reached with the arrow keys", () => {
  // role=menu keeps its items out of the tab sequence (WAI-ARIA menu button
  // pattern): Tab from any item moves to the next control in the page and
  // Shift+Tab from the first item back onto the trigger, and both close the
  // menu. Left tabbable, Tab walked the items and Shift+Tab onto the trigger
  // left it expanded.
  const itemStarts =
    src.match(/<button\s+type="button"\s+className="menu-item[^"]*"\s+role="menuitem"/g) ?? [];
  const untabbableItems =
    src.match(/<button\s+type="button"\s+className="menu-item[^"]*"\s+role="menuitem"\s+tabIndex=\{-1\}/g) ?? [];
  assert.ok(itemStarts.length > 0, "the menu must render its items as role=menuitem buttons");
  // Both patterns share the item's opening attributes, so equal counts mean
  // every item carries the tabIndex.
  assert.equal(
    untabbableItems.length,
    itemStarts.length,
    "every menuitem must sit outside the tab sequence",
  );
  const move = sliceBetween(
    "function moveMenuFocus(",
    "// Counts, segmented totals and empty states exclude paused",
  );
  const tab = /if \(menuOpen && event\.key === "Tab"\) \{([\s\S]*?)\n {4}\}/.exec(move)?.[1];
  assert.ok(tab, "Tab on the open menu must close it");
  assert.match(
    tab,
    /setTimeout\(\(\) => setMenuOpen\(false\), 0\);/,
    "the close must follow the browser's focus move: closing in the handler unmounts the focused item before the browser can leave it",
  );
  assert.doesNotMatch(
    tab,
    /preventDefault/,
    "Tab keeps its default move: the menu has no focus trap",
  );
});
