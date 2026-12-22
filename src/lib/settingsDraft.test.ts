import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { mergeSettingsPatch } from "./settingsDraft.ts";
import type { AppSettings } from "../types.ts";

// The settings modal edits one shared draft across five sections. Node tests
// cannot mount React, so the merge helper is tested directly and the single
// controller / debounce / flush contract is pinned in source.

const BASE: AppSettings = {
  save_dir: "/Users/me/Downloads",
  concurrency: 3,
  filename_template: "%(title)s [%(id)s].%(ext)s",
  skip_existing: false,
};

test("mergeSettingsPatch applies a partial patch on top of the latest draft", () => {
  const changed = mergeSettingsPatch(BASE, { skip_existing: true });
  assert.deepEqual(changed, { ...BASE, skip_existing: true });
  assert.equal(BASE.skip_existing, false, "the previous draft must not be mutated");
});

test("a second patch sees the first patch's edit instead of overwriting it", () => {
  // Switching from the download section (skip_existing) to naming
  // (filename_template) must keep both edits in the shared draft.
  const first = mergeSettingsPatch(BASE, { skip_existing: true });
  const second = mergeSettingsPatch(first, {
    filename_template: "%(title)s.%(ext)s",
  });
  assert.equal(second.skip_existing, true);
  assert.equal(second.filename_template, "%(title)s.%(ext)s");
  assert.equal(second.concurrency, 3);
});

const HOOK = join(
  import.meta.dirname,
  "..",
  "components",
  "settings",
  "useSettingsDraft.ts",
);
const MODAL = join(
  import.meta.dirname,
  "..",
  "components",
  "settings",
  "SettingsModal.tsx",
);
const hook = readFileSync(HOOK, "utf8");
const modal = readFileSync(MODAL, "utf8");

test("useSettingsDraft is instantiated exactly once, in SettingsModal", () => {
  const calls = modal.match(/useSettingsDraft\(\)/g)?.length ?? 0;
  assert.equal(calls, 1, "the modal body must own one draft controller");
  for (const section of [
    "LookSection",
    "DownloadSection",
    "NamingSection",
    "LoginSection",
    "AboutSection",
  ]) {
    const file = join(
      import.meta.dirname,
      "..",
      "components",
      "settings",
      `${section}.tsx`,
    );
    const src = readFileSync(file, "utf8");
    assert.doesNotMatch(
      src,
      /useSettingsDraft\(\)/,
      `${section} must receive the shared draft via props, never a second draft`,
    );
  }
});

test("section switching does not flush or unmount the modal body", () => {
  assert.match(
    modal,
    /const draft = useSettingsDraft\(\);/,
    "the draft lives in the body component that stays mounted while open",
  );
  // All five sections are rendered together inside the same options pane and
  // only toggled via class/hidden; switching tabs never unmounts the body.
  for (const section of [
    "LookSection",
    "DownloadSection",
    "NamingSection",
    "LoginSection",
    "AboutSection",
  ]) {
    assert.match(modal, new RegExp(`<${section}\\b`), `${section} must render in the modal body`);
    const id = section.replace("Section", "").toLowerCase();
    assert.match(
      modal,
      new RegExp(`<${section}\\b[^>]*active=\\{section === "${id}"\\}`),
      `${section} must be gated on its own section id`,
    );
  }
  assert.doesNotMatch(
    modal,
    /section\s*===\s*"[a-z]+"\s*\?\s*<[A-Z][A-Za-z]+Section/,
    "sections must not be conditionally mounted by the active tab",
  );
});

test("the draft debounces 400ms and keeps one pending snapshot", () => {
  assert.match(hook, /const AUTOSAVE_DEBOUNCE_MS = 400;/);
  assert.match(hook, /pendingSettingsRef = useRef<AppSettings \| null>\(null\);/);
  assert.match(
    hook,
    /debounceTimerRef\.current = setTimeout\(\(\) => \{/,
    "debounced patches must schedule one trailing save",
  );
  assert.match(
    hook,
    /clearTimeout\(debounceTimerRef\.current\)/,
    "a newer patch must cancel the previous timer instead of stacking saves",
  );
  assert.match(
    hook,
    /const next = mergeSettingsPatch\(current, partial\);/,
    "patch must merge onto the latest draft ref, not a stale render snapshot",
  );
  assert.match(
    hook,
    /const AUTOSAVE_DEBOUNCE_MS = 400;[\s\S]*?\}, AUTOSAVE_DEBOUNCE_MS\);/,
  );
});

