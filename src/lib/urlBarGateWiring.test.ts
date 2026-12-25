import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { gateSkipAction } from "./resolveGate.ts";

// Guards UrlBar's use of the skip classification. Node tests cannot drive
// React, so the decision function's tests in resolveGate.test.ts only help if
// the component actually dispatches on it: reverting the skip path to a bare
// `return` (the pre-fix behavior) must go red here.

const URL_BAR = join(import.meta.dirname, "..", "components", "UrlBar.tsx");

const src = readFileSync(URL_BAR, "utf8")
  .replace(/\/\*[\s\S]*?\*\//g, "")
  .replace(/^\s*\/\/.*$/gm, "");

test("UrlBar classifies every skipped schedule through gateSkipAction", () => {
  assert.match(
    src,
    /switch\s*\(\s*gateSkipAction\s*\(/,
    "a gate skip must branch on gateSkipAction instead of returning silently",
  );
});

test("the rerun branch resolves the remembered URL again", () => {
  assert.match(
    src,
    /case\s+"rerun"\s*:\s*runResolve\s*\(/,
    "rerun must re-resolve the remembered URL so the card matches the input",
  );
});

test("the discard branch tells the parent to drop the in-flight resolve", () => {
  assert.match(
    src,
    /case\s+"discard"\s*:[\s\S]*?onDiscard\s*\(\s*\)/,
    "discard must bump the parent request id through onDiscard",
  );
});

test("UrlBar only remembers an outcome that still matches the input", () => {
  assert.match(
    src,
    /urlRef\.current\.trim\(\)\s*!==\s*trimmed/,
    "a late outcome for a URL the input moved away from must not rewrite the gate",
  );
});

test("a superseded attempt's outcome is inert", () => {
  assert.match(
    src,
    /attempt\s*!==\s*attemptRef\.current/,
    "only the newest attempt may clear the in-flight marker or rewrite the gate",
  );
});

test("cancelPendingSignal records the scheduling signal and uses the pure cancel check", () => {
  assert.match(
    src,
    /debounceCancelSignalRef\.current = cancelSignalRef\.current;/,
    "scheduled debounce must record the cancel signal observed when scheduled",
  );
  assert.match(
    src,
    /shouldCancelPendingDebounce\(\s*debounceCancelSignalRef\.current,\s*cancelPendingSignal,?\s*\)/,
    "cancel effect must not clear a timer scheduled after the signal bump",
  );
  assert.match(
    src,
    /gateRef\.current = gateInputChange\(gateRef\.current, urlRef\.current\)\.gate;/,
    "cancelling a debounce must re-evaluate the gate for the current input",
  );
});

test("the pending URL reaches the gate on the debounced path too", () => {
  const schedule =
    /const scheduleResolve = useCallback\(([\s\S]*?)\n    \[cancelDebounce/.exec(
      src,
    )?.[1] ?? "";
  assert.match(
    schedule,
    /gateInputChange\(\s*gateRef\.current,\s*nextUrl,\s*pendingRef\.current,?\s*\)/,
    "an input change back to the URL already resolving must not restart it",
  );
});

// After the parent discards the in-flight resolve (source switch) the input
// still shows the URL. pendingRef kept it looking in flight, so Enter and a
// re-paste fell through gateInputChange's pendingUrl skip to "none" until the
// superseded backend resolve settled; the discard signal must retire that
// attempt exactly like resetSignal does for the new-download button.
test("a parent-side discard retires the pending attempt like a reset", () => {
  const effect =
    /useEffect\(\(\) => \{\s*if \(discardSignal === undefined \|\| lastDiscardRef\.current === discardSignal\) \{\s*return;\s*\}([\s\S]*?)\n  \}, \[cancelDebounce, discardSignal\]\);/.exec(
      src,
    )?.[1] ?? "";
  assert.ok(effect, "UrlBar must handle the discardSignal prop");
  assert.match(
    effect,
    /lastDiscardRef\.current = discardSignal;\s*cancelDebounce\(\);\s*attemptRef\.current \+= 1;\s*pendingRef\.current = null;/,
    "the superseded attempt must stop counting as in flight and become inert, and an unfired paste debounce must be cleared through the ref-nulling helper: left armed, it starts a resolve on the hidden page",
  );
  assert.doesNotMatch(
    effect,
    /clearTimeout\(/,
    "the discard must not clear the timer while leaving its stale ref behind",
  );
  assert.match(
    src,
    /\}, \[cancelDebounce, discardSignal\]\);/,
    "the discard effect must depend on the helper it calls",
  );
  assert.doesNotMatch(
    effect,
    /gateRef\.current = EMPTY_RESOLVE_GATE;/,
    "a discard keeps the dedup gate: the input URL is unchanged, so an already resolved card must not be re-resolved on Enter",
  );
  // The switch bumps the signal on every source change, in flight or not,
  // and hides the page without unmounting the resolved card. resultShownRef
  // mirrors that card: resetting it here turned Enter on the still displayed
  // card into a re-resolve that blanked it.
  assert.doesNotMatch(
    effect,
    /resultShownRef\.current = false;/,
    "a discard must not claim the screen stopped showing the remembered URL's card",
  );
  // What Enter then runs: the gate remembers the URL and nothing resolves,
  // so the skip classification must stay "none" while the card is displayed.
  const displayed = "https://www.bilibili.com/video/BV1xx";
  assert.equal(gateSkipAction(displayed, null, true), "none");
  assert.equal(gateSkipAction(displayed, null, false), "rerun");
});

test("clearing a debounce timer nulls its refs through one helper", () => {
  const helper =
    /const cancelDebounce = useCallback\(\(\) => \{([\s\S]*?)\n  \}, \[\]\);/.exec(
      src,
    )?.[1] ?? "";
  assert.match(helper, /clearTimeout\(debounceRef\.current\)/);
  assert.match(helper, /debounceRef\.current = null;/);
  assert.match(helper, /debounceCancelSignalRef\.current = undefined;/);
  assert.match(
    src,
    /lastResetRef\.current = resetSignal;\s*cancelDebounce\(\);/,
    "reset must clear through the helper",
  );
  assert.match(
    src,
    /useEffect\(\(\) => \{\s*return cancelDebounce;\s*\}, \[cancelDebounce\]\);/,
    "unmount cleanup must clear through the helper",
  );
});

test("retry and submit clear the debounce through the ref-nulling helper", () => {
  for (const [name, body] of [
    ["handleRetry", /function handleRetry\(\) \{([\s\S]*?)\n  \}/.exec(src)?.[1] ?? ""],
    ["handleSubmit", /function handleSubmit\(\) \{([\s\S]*?)\n  \}/.exec(src)?.[1] ?? ""],
  ] as const) {
    assert.match(body, /cancelDebounce\(\);/, `${name} must clear through cancelDebounce`);
    assert.doesNotMatch(
      body,
      /clearTimeout\(/,
      `${name} must not clear the timer while leaving its stale ref behind`,
    );
  }
  const schedule =
    /const scheduleResolve = useCallback\(([\s\S]*?)\n    \[cancelDebounce/.exec(
      src,
    )?.[1] ?? "";
  assert.match(schedule, /cancelDebounce\(\);/);
  assert.doesNotMatch(schedule, /clearTimeout\(/);
});
