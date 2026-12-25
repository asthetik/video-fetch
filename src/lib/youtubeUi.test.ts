import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join } from "node:path";

const SRC = join(import.meta.dirname, "..");
const card = readFileSync(join(SRC, "components", "VideoCard.tsx"), "utf8");
const urlBar = readFileSync(join(SRC, "components", "UrlBar.tsx"), "utf8");
const home = readFileSync(join(SRC, "pages", "HomePage.tsx"), "utf8");

test("YouTube cards hide FLAC and use platform-aware default selection", () => {
  assert.match(card, /const allowFlac = allowFlacForPlatform\(meta\.platform\);/);
  assert.match(card, /\.filter\(\(fmt\) => allowFlac \|\| fmt !== "flac"\)/);
  assert.match(card, /pickDefaultFormat\(meta\.formats, meta\.platform\)/);
});

test("single-page sources do not use multi-part validation copy", () => {
  assert.match(
    card,
    /const suffix = meta\.pages\.length > 1 \? "并至少勾选一个分 P" : "";/,
  );
});

test("composer accepts per-source placeholder and glyph from config", () => {
  assert.match(urlBar, /placeholder\?: string;/);
  assert.match(urlBar, /icon\?: ReactNode;/);
  assert.match(home, /const sourceConfig = SOURCE_CONFIGS\[runtime\.id\];/);
  assert.match(home, /placeholder=\{sourceConfig\.placeholder\}/);
  assert.match(home, /icon=\{sourceConfig\.icon\}/);
});


test("new-download signal is scoped to the target source page only", () => {
  const app = readFileSync(join(SRC, "App.tsx"), "utf8");
  assert.match(app, /newDownloadSignal=\{newDownloadSignals\[id\]\}/);
  assert.match(app, /bumpSourceSignal\(signals, target\)/);
  assert.ok(!app.includes("newDownloadSignal={newDownloadSignal}"));
});

test("source switching retires hidden resolves and keys the shared queue", () => {
  const app = readFileSync(join(SRC, "App.tsx"), "utf8");
  const block = /if \(otherSourceActive && !prev\) \{([\s\S]*?)\n    \}/.exec(home)?.[1];
  assert.ok(block, "HomePage must retire in-flight resolves on source switch");
  assert.match(block, /discardResolve\(\);/);
  // The input still holds the URL when the page returns: without retiring
  // UrlBar's pending attempt too, Enter and a re-paste are gated as "already
  // resolving" until the superseded backend resolve settles.
  assert.match(
    block,
    /discardResolve\(\);\s*setDiscardSignal\(\(n\) => n \+ 1\);/,
    "the same effect must bump the UrlBar discard signal",
  );
  assert.match(home, /<UrlBar[\s\S]{0,600}?discardSignal=\{discardSignal\}/);
  assert.match(app, /sourceKey=\{activeSource \?\? "global"\}/);
});

test("source pages reject links owned by another source or unknown hosts", () => {
  assert.match(home, /const rejection = sourceRejectionForUrl\(runtime\.id, nextUrl\);/);
  assert.match(home, /if \(rejection\)/);
});
