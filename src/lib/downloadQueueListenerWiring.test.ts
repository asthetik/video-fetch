import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join } from "node:path";

// The download://progress listener's unlisten resolves asynchronously; a
// plain `unlisten = fn` store inside .then() loses it when the effect
// cleanup already ran (React.StrictMode doubles every mount), leaking a
// global listener that keeps calling loadJobs() on an unmounted component.
// Node tests cannot mount React, so the wiring is pinned in source (see
// homeListenerWiring.test.ts and listenerBag.test.ts for the behavior).
// The queue's listeners live in the shared feed hook; DownloadQueue renders
// from it, so the wiring pin follows the effect.
const SOURCE = join(import.meta.dirname, "..", "hooks", "useJobFeed.ts");
const src = readFileSync(SOURCE, "utf8");

test("the progress listener registers through the bag", () => {
  assert.match(
    src,
    /\.then\(listeners\.track\)/,
    "registration must go through the bag",
  );
  const tracked = (src.match(/\.then\(listeners\.track\)/g) ?? []).length;
  const listens = (src.match(/\blisten(?:<[^>]*>)?\("/g) ?? []).length;
  assert.equal(listens, 2, "the feed registers the progress and restored listeners");
  assert.equal(
    tracked,
    listens,
    "every listen() registration (including an untyped one) must be tracked by the bag",
  );
  assert.match(
    src,
    /const listeners = createListenerBag\(\);/,
    "the bag must be created",
  );
  // Creation alone proves nothing about WHERE: a bag hoisted to component
  // scope stays disposed forever after the first unmount and silently stops
  // tracking. It must be the first statement of the effect.
  // Indentation pins the scope: a body statement sits at 4+ spaces, a
  // hoisted one at 2 (prettier-consistent throughout the repo).
  const created = src.match(/^( +)const listeners = createListenerBag\(\);/m);
  assert.ok(created, "the creation line must exist");
  assert.ok(
    created[1].length >= 4,
    "the bag must be created inside the effect body, not hoisted to component scope",
  );
  assert.doesNotMatch(
    src,
    /unlisten = fn/,
    "a stored late unlisten leaks when cleanup already ran",
  );
});

test("the effect cleanup disposes the bag", () => {
  assert.match(
    src,
    /return \(\) => \{[\s\S]{0,200}?listeners\.dispose\(\);\s*\};/,
    "cleanup must dispose the bag so late unlistens are called immediately",
  );
});
