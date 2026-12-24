import test from "node:test";
import assert from "node:assert/strict";
import {
  createActivityLogger,
  logTimeLabel,
  type UiLogEvent,
} from "./activityLog.ts";

test("logTimeLabel keeps the date with RFC3339 and space-separated timestamps", () => {
  assert.equal(
    logTimeLabel("2026-12-15T22:41:08.123+08:00"),
    "12-15 22:41:08",
  );
  assert.equal(logTimeLabel("2026-12-15 22:41:08"), "12-15 22:41:08");
  assert.equal(logTimeLabel("22:41:08"), "22:41:08");
  assert.equal(logTimeLabel("opaque"), "opaque");
});

test("logTimeLabel disambiguates rotated-file rows from different days", () => {
  // Size-rotated app.old.log can span days: identical clock times must not
  // collapse to the same label.
  const dayOne = logTimeLabel("2026-12-14T22:41:08.123+08:00");
  const dayTwo = logTimeLabel("2026-12-15T22:41:08.123+08:00");
  assert.notEqual(dayOne, dayTwo);
  assert.equal(dayOne, "12-14 22:41:08");
  assert.equal(dayTwo, "12-15 22:41:08");
});

test("logUi defaults to error level (whitelist-safe default)", async () => {
  const seen: UiLogEvent[] = [];
  const logger = createActivityLogger({
    flushFn: async (events) => {
      seen.push(...events);
    },
  });
  logger.logUi("cat", "no level passed");
  await logger.flushNow();
  assert.equal(seen.length, 1);
  assert.equal(seen[0].level, "error");
});

test("flushes when batch size is reached", async () => {
  const seen: UiLogEvent[] = [];
  const logger = createActivityLogger({
    flushFn: async (events) => {
      seen.push(...events);
    },
  });
  for (let i = 0; i < 20; i++) {
    logger.logUi("click", `m${i}`, "debug");
  }
  await logger.flushNow();
  assert.equal(seen.length, 20);
});

test("drops events beyond the queue cap while a flush is pending", async () => {
  const seen: UiLogEvent[] = [];
  const resolvers: Array<() => void> = [];
  const logger = createActivityLogger({
    flushFn: (events) =>
      new Promise<void>((resolve) => {
        seen.push(...events);
        resolvers.push(resolve);
      }),
  });
  for (let i = 0; i < 500; i++) {
    logger.logUi("click", `m${i}`, "debug");
  }
  while (resolvers.length) {
    resolvers.shift()!();
  }
  // Let the in-flight flush finish (it clears `flushing` in its finally).
  await Promise.resolve();
  const pending = logger.flushNow();
  while (resolvers.length) {
    resolvers.shift()!();
  }
  await pending;
  assert.equal(seen.length, 220);
  assert.equal(seen[seen.length - 1].message, "m219");
});

test("error throttling logs once then a summary after the window", async () => {
  let t = 0;
  const seen: UiLogEvent[] = [];
  const logger = createActivityLogger({
    flushFn: async (events) => {
      seen.push(...events);
    },
    nowFn: () => t,
  });
  logger.reportJsError("error", "boom");
  t = 30_000;
  logger.reportJsError("error", "boom");
  t = 61_000;
  logger.reportJsError("error", "boom");
  await logger.flushNow();
  assert.equal(seen.filter((e) => e.message.includes("期间重复 1 次")).length, 1);
  assert.equal(seen.filter((e) => e.message.startsWith("error: boom")).length, 3);
});
