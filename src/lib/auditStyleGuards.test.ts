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
  // The queue list and the update notes reserve the gutter the same way, so
  // their fallback must exist too; it sits after their rules in pages.css
  // because shell.css loads first and would lose the cascade.
  const fallback = /@supports\s+not\s+\(scrollbar-gutter:\s*stable\)\s*\{\s*\.q-list,\s*\.update-notes-scroll\s*\{\s*overflow-y:\s*scroll;\s*\}/.exec(
    pagesCss,
  );
  assert.ok(fallback, "the queue list and notes box need the same fallback");
  assert.ok(
    fallback.index > pagesCss.indexOf(".update-notes-scroll {") &&
      fallback.index > pagesCss.indexOf(".q-list {"),
    "the fallback must follow the rules it overrides",
  );
  assert.match(pagesCss, /\.q-list\s*\{[^}]*scrollbar-gutter:\s*stable;/);
});

test("micro-transitions stop under reduced motion, including history and the switch knob", () => {
  assert.match(
    pagesCss,
    /\.q-expand svg,\s*\.done-toggle svg \{\s*transition: none;\s*\}/,
    "the queue chevron exemption must stay",
  );
  // The history rules share the exemption's specificity, so it only takes
  // effect after them.
  const historyBlock =
    /@media \(prefers-reduced-motion: reduce\) \{\s*\.h-expand svg,\s*\.h-card \.h-check,\s*\.h-actions \.icon-btn \{\s*transition: none;\s*\}/.exec(
      pagesCss,
    );
  assert.ok(
    historyBlock,
    "the history chevron, checkbox and hover actions must switch instantly like the queue chevron",
  );
  for (const rule of [
    ".h-card .h-check {",
    ".h-actions .icon-btn {",
    ".h-expand svg {",
  ]) {
    assert.ok(
      pagesCss.indexOf(rule) < historyBlock.index,
      `${rule} must precede the exemption it would otherwise override`,
    );
  }
  assert.match(
    componentsCss,
    /@media \(prefers-reduced-motion: reduce\) \{\s*\.btn,\s*\.icon-btn,\s*\.switch,\s*\.switch-knob,\s*\.segment-item,\s*\.format-select \{\s*transition: none;\s*\}/,
    "the knob animates on its own, so exempting only the .switch track leaves it sliding",
  );
  assert.ok(
    componentsCss.indexOf(".switch-knob {") <
      componentsCss.indexOf(".switch-knob,\n  .segment-item"),
    "the knob exemption must follow the knob's own transition",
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
    /\.logs-jump-bottom\s*\{[^}]*bottom:\s*max\(0\.75rem, var\(--update-prompt-offset, 0px\)\);/,
  );
  assert.match(
    pagesCss,
    /\.log-view\s*\{[^}]*padding-bottom:\s*calc\(2\.75rem \+ var\(--update-prompt-offset, 0px\)\);/,
  );
  assert.match(
    pagesCss,
    /\.sel-bar\s*\{[^}]*bottom:\s*max\(14px, var\(--update-prompt-offset, 0px\)\);/,
  );
  assert.match(
    pagesCss,
    /\.history-page\s*\{[^}]*padding-bottom:\s*var\(--update-prompt-offset, 0px\);/,
  );
});