test("a non-debounced patch flushes immediately and clears pending work", () => {
  assert.match(
    hook,
    /\} else \{\s*if \(debounceTimerRef\.current !== null\) \{\s*clearTimeout\(debounceTimerRef\.current\);\s*debounceTimerRef\.current = null;\s*\}\s*pendingSettingsRef\.current = null;\s*void persist\(next\);/,
    "toggle-style immediate saves must cancel the pending debounce and persist the merged draft",
  );
});

test("closing the modal flushes a pending debounced save with an error toast", () => {
  const unmountStart = hook.lastIndexOf("useEffect(() => {");
  const unmountEnd = hook.indexOf("\n  }, []);", unmountStart);
  const unmount = hook.slice(unmountStart, unmountEnd > unmountStart ? unmountEnd : undefined);
  assert.ok(unmount.includes("return () => {"), "the final effect must be the unmount cleanup");
  assert.match(
    unmount,
    /return \(\) => \{[\s\S]*?const pending = pendingSettingsRef\.current;\s*if \(pending\) \{[\s\S]*?settingsWriteTail\.then\(\(\) => api\.saveSettings\(pending\)\)/,
    "unmount must flush the pending settings write behind queued persists (inside the unmount cleanup, not an earlier effect)",
  );
  assert.match(
    unmount,
    /const flush = settingsWriteTail\.then\(\(\) => api\.saveSettings\(pending\)\);\s*settingsWriteTail = flush\.catch\(\(err\) => \{[\s\S]*?toast\.error\(/,
    "the flush must queue behind the tail (never race an earlier persist) and surface its failure in a toast",
  );
});

test("settings writes are chained and a stale load cannot overwrite a newer draft", () => {
  assert.match(
    hook,
    /let settingsWriteTail: Promise<void> = Promise\.resolve\(\);/,
    "writes need one module-level tail so the unmount flush finishes before the next modal's load",
  );
  assert.match(
    hook,
    /const write = settingsWriteTail\.then\(\(\) => api\.saveSettings\(next\)\);/,
    "persist must queue behind the previous write instead of racing it",
  );
  assert.match(
    hook,
    /settingsWriteTail = flush\.catch\(\(err\) => \{/,
    "the unmount flush must join the same tail the next load awaits",
  );
  assert.match(
    hook,
    /await settingsWriteTail;\s*if \(seq !== loadSeqRef\.current \|\| !mountedRef\.current\) \{\s*return;\s*\}\s*const next = await toLoadState\(\(\) => api\.getSettings\(\)\);/,
    "loadSettings must wait for pending writes before reading settings",
  );
  assert.match(
    hook,
    /const seq = \+\+loadSeqRef\.current;/,
    "loads need a generation counter for StrictMode's double effect",
  );
  assert.equal(
    (hook.match(/if \(seq !== loadSeqRef\.current \|\| !mountedRef\.current\) \{\s*return;\s*\}/g) ?? []).length,
    2,
    "both awaits (the write tail and the IPC read) need their own stale/unmounted guard",
  );
  assert.match(
    hook,
    /\} else \{\s*draftRef\.current = null;\s*\}/,
    "a failed load must clear the draft ref",
  );
});

test("opening settings passes the trigger as the explicit focus opener", () => {
  const app = readFileSync(
    join(import.meta.dirname, "..", "App.tsx"),
    "utf8",
  );
  assert.match(
    app,
    /settingsOpenerRef\.current =\s*\n?\s*opener \?\?/,
    "openSettings must capture the trigger element before the inert commit",
  );
  assert.match(
    app,
    /<SettingsModal[\s\S]*?opener=\{settingsOpenerRef\.current\}/,
    "the modal must receive the opener captured at open time",
  );
  assert.match(modal, /useModalFocus\(true, panelRef, opener, onClose\);/);
  const sidebar = readFileSync(
    join(import.meta.dirname, "..", "components", "Sidebar.tsx"),
    "utf8",
  );
  assert.match(sidebar, /onClick=\{\(e\) => onOpenSettings\(entry\.section, e\.currentTarget\)\}/);
  const home = readFileSync(
    join(import.meta.dirname, "..", "pages", "HomePage.tsx"),
    "utf8",
  );
  assert.match(home, /onClick=\{\(e\) => onOpenSettings\(e\.currentTarget\)\}/);
});

test("AboutSection only fetches about data once 关于 is visited and cancels on unmount", () => {
  const about = readFileSync(
    join(
      import.meta.dirname,
      "..",
      "components",
      "settings",
      "AboutSection.tsx",
    ),
    "utf8",
  );
  assert.match(about, /if \(active && !requestedRef\.current\) \{/);
  assert.match(about, /if \(!started\) \{\s*return;\s*\}/);
  assert.match(about, /let cancelled = false;/);
  assert.match(about, /api\s*\.getEngineVersions\(\)/);
  assert.match(about, /if \(!cancelled\) setEngineVersions\(v\);/);
  // The version line now comes from the update status snapshot; About no
  // longer issues its own getVersion request.
  assert.doesNotMatch(about, /getVersion/);
});

test("changing section resets the options scroll position", () => {
  assert.match(
    modal,
    /const optionsRef = useRef<HTMLDivElement>\(null\);/,
  );
  assert.match(
    modal,
    /onSectionChange\(entry\.id\);\s*if \(optionsRef\.current\) \{\s*optionsRef\.current\.scrollTop = 0;\s*\}/,
    "switching tabs must return the shared scroll container to the top",
  );
});

test("the concurrency slider's accessible name matches its visible label", () => {
  const download = readFileSync(
    join(
      import.meta.dirname,
      "..",
      "components",
      "settings",
      "DownloadSection.tsx",
    ),
    "utf8",
  );
  assert.match(download, /<div className="set-name">同时下载数<\/div>/);
  assert.match(
    download,
    /aria-label="同时下载数"/,
    "aria-label must match the visible label word-for-word (WCAG 2.5.3)",
  );
  assert.doesNotMatch(download, /并发下载数/);
});

test("the Home save-dir chip refreshes when the settings modal closes", () => {
  const app = readFileSync(
    join(import.meta.dirname, "..", "App.tsx"),
    "utf8",
  );
  const home = readFileSync(
    join(import.meta.dirname, "..", "pages", "HomePage.tsx"),
    "utf8",
  );
  const hook = readFileSync(
    join(import.meta.dirname, "..", "components", "settings", "useSettingsDraft.ts"),
    "utf8",
  );
  assert.match(
    app,
    /const closeSettings = useCallback\(\(\) => \{[\s\S]{0,300}?setSettingsModal\(\(prev\) => \(\{ \.\.\.prev, open: false \}\)\);[\s\S]{0,400}?setSettingsVersion\(\(n\) => n \+ 1\);[\s\S]{0,80}?\}, \[\]\);/,
    "closing the modal must bump the settings version surfaces mirror, inside closeSettings itself (not at open time)",
  );
  assert.match(
    app,
    /<SettingsModal[\s\S]{0,400}?onClose=\{closeSettings\}/,
    "closeSettings must be wired as the modal's onClose so the bump runs on every close path",
  );
  assert.match(
    app,
    /settingsVersion=\{settingsVersion\}/,
    "HomePage must receive the settings version",
  );
  assert.match(
    home,
    /\}, \[active, settingsVersion\]\);/,
    "the save-dir chip effect must re-read when the modal closes",
  );
  assert.match(
    hook,
    /export function whenSettingsWritesSettled\(\): Promise<void> \{\s*return settingsWriteTail;\s*\}/,
    "the write queue must expose a settle promise for setting mirrors",
  );
  assert.match(
    home,
    /import \{ whenSettingsWritesSettled \} from "\.\.\/components\/settings\/useSettingsDraft";/,
    "HomePage must import the settings write settle promise",
  );
  assert.match(
    home,
    /await whenSettingsWritesSettled\(\);[\s\S]{0,400}?const \[settings, notice\] = await Promise\.all\(\[\s*api\.getSettings\(\),/,
    "the chip must wait for the modal's queued flush before reading settings",
  );
});
