import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { BATCH_BAR_GAP_PX, BACK_TOP_BUTTON_HEIGHT_PX } from "./backTop.ts";
import { BATCH_BAR_SPACER_PX, toastCornerReserve } from "./toastReserve.ts";

// A fixed 111px reserve assumed the batch bar never grew past its 57px CSS
// spacer; a limit notice that wraps (narrow window) makes the bar taller and
// the toast then covered its actions or the lifted back-to-top button.

const RESERVE_AROUND_BAR = BATCH_BAR_GAP_PX + BACK_TOP_BUTTON_HEIGHT_PX + BATCH_BAR_GAP_PX;

test("the toast reserve follows the tallest bar on screen", () => {
  assert.equal(toastCornerReserve([BATCH_BAR_SPACER_PX]), 111);
  assert.equal(toastCornerReserve([82]), 82 + RESERVE_AROUND_BAR);
  assert.equal(toastCornerReserve([81.2]), 82 + RESERVE_AROUND_BAR, "fractional boxes round up so the toast never sits inside the bar");
  assert.equal(toastCornerReserve([57, 70]), 70 + RESERVE_AROUND_BAR);
});

test("without a bar on screen the reserve keeps the spacer height", () => {
  assert.equal(toastCornerReserve([]), 111);
  assert.equal(
    toastCornerReserve([0]),
    111,
    "a bar in a hidden source panel has no box and must not shrink the reserve",
  );
  assert.equal(toastCornerReserve([0, 96]), 96 + RESERVE_AROUND_BAR);
});

test("App measures the batch bars and publishes the reserve the Toaster consumes", () => {
  const app = readFileSync(join(import.meta.dirname, "..", "App.tsx"), "utf8");
  assert.match(
    app,
    /toastCornerReserve\(bars\(\)\.map\(\(bar\) => bar\.getBoundingClientRect\(\)\.height\)\)/,
    "the reserve must come from the rendered bars' heights",
  );
  assert.match(app, /"\.bili-batch-bar, \.space-batch-bar"/, "both batch bars share the corner");
  assert.match(
    app,
    /root\.style\.setProperty\(\s*"--toast-corner-reserve",\s*`\$\{toastCornerReserve\([^}]*\)\}px`,?\s*\);/,
    "the reserve is published as a custom property so the offset follows it without a re-render",
  );
  assert.match(
    app,
    /offset=\{\{\s*bottom:\s*"calc\(var\(--update-prompt-offset, 0px\) \+ var\(--toast-corner-reserve, 111px\)\)",?\s*\}\}/,
    "the toast offset must consume the measured reserve and fall back to the spacer-based value",
  );
  assert.match(
    app,
    /mutation\.observe\(scope, \{ childList: true, subtree: true \}\);/,
    "bars mount with a selection: the observer must catch their mount and unmount",
  );
  assert.match(app, /new ResizeObserver\(publish\)/, "a wrapping notice changes no child list: the bar boxes need a resize observer");
  assert.match(
    app,
    /return \(\) => \{\s*mutation\.disconnect\(\);\s*resize\?\.disconnect\(\);\s*root\.style\.removeProperty\("--toast-corner-reserve"\);\s*\};/,
    "cleanup must drop both observers and the published property",
  );
});
