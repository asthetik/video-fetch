import test from "node:test";
import assert from "node:assert/strict";
import {
  BACK_TOP_EDGE_OFFSET_PX,
  BACK_TOP_THRESHOLD_PX,
  BATCH_BAR_GAP_PX,
  liftedBottomPx,
  shouldShowBackTop,
} from "./backTop.ts";

test("back-to-top shows only past the 300px scroll threshold", () => {
  assert.equal(BACK_TOP_THRESHOLD_PX, 300);
  assert.equal(shouldShowBackTop(0), false);
  assert.equal(shouldShowBackTop(299), false);
  assert.equal(shouldShowBackTop(300), false);
  assert.equal(shouldShowBackTop(301), true);
  assert.equal(shouldShowBackTop(5000), true);
});

test("lifted bottom parks the button a fixed gap above the measured bar top", () => {
  // Bar flush with the viewport bottom (57px tall in a 900px viewport).
  assert.equal(liftedBottomPx(900, 843), 57 + BATCH_BAR_GAP_PX);
  // A wrapped, taller bar moves its top edge up and lifts the button further.
  assert.equal(liftedBottomPx(900, 830), 70 + BATCH_BAR_GAP_PX);
  assert.ok(liftedBottomPx(900, 830) > liftedBottomPx(900, 843));
  // Scroller bottom padding above the bar (bar top 86px above the bottom).
  assert.equal(liftedBottomPx(900, 814), 86 + BATCH_BAR_GAP_PX);
  // Never below the default corner offset.
  assert.equal(liftedBottomPx(400, 397), BACK_TOP_EDGE_OFFSET_PX);
  assert.equal(liftedBottomPx(400, 500), BACK_TOP_EDGE_OFFSET_PX);
});
