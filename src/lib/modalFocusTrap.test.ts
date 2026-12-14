import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join } from "node:path";

// A modal is a focus boundary while it is open: Tab must cycle through the
// panel's controls instead of escaping behind the backdrop onto the invisible
// page. The trap must also survive the busy window — disabling the focused
// button drops focus onto body, and the backdrops' synthetic stopPropagation
// kills bubbling keydown before it can reach document — so the trap rides on
// document in the capture phase. Node tests cannot mount React, so the trap
// is pinned in source.
const SOURCE = join(import.meta.dirname, "..", "lib", "useModalFocus.ts");
const src = readFileSync(SOURCE, "utf8");

test("the modal hook traps Tab while the panel is open", () => {
  assert.match(
    src,
    /e\.key !== "Tab"/,
    "the keydown handler must branch on Tab; other keys pass through",
  );
  assert.match(
    src,
    /document\.addEventListener\("keydown", onKeyDown, true\)/,
    "the trap must listen on document in capture phase: a busy dialog drops focus to body, and the backdrops' stopPropagation kills bubbling keydown before a bubble-phase listener could see it",
  );
  assert.match(
    src,
    /document\.removeEventListener\("keydown", onKeyDown, true\)/,
    "the capture-phase Tab handler must be removed with the matching capture flag",
  );
});

test("the trap cycles through focusable controls with wrap-around", () => {
  assert.match(
    src,
    /querySelectorAll<HTMLElement>\(FOCUSABLE_SELECTOR\),/,
    "focusables must be collected from the panel via a selector",
  );
  assert.match(
    src,
    /button:not\(\[disabled\]\)/,
    "the focusable selector must include disabled-filtered buttons",
  );
  assert.match(
    src,
    /\(index \+ 1\) % focusables\.length/,
    "forward Tab must wrap from the last control back to the first",
  );
  assert.match(
    src,
    /\(index <= 0 \? focusables\.length : index\) - 1/,
    "Shift+Tab must resolve the predecessor with the explicit -1-index fallback; a bare modulo walk yields undefined at the first control",
  );
});

test("every focus move is paired with preventDefault", () => {
  assert.match(
    src,
    /next\.focus\(\);\s*e\.preventDefault\(\)/,
    "preventDefault must follow next.focus() directly; one elsewhere leaves the move half-applied and focus free to double-jump",
  );
  assert.match(
    src,
    /focusables\.length === 0[\s\S]{0,200}?panel\.focus\(\);/,
    "a fully busy modal (every control disabled) must pin focus on the panel itself",
  );
});

test("focus outside the open panel re-enters the cycle", () => {
  assert.match(
    src,
    /panel\.contains\(current\)/,
    "focus sitting on body (dropped by a disabling busy button) must count as index -1 and be pulled back in",
  );
});

test("nested dialogs share a modal stack: only the top entry traps Tab and restores focus", () => {
  assert.match(
    src,
    /const modalStack: symbol\[\] = \[\];/,
    "the module needs one stack shared by every open modal instance",
  );
  assert.match(
    src,
    /modalStack\.push\(entry\)/,
    "opening a modal must push its own entry so nested dialogs know their order",
  );
  assert.match(
    src,
    /const isTop = \(\) => modalStack\[modalStack\.length - 1\] === entry;/,
    "the top check must compare the current entry with the stack head",
  );
  assert.match(
    src,
    /if \(!isTop\(\)\) \{\s*return;\s*\}[\s\S]{0,120}?if \(e\.key !== "Tab"\)/,
    "only the top modal may consume Tab; lower dialogs must ignore the event",
  );
  assert.match(
    src,
    /const wasTop = isTop\(\);/,
    "cleanup must remember whether the closing modal was on top before popping",
  );
  assert.match(
    src,
    /modalStack\.splice\(index, 1\)/,
    "closing must pop the entry from the stack",
  );
  assert.match(
    src,
    /if \(wasTop && previous && previous\.isConnected\) \{/,
    "focus restoration must be gated on wasTop so an outer unmount does not steal focus from a nested dialog",
  );
  assert.match(
    src,
    /queueMicrotask\(\(\) => \{[\s\S]*?previous\.focus\(\);/,
    "focus must be restored after the closing commit has removed .app's inert attribute",
  );
  assert.match(
    src,
    /!previous\.closest\("\[inert\]"\)[\s\S]*?previous\.focus\(\)/,
    "an opener inside an inert subtree cannot receive focus and must be skipped",
  );
});

test("StrictMode's immediate effect remount keeps the original opener", () => {
  assert.match(
    src,
    /previousRef = useRef<HTMLElement \| null>\(null\);/,
    "the opener must survive the simulated cleanup/setup pair",
  );
  assert.match(
    src,
    /if \(active && !panelRef\.current\?\.contains\(active\)\) \{\s*previousRef\.current = active;/,
    "only a focus target outside the panel may replace the captured opener; the re-run sees the panel itself focused",
  );
  assert.match(
    src,
    /restoreTokenRef\.current \+= 1;/,
    "each setup must invalidate the previous setup's pending focus restore",
  );
});

test("explicit opener capture survives the inert commit and feeds isTopModal", () => {
  assert.match(
    src,
    /export function isTopModal\(panel: HTMLElement \| null\): boolean \{/,
    "Escape handlers need a shared top-of-stack predicate",
  );
  assert.match(
    src,
    /const top = modalStack\[modalStack\.length - 1\];\s*return top !== undefined && modalPanels\.get\(top\) === panel;/,
    "isTopModal must compare the panel ref against the stack head's panel",
  );
  assert.match(
    src,
    /modalPanels\.set\(entry, panelRef\.current\);/,
    "each open modal must record its panel for isTopModal",
  );
  assert.match(
    src,
    /if \(opener && opener\.isConnected\) \{\s*previousRef\.current = opener;\s*\} else if \(active && !panelRef\.current\?\.contains\(active\)\) \{\s*previousRef\.current = active;/,
    "an explicit opener (captured before .app becomes inert) must win over the blurred activeElement fallback",
  );
});

test("Escape handlers only fire on the top modal", () => {
  assert.match(
    src,
    /export function isTopModal\(panel: HTMLElement \| null\): boolean \{/,
    "ConfirmDialog and SettingsModal need the shared top-of-stack guard",
  );
  const confirm = readFileSync(
    join(import.meta.dirname, "..", "components", "ConfirmDialog.tsx"),
    "utf8",
  );
  assert.match(
    confirm,
    /e\.key === "Escape" && !busy && isTopModal\(panelRef\.current\)/,
    "a nested ConfirmDialog must cancel only when it is the top modal",
  );
});
