import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join } from "node:path";

import {
  parseSidebarPref,
  readSidebarPref,
  SIDEBAR_STORAGE_KEY,
  writeSidebarPref,
  type SidebarStorage,
} from "./sidebarPref.ts";

function memoryStorage(initial: Record<string, string> = {}): SidebarStorage & {
  data: Record<string, string>;
} {
  const data = { ...initial };
  return {
    data,
    getItem: (key) => (key in data ? data[key] : null),
    setItem: (key, value) => {
      data[key] = value;
    },
  };
}

test("parseSidebarPref only collapses on the exact stored value", () => {
  assert.equal(parseSidebarPref("collapsed"), "collapsed");
  assert.equal(parseSidebarPref("expanded"), "expanded");
  assert.equal(parseSidebarPref(null), "expanded");
  assert.equal(parseSidebarPref(undefined), "expanded");
  assert.equal(parseSidebarPref(""), "expanded");
  assert.equal(parseSidebarPref("anything-else"), "expanded");
});

test("readSidebarPref returns the stored value", () => {
  assert.equal(
    readSidebarPref(memoryStorage({ [SIDEBAR_STORAGE_KEY]: "collapsed" })),
    "collapsed",
  );
  assert.equal(
    readSidebarPref(memoryStorage({ [SIDEBAR_STORAGE_KEY]: "expanded" })),
    "expanded",
  );
});

test("readSidebarPref falls back to expanded when storage is empty or missing", () => {
  assert.equal(readSidebarPref(memoryStorage()), "expanded");
  assert.equal(readSidebarPref(null), "expanded");
});

test("readSidebarPref falls back to expanded when getItem throws", () => {
  const throwing: SidebarStorage = {
    getItem: () => {
      throw new Error("storage blocked");
    },
    setItem: () => {},
  };
  assert.equal(readSidebarPref(throwing), "expanded");
});

test("writeSidebarPref stores the preference under the documented key", () => {
  const storage = memoryStorage();
  writeSidebarPref("collapsed", storage);
  assert.equal(storage.data[SIDEBAR_STORAGE_KEY], "collapsed");
  writeSidebarPref("expanded", storage);
  assert.equal(storage.data[SIDEBAR_STORAGE_KEY], "expanded");
});

test("writeSidebarPref swallows storage failures and missing storage", () => {
  const throwing: SidebarStorage = {
    getItem: () => null,
    setItem: () => {
      throw new Error("quota exceeded");
    },
  };
  assert.doesNotThrow(() => writeSidebarPref("collapsed", throwing));
  assert.doesNotThrow(() => writeSidebarPref("collapsed", null));
});

// Wiring guard: the pure helpers only help if App seeds from storage and
// persists toggles, and the sidebar controls expose aria-expanded.
const APP = join(import.meta.dirname, "..", "App.tsx");
const SIDEBAR = join(import.meta.dirname, "..", "components", "Sidebar.tsx");
const app = readFileSync(APP, "utf8");
const sidebar = readFileSync(SIDEBAR, "utf8");

test("App seeds the sidebar state from storage and persists toggles", () => {
  assert.match(
    app,
    /readSidebarPref\(\) === "collapsed"/,
    "App must seed collapsed state from the stored preference",
  );
  assert.match(
    app,
    /writeSidebarPref\(collapsed \? "collapsed" : "expanded"\)/,
    "the toggle handler itself must persist the new state",
  );
});

test("Sidebar exposes aria-expanded and a focus target for both states", () => {
  assert.equal(
    (sidebar.match(/aria-expanded=\{!collapsed\}/g) ?? []).length,
    2,
    "both toggles must reflect the live collapsed state",
  );
  assert.match(sidebar, /aria-controls="app-sidebar"/, "toggles must name the sidebar they control");
  assert.match(sidebar, /aria-label="收起侧栏"/);
  assert.match(sidebar, /aria-label="展开侧栏"/);
  assert.match(sidebar, /ref=\{expandBtnRef\}/, "expand button needs its focus ref");
  assert.match(sidebar, /ref=\{collapseBtnRef\}/, "collapse button needs its focus ref");
  assert.match(
    sidebar,
    /moveFocusRef\.current = true;[\s\S]{0,120}?onToggleCollapsed\(next\);/,
    "toggling must arm the focus handoff before the state flips",
  );
  assert.match(
    sidebar,
    /if \(collapsed && !settled\) \{\s*return;\s*\}/,
    "collapse must defer the focus handoff until the rail toggle is mounted",
  );
  assert.match(
    sidebar,
    /if \(\s*active &&\s*active !== document\.body &&\s*active !== pressed &&\s*active !== counterpart\s*\) \{\s*return;\s*\}/,
    "a focus move during the 150ms fade must cancel the delayed handoff while body/pressed/counterpart still hand off",
  );
  assert.match(
    sidebar,
    /const target = collapsed \? expandBtnRef\.current : collapseBtnRef\.current;\s*target\?\.focus\(\{ preventScroll: true \}\);/,
    "after the state flips focus must move to the now-visible toggle without scrolling the clipped column",
  );
  assert.match(
    sidebar,
    /\}, \[collapsed, settled\]\);/,
    "the handoff effect must react to the settle flip as well as the state toggle",
  );
});

test("the shortcut hint, aria-keyshortcuts and handler agree per platform", () => {
  assert.match(
    sidebar,
    /const SHORTCUT_KEYS = IS_MAC \? "Meta\+N" : "Control\+N";/,
    "aria-keyshortcuts must advertise only the modifier the handler accepts",
  );
  assert.match(sidebar, /aria-keyshortcuts=\{SHORTCUT_KEYS\}/);
  assert.doesNotMatch(
    sidebar,
    /aria-keyshortcuts="Meta\+N Control\+N"/,
    "the static double modifier contradicts App's platform-exclusive primaryModifier guard",
  );
  assert.match(
    app,
    /const matchesShortcut = \/\^\[a-z\]\$\/i\.test\(event\.key\)\s*\?\s*event\.key\.toLowerCase\(\) === "n"\s*:\s*event\.code === "KeyN";\s*if \(!matchesShortcut\) \{\s*return;\s*\}/,
    "Latin layouts must match the character n (Dvorak's labelled N; no misfire on physical KeyN), while non-Latin layouts fall back to event.code KeyN",
  );
});
