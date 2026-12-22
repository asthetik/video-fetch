import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join } from "node:path";

// The queue's dialogs portal to document.body, so they escape the home
// subtree's hidden+inert wrapper when a tab switch deactivates the page —
// the dialog would keep floating over other pages. Like SpaceListView, the
// queue must gate every dialog on `active` and clear pending dialog state
// while inactive. Node tests cannot mount React, so the guard is pinned in
// source.
const QUEUE = join(
  import.meta.dirname,
  "..",
  "components",
  "DownloadQueue.tsx",
);
const HOME = join(import.meta.dirname, "..", "pages", "HomePage.tsx");
const queue = readFileSync(QUEUE, "utf8");
const home = readFileSync(HOME, "utf8");

test("every queue dialog is gated on the page's active flag", () => {
  assert.match(
    queue,
    /active: boolean/,
    "DownloadQueue must receive the home page's active flag",
  );
  assert.match(
    queue,
    /open=\{confirmCancelAll && active\}/,
    "cancel-all dialog must hide on a tab switch",
  );
  assert.match(
    queue,
    /open=\{pendingCancel !== null && cancelCopy !== null && active\}/,
    "cancel dialog must hide on a tab switch",
  );
  assert.match(
    queue,
    /open=\{pendingDelete !== null && active\}/,
    "delete dialog must hide on a tab switch",
  );
  assert.match(
    queue,
    /open=\{pendingCancelGroupLive !== null && active\}/,
    "group cancel dialog must hide on a tab switch",
  );
  assert.match(
    queue,
    /open=\{pendingDeleteGroupLive !== null && active\}/,
    "group delete dialog must hide on a tab switch",
  );
  assert.match(
    queue,
    /open=\{confirmClearDone && active\}/,
    "clear-finished dialog must hide on a tab switch",
  );
});

test("deactivating the queue clears pending dialog state", () => {
  const block = /if \(!active\) \{\n([\s\S]*?)\n    \}/.exec(queue)?.[1];
  assert.ok(
    block,
    "the queue must clear its dialogs inside the `if (!active)` effect",
  );
  for (const reset of [
    "setPendingDelete(null);",
    "setPendingCancel(null);",
    "setPendingDeleteGroup(null);",
    "setPendingCancelGroup(null);",
    "setConfirmCancelAll(false);",
    "setConfirmClearDone(false);",
  ]) {
    assert.ok(
      block.includes(reset),
      `deactivating the queue must clear ${reset} inside the !active block`,
    );
  }
});

test("source switch retires portaled queue dialogs before paint", () => {
  const block = /if \(dialogSourceKey !== sourceKey\) \{\n([\s\S]*?)\n  \}/.exec(queue)?.[1];
  assert.ok(
    block,
    "DownloadQueue must reset dialogs during render when sourceKey changes",
  );
  assert.doesNotMatch(
    queue,
    /lastSourceKeyRef/,
    "a passive effect leaves portaled dialogs interactive for one frame",
  );
  for (const reset of [
    "setPendingDelete(null);",
    "setPendingCancel(null);",
    "setPendingDeleteGroup(null);",
    "setPendingCancelGroup(null);",
    "setConfirmCancelAll(false);",
    "setConfirmClearDone(false);",
  ]) {
    assert.ok(block.includes(reset), `source switch must reset ${reset}`);
  }
});

test("the shared queue is mounted once in the shell with the source-page active flag", () => {
  const app = readFileSync(join(import.meta.dirname, "..", "App.tsx"), "utf8");
  const transition = readFileSync(
    join(import.meta.dirname, "..", "components", "PageTransition.tsx"),
    "utf8",
  );
  assert.equal(
    (app.match(/<DownloadQueue\b/g) ?? []).length,
    1,
    "one shared DownloadQueue instance serves every source page",
  );
  assert.match(
    app,
    /<DownloadQueue[\s\S]{0,400}?active=\{activeSource !== null\}/,
    "the shell passes the active flag to the shared queue",
  );
  assert.doesNotMatch(
    home,
    /<DownloadQueue\b/,
    "source panels must not mount per-source queue instances",
  );
  assert.match(
    transition,
    /sourceFooter\?\.\(activeSource\)/,
    "PageTransition renders the shared footer with the displayed source state",
  );
});

const SETTINGS_MODAL = join(
  import.meta.dirname,
  "..",
  "components",
  "settings",
  "SettingsModal.tsx",
);
const APP = join(import.meta.dirname, "..", "App.tsx");
const settingsModal = readFileSync(SETTINGS_MODAL, "utf8");
const app = readFileSync(APP, "utf8");

test("the settings modal portals to document.body and gates itself on its open state", () => {
  assert.match(
    settingsModal,
    /createPortal\(/,
    "the settings modal must portal out of .app: an inert/aria-hidden ancestor would otherwise hide the dialog from assistive tech",
  );
  assert.match(
    settingsModal,
    /document\.body/,
    "the portal target must be document.body",
  );
  assert.match(
    settingsModal,
    /if \(!state\.open\) \{\s*return null;\s*\}/,
    "a closed settings modal must render nothing so the draft hook unmounts and flushes",
  );
  assert.match(
    settingsModal,
    /role="dialog"[\s\S]{0,120}aria-modal="true"/,
    "the panel must declare itself a modal dialog",
  );
  assert.match(
    settingsModal,
    /aria-labelledby=\{titleId\}/,
    "the dialog must be labelled by the 设置 title",
  );
  assert.match(
    settingsModal,
    /useModalFocus\(true, panelRef, opener, onClose\);/,
    "Escape must close the settings modal only while it is the top modal (delegated to the shared capture listener)",
  );
});

test("App inerts only .app while the modal or installing overlay is up and keeps Toaster outside it", () => {
  assert.match(
    app,
    /className="app"\s*inert=\{settingsModal\.open \|\| installing\}\s*aria-hidden=\{settingsModal\.open \|\| installing \|\| undefined\}/,
    ".app must become inert and aria-hidden while the settings modal or the installing overlay is up",
  );
  // Toaster leaves .app (startup/save toasts stay accessible while the modal
  // is open); its own layer only goes inert while the installing overlay is
  // up so sonner's Alt+T hotkey cannot focus toasts behind the dialog.
  assert.match(
    app,
    /<\/div>\s*\{?\/\*[\s\S]*?\*\/\}?\s*<div\s+inert=\{installing \|\| undefined\}\s+aria-hidden=\{installing \|\| undefined\}\s*>\s*<Toaster/,
    "Toaster must sit outside .app so startup and save toasts stay accessible while the modal is open",
  );
  assert.match(
    app,
    /<\/div>\s*\{?\/\*[\s\S]*?\*\/\}?\s*<div\s+inert=\{installing \|\| undefined\}[\s\S]*?<SettingsModal/,
    "SettingsModal must be a sibling of .app, not inside the inert subtree",
  );
});
