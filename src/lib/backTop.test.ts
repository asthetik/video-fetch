import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import {
  BACK_TOP_BUTTON_HEIGHT_PX,
  BACK_TOP_EDGE_OFFSET_PX,
  BACK_TOP_THRESHOLD_PX,
  BACK_TOP_TOP_MARGIN_PX,
  BATCH_BAR_GAP_PX,
  UPDATE_PROMPT_CHANGE_EVENT,
  backTopBottomPx,
  batchBarFor,
  liftedBottomPx,
  promptCardFor,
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

test("a batch bar scrolled above or near the viewport top falls back to the corner", () => {
  // Bar off the top (workbench scrolled past): the uncapped lift used to send
  // the button past the viewport's top edge.
  assert.equal(liftedBottomPx(900, -40), BACK_TOP_EDGE_OFFSET_PX);
  assert.equal(liftedBottomPx(900, -1), BACK_TOP_EDGE_OFFSET_PX);
  assert.equal(liftedBottomPx(900, 0), BACK_TOP_EDGE_OFFSET_PX);
  // Too high to lift above without leaving the top margin: keep the corner.
  const safeBarTop =
    BATCH_BAR_GAP_PX + BACK_TOP_BUTTON_HEIGHT_PX + BACK_TOP_TOP_MARGIN_PX;
  assert.equal(liftedBottomPx(900, safeBarTop - 1), BACK_TOP_EDGE_OFFSET_PX);
  assert.equal(
    liftedBottomPx(900, safeBarTop),
    900 - BACK_TOP_BUTTON_HEIGHT_PX - BACK_TOP_TOP_MARGIN_PX,
  );
  assert.ok(liftedBottomPx(900, safeBarTop) < 900);
});

test("the button lifts above a visible obstruction taller than the bar", () => {
  assert.equal(backTopBottomPx(900, []), BACK_TOP_EDGE_OFFSET_PX);
  assert.equal(backTopBottomPx(900, [null, undefined]), BACK_TOP_EDGE_OFFSET_PX);
  assert.equal(
    backTopBottomPx(900, [{ top: 843, height: 57 }]),
    57 + BATCH_BAR_GAP_PX,
  );
  // Update prompt card 124px tall, 16px from the bottom (top at y=760).
  assert.equal(
    backTopBottomPx(900, [{ top: 760, height: 124 }]),
    124 + BACK_TOP_EDGE_OFFSET_PX + BATCH_BAR_GAP_PX,
  );
  // With both the batch bar and the prompt visible, clear the higher one.
  assert.equal(
    backTopBottomPx(900, [
      { top: 843, height: 57 },
      { top: 760, height: 124 },
    ]),
    124 + BACK_TOP_EDGE_OFFSET_PX + BATCH_BAR_GAP_PX,
  );
  // A hidden card or a card scrolled off the top never lifts the button.
  assert.equal(
    backTopBottomPx(900, [{ top: 760, height: 0 }]),
    BACK_TOP_EDGE_OFFSET_PX,
  );
  assert.equal(
    backTopBottomPx(900, [{ top: -20, height: 124 }]),
    BACK_TOP_EDGE_OFFSET_PX,
  );
  // A card taller than the usable band leaves the button in its corner
  // instead of pushing it past the top edge.
  assert.equal(
    backTopBottomPx(900, [{ top: 10, height: 800 }]),
    BACK_TOP_EDGE_OFFSET_PX,
  );
  // Small viewport: the lift above a card still fits the top margin.
  assert.equal(
    backTopBottomPx(200, [{ top: 60, height: 124 }]),
    124 + BACK_TOP_EDGE_OFFSET_PX + BATCH_BAR_GAP_PX,
  );
});

test("promptCardFor resolves only the update prompt card from the root", () => {
  const card = { id: "prompt" } as unknown as HTMLElement;
  const rootWithCard = {
    querySelector(selector: string) {
      return selector === ".update-prompt" ? card : null;
    },
  } as unknown as ParentNode;
  assert.equal(promptCardFor(rootWithCard), card);
  const emptyRoot = {
    querySelector() {
      return null;
    },
  } as unknown as ParentNode;
  assert.equal(promptCardFor(emptyRoot), null);
});

test("back-to-top re-measures around the update prompt card", () => {
  const src = join(import.meta.dirname, "..");
  const button = readFileSync(
    join(src, "components", "BackToTopButton.tsx"),
    "utf8",
  );
  const prompt = readFileSync(
    join(src, "components", "UpdatePrompt.tsx"),
    "utf8",
  );
  assert.equal(UPDATE_PROMPT_CHANGE_EVENT, "videofetch:update-prompt-changed");
  assert.match(
    button,
    /const nextPrompt = promptCardFor\(\);\s*if \(nextPrompt !== prompt\) \{\s*if \(prompt\) observer\?\.unobserve\(prompt\);\s*prompt = nextPrompt;\s*if \(prompt\) observer\?\.observe\(prompt\);\s*\}/,
  );
  assert.match(
    button,
    /backTopBottomPx\(window\.innerHeight, \[\s*bar\?\.getBoundingClientRect\(\),\s*prompt\?\.getBoundingClientRect\(\),\s*\]\)/,
  );
  assert.match(
    button,
    /window\.addEventListener\(UPDATE_PROMPT_CHANGE_EVENT, update\);/,
  );
  assert.match(
    button,
    /window\.removeEventListener\(UPDATE_PROMPT_CHANGE_EVENT, update\);/,
  );
  // The prompt card announces mount/unmount after commit so the button can
  // re-measure both when it appears and when it leaves the corner.
  assert.match(
    prompt,
    /import \{ UPDATE_PROMPT_CHANGE_EVENT \} from "\.\.\/lib\/backTop";/,
  );
  assert.match(
    prompt,
    /new CustomEvent<boolean>\(UPDATE_PROMPT_CHANGE_EVENT, \{ detail: true \}\)/,
  );
  assert.match(
    prompt,
    /new CustomEvent<boolean>\(UPDATE_PROMPT_CHANGE_EVENT, \{ detail: false \}\)/,
  );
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
