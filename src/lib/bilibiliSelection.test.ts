import test from "node:test";
import assert from "node:assert/strict";
import {
  BILIBILI_SELECTION_LIMIT_MESSAGE,
  MAX_BILIBILI_BATCH_SELECTION,
  toggleBilibiliSelection,
  toggleVisibleBilibiliSelection,
} from "./bilibiliSelection.ts";

const item = (n: number) => ({ bvid: `BV${String(n).padStart(10, "0")}` });

test("Bilibili single selection stops at the backend batch limit", () => {
  assert.equal(MAX_BILIBILI_BATCH_SELECTION, 500);
  assert.match(BILIBILI_SELECTION_LIMIT_MESSAGE, /500/);
  let selected = new Map<string, { bvid: string }>();
  for (let i = 0; i < MAX_BILIBILI_BATCH_SELECTION; i++) {
    const result = toggleBilibiliSelection(selected, item(i));
    assert.equal(result.limited, false);
    selected = result.selected;
  }
  assert.equal(selected.size, MAX_BILIBILI_BATCH_SELECTION);
  const over = toggleBilibiliSelection(
    selected,
    item(MAX_BILIBILI_BATCH_SELECTION),
  );
  assert.equal(over.limited, true);
  assert.equal(over.selected.size, MAX_BILIBILI_BATCH_SELECTION);
  const removed = toggleBilibiliSelection(selected, item(0));
  assert.equal(removed.limited, false);
  assert.equal(removed.selected.size, MAX_BILIBILI_BATCH_SELECTION - 1);
});

test("Bilibili select-all-visible clips at the limit and deselect-all clears", () => {
  const items = Array.from(
    { length: MAX_BILIBILI_BATCH_SELECTION + 50 },
    (_, i) => item(i),
  );
  const result = toggleVisibleBilibiliSelection(new Map(), items);
  assert.equal(result.limited, true);
  assert.equal(result.selected.size, MAX_BILIBILI_BATCH_SELECTION);

  // At the cap the select-all click is a limited no-op, not a hidden clear.
  const cappedAgain = toggleVisibleBilibiliSelection(result.selected, items);
  assert.equal(cappedAgain.limited, true);
  assert.equal(cappedAgain.selected.size, MAX_BILIBILI_BATCH_SELECTION);

  // When every visible row is selected, the checkbox is a real toggle-off.
  const visible = items.slice(0, MAX_BILIBILI_BATCH_SELECTION);
  const deselect = toggleVisibleBilibiliSelection(result.selected, visible);
  assert.equal(deselect.limited, false);
  assert.equal(deselect.selected.size, 0);

  const reselect = toggleVisibleBilibiliSelection(deselect.selected, items);
  assert.equal(reselect.limited, true);
  assert.equal(reselect.selected.size, MAX_BILIBILI_BATCH_SELECTION);
});
