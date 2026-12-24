import test from "node:test";
import assert from "node:assert/strict";
import {
  BACK_TOP_EDGE_OFFSET_PX,
  BACK_TOP_THRESHOLD_PX,
  BATCH_BAR_GAP_PX,
  batchBarFor,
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

function stubScope(className: string, bars: Record<string, object>) {
  return {
    matches(selector: string) {
      return selector === className;
    },
    querySelector(selector: string) {
      return bars[selector] ?? null;
    },
  };
}

function stubButton(scope: ReturnType<typeof stubScope> | null): Element {
  return {
    closest(selector: string) {
      return selector === ".bilibili-workbench, .space-list-block"
        ? scope
        : null;
    },
  } as unknown as Element;
}

test("batch bar resolves from the button's own view scope", () => {
  const workbenchBar = { id: "bili" };
  const listBar = { id: "youtube" };
  const workbench = stubButton(
    stubScope(".bilibili-workbench", { ".bili-batch-bar": workbenchBar }),
  );
  assert.equal(batchBarFor(workbench), workbenchBar);

  const listOnly = stubButton(
    stubScope(".space-list-block", { ".space-batch-bar": listBar }),
  );
  assert.equal(batchBarFor(listOnly), listBar);

  assert.equal(batchBarFor(stubButton(null)), null);
  // Each scope resolves only its own bar class: a stray list bar inside the
  // workbench must not lift the workbench button.
  const wrongBar = stubButton(
    stubScope(".bilibili-workbench", { ".space-batch-bar": listBar }),
  );
  assert.equal(batchBarFor(wrongBar), null);
});
