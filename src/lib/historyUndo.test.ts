import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { HISTORY_UNDO_CAP } from "./historyUndo.ts";
import { pauseParked } from "./queueJobs.ts";

test("the frontend undo cap mirrors RecentDeletedJobs::CAP", () => {
  const commands = readFileSync(
    join(import.meta.dirname, "..", "..", "src-tauri", "src", "commands.rs"),
    "utf8",
  );
  assert.match(
    commands,
    new RegExp(`const CAP: usize = ${HISTORY_UNDO_CAP};`),
    "HISTORY_UNDO_CAP drifted from the backend graveyard capacity; bulk deletes could promise an undo that comes back partial",
  );
});

test("pauseParked is true only for a row the pause actually parked", () => {
  assert.equal(pauseParked({ status: "paused" }), true);
  assert.equal(pauseParked({ status: "done" }), false);
  assert.equal(pauseParked({ status: "failed" }), false);
  assert.equal(pauseParked({ status: "running" }), false);
});
