import test from "node:test";
import assert from "node:assert/strict";
import {
  MAX_YOUTUBE_BATCH_SELECTION,
  toggleCollectionSelection,
  toggleVisibleCollectionSelection,
} from "./youtubeSelection.ts";

const item = (n: number) => ({ video_id: `vid${String(n).padStart(8, "0")}` });

test("single selection stops at the backend batch limit", () => {
  assert.equal(MAX_YOUTUBE_BATCH_SELECTION, 500);
  let selected = new Map<string, { video_id: string }>();
  for (let i = 0; i < MAX_YOUTUBE_BATCH_SELECTION; i++) {
    const result = toggleCollectionSelection(selected, item(i));
    assert.equal(result.limited, false);
    selected = result.selected;
  }
  assert.equal(selected.size, MAX_YOUTUBE_BATCH_SELECTION);
  const over = toggleCollectionSelection(selected, item(MAX_YOUTUBE_BATCH_SELECTION));
  assert.equal(over.limited, true);
  assert.equal(over.selected.size, MAX_YOUTUBE_BATCH_SELECTION);
  const removed = toggleCollectionSelection(selected, item(0));
  assert.equal(removed.limited, false);
  assert.equal(removed.selected.size, MAX_YOUTUBE_BATCH_SELECTION - 1);
});

test("select-all-visible clips at the limit and deselect-all still clears", () => {
  const items = Array.from({ length: MAX_YOUTUBE_BATCH_SELECTION + 50 }, (_, i) =>
    item(i),
  );
  const result = toggleVisibleCollectionSelection(new Map(), items);
  assert.equal(result.limited, true);
  assert.equal(result.selected.size, MAX_YOUTUBE_BATCH_SELECTION);
  const deselect = toggleVisibleCollectionSelection(
    result.selected,
    items.slice(0, MAX_YOUTUBE_BATCH_SELECTION),
  );
  assert.equal(deselect.limited, false);
  assert.equal(deselect.selected.size, 0);
});
