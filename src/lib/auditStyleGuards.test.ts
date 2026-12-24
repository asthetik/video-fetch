import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join } from "node:path";

const read = (rel: string) =>
  readFileSync(join(import.meta.dirname, "..", rel), "utf8");
const strip = (css: string) => css.replace(/\/\*[\s\S]*?\*\//g, "");

const shellCss = strip(read("styles/shell.css"));
const pagesCss = strip(read("styles/pages.css"));
const componentsCss = strip(read("styles/components.css"));

test("WebKit scrollbar-gutter fallback keeps the 5px gutter", () => {
  assert.match(
    shellCss,
    /@supports\s+not\s+\(scrollbar-gutter:\s*stable\)\s*\{\s*\.main\s*\{\s*overflow-y:\s*scroll;\s*\}/,
  );
});

test("Safari without :focus-visible still shows the field focus ring", () => {
  assert.match(
    pagesCss,
    /@supports\s+not\s+selector\(:focus-visible\)\s*\{\s*\.field-input:focus\s*\{\s*box-shadow:\s*inset 0 0 0 1\.5px var\(--blue\);\s*\}/,
  );
});

test("the compact history tile badge outranks the generic thumb badge", () => {
  const rule =
    /\.thumb-tile \.thumb-badge \{([^}]*)\}/.exec(componentsCss)?.[1] ?? "";
  assert.match(rule, /right:\s*3px;/);
  assert.match(rule, /bottom:\s*2px;/);
  assert.match(rule, /font-size:\s*8px;/);
  assert.match(rule, /padding:\s*0 4px;/);
});

test("bottom-anchored controls lift above the update prompt card", () => {
  assert.match(
    pagesCss,
    /\.space-batch-spacer\s*\{[^}]*height:\s*calc\(57px \+ var\(--update-prompt-offset, 0px\)\);/,
  );
  assert.match(
    pagesCss,
    /\.space-batch-bar\s*\{[^}]*bottom:\s*var\(--update-prompt-offset, 0px\);/,
  );
  assert.match(
    pagesCss,
    /\.bili-batch-spacer\s*\{[^}]*height:\s*calc\(57px \+ var\(--update-prompt-offset, 0px\)\);/,
  );
  assert.match(
    pagesCss,
    /\.bili-batch-bar\s*\{[^}]*bottom:\s*var\(--update-prompt-offset, 0px\);/,
  );
  assert.match(
    pagesCss,
    /\.logs-jump-bottom\s*\{[^}]*bottom:\s*calc\(0\.75rem \+ var\(--update-prompt-offset, 0px\)\);/,
  );
  assert.match(
    pagesCss,
    /\.log-view\s*\{[^}]*padding-bottom:\s*calc\(2\.75rem \+ var\(--update-prompt-offset, 0px\)\);/,
  );
  assert.match(
    pagesCss,
    /\.sel-bar\s*\{[^}]*bottom:\s*calc\(14px \+ var\(--update-prompt-offset, 0px\)\);/,
  );
  assert.match(
    pagesCss,
    /\.history-page\s*\{[^}]*padding-bottom:\s*var\(--update-prompt-offset, 0px\);/,
  );
});
