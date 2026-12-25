import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join } from "node:path";

// The settings modal's draft hook flushes a pending debounced save on close
// (the modal body unmounts). That flush cannot setState, which is how its
// failure used to disappear: the user's last change was silently not persisted.
// A toast does not depend on React state, so the unmount flush must surface
// there. Node tests cannot mount React, so the call site is pinned in source.

const SETTINGS = join(
  import.meta.dirname,
  "..",
  "components",
  "settings",
  "useSettingsDraft.ts",
);
const src = readFileSync(SETTINGS, "utf8");
// Slice the final useEffect (the unmount cleanup, `}, []);`): a lazy regex
// from the top of the file otherwise starts at the mountedRef cleanup and
// spans across unrelated effects, so an early return that skips the flush
// would still match.
const unmountStart = src.lastIndexOf("useEffect(() => {");
const unmountEnd = unmountStart >= 0 ? src.indexOf("\n  }, []);", unmountStart) : -1;
const unmount =
  unmountStart >= 0 && unmountEnd > unmountStart
    ? src.slice(unmountStart, unmountEnd)
    : "";
assert.ok(unmount.includes("return () => {"), "the final effect must be the unmount cleanup");
assert.doesNotMatch(
  unmount,
  /mountedRef\.current = true/,
  "the slice must not start at an earlier effect",
);

test("the unmount flush reports a failed save instead of swallowing it", () => {
  assert.match(
    unmount,
    /const flush = settingsWriteTail\.then\(\(\) =>\s*api\.saveSettings\(queued\.snapshot\),?\s*\);\s*settingsWriteTail = flush\s*\.catch\(\(err\) => \{[\s\S]*?toast\.error\(/,
    "the unmount flush must queue behind the write tail and toast a failure (it cannot setState)",
  );
});

test("unmount still reads and flushes the pending write, with no early return before it", () => {
  assert.match(
    unmount,
    /return \(\) => \{\s*if \(debounceTimerRef\.current !== null\) \{\s*clearTimeout\(debounceTimerRef\.current\);\s*debounceTimerRef\.current = null;\s*\}\s*const pending = pendingSettingsRef\.current;\s*if \(pending\) \{\s*pendingSettingsRef\.current = null;[\s\S]*?const queued = \{ snapshot: pending \};\s*queuedWritesRef\.current\.push\(queued\);/,
    "unmount must clear the debounce timer, then read and flush the pending settings write through a held snapshot a later refusal can rewrite",
  );
  assert.doesNotMatch(
    unmount,
    /return;[\s\S]*?pendingSettingsRef\.current/,
    "no early return may skip the pending flush",
  );
});
