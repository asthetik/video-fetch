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

test("IME composition keys stay with the input instead of closing the modal", () => {
  assert.match(
    src,
    /import \{ isImeComposing \} from "\.\/bilibiliScroll";/,
    "the modal guard must reuse the shared WebKit keyCode 229 helper",
  );
  assert.match(
    src,
    /const onKeyDown = \(e: KeyboardEvent\) => \{[\s\S]*?if \(isImeComposing\(e\)\) \{\s*return;\s*\}[\s\S]*?if \(e\.key === "Escape"\) \{/,
    "an IME-cancelling Escape (or Tab) must be left for the composed input before the modal consumes it",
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
    /if \(!isTop\(\)\) \{\s*return;\s*\}[\s\S]{0,900}?if \(e\.key === "Escape"\) \{[\s\S]{0,200}?e\.stopPropagation\(\);[\s\S]{0,80}?handler\(\);[\s\S]{0,200}?if \(e\.key !== "Tab"\)/,
    "only the top modal may consume Escape or Tab; lower dialogs must ignore the event",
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

test("the focusable selector includes summary controls", () => {
  assert.match(
    src,
    /"summary",/,
    "summary is natively focusable; omitting it makes a closed <details> toggle unreachable while the trap overrides Tab",
  );
  assert.match(
    src,
    /const FOCUSABLE_SELECTOR = \[[\s\S]*?summary[\s\S]*?\]\.join\(","\);/,
    "summary must be part of the selector passed to querySelectorAll",
  );
});

test("Escape handlers only fire on the top modal, regardless of where focus sits", () => {
  assert.match(
    src,
    /export function isTopModal\(panel: HTMLElement \| null\): boolean \{/,
    "dialogs need the shared top-of-stack predicate",
  );
  assert.match(
    src,
    /if \(e\.key === "Escape"\) \{\s*const handler = onEscapeRef\.current;\s*if \(handler\) \{\s*e\.preventDefault\(\);\s*e\.stopPropagation\(\);\s*handler\(\);/,
    "Escape must ride on the document capture listener so it still fires when a disabled focused control dropped focus to body",
  );
  assert.match(
    src,
    /onEscapeRef\.current = onEscape;/,
    "the latest callback must be read through a ref so busy toggles never re-run the effect and its focus restore",
  );
  const confirm = readFileSync(
    join(import.meta.dirname, "..", "components", "ConfirmDialog.tsx"),
    "utf8",
  );
  assert.match(
    confirm,
    /useModalFocus\(open, panelRef, opener, \(\) => \{\s*if \(!busy\) onCancel\(\);\s*\}\);/,
    "a busy ConfirmDialog must still consume Escape without cancelling, so a nested dialog underneath stays open",
  );
  assert.doesNotMatch(
    confirm,
    /isTopModal\(/,
    "ConfirmDialog must not keep a second, portal-bound Escape handler",
  );
  const settingsModal = readFileSync(
    join(import.meta.dirname, "..", "components", "settings", "SettingsModal.tsx"),
    "utf8",
  );
  assert.match(
    settingsModal,
    /useModalFocus\(true, panelRef, opener, onClose\);/,
    "SettingsModal must delegate Escape to the shared capture listener",
  );
  assert.doesNotMatch(
    settingsModal,
    /e\.key === "Escape"/,
    "SettingsModal must not keep a portal-bound Escape handler that dies when focus sits on body",
  );
});
