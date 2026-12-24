import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join } from "node:path";

// Scheme C history rows: a round status badge replaces the old text pill,
// failed rows expose an inline text retry button, and the clear action uses
// the unified 清空记录 wording. Node tests cannot mount React, so the row
// markup is pinned in source.
const SOURCE = join(import.meta.dirname, "..", "pages", "HistoryPage.tsx");
const src = readFileSync(SOURCE, "utf8");

test("history rows render a labeled status badge", () => {
  assert.match(src, /className=\{`h-status \$\{statusClass\}`\}/);
  assert.match(
    src,
    /role="img"\s+aria-label=\{statusLabel\}\s+title=\{statusLabel\}/,
    "the status badge must keep its label for assistive tech and a tooltip for sighted users",
  );
  assert.match(
    src,
    /const statusLabel =\s*job\.status === "running"\s*\?\s*`\$\{STATUS_LABEL\[job\.status\]\} \$\{pct\}%`\s*:\s*STATUS_LABEL\[job\.status\];/,
    "the running percentage must ride on the badge label because the visible chip is aria-hidden",
  );
  assert.match(
    src,
    /<span className=\{`q-chip \$\{job\.status\}`\} aria-hidden="true">/,
    "the visible active chip is hidden from screen readers to avoid repeating the status label",
  );
});

test("failed history rows expose an inline text retry button", () => {
  assert.equal(
    [...src.matchAll(/data-action="retry-job"/g)].length,
    1,
    "history keeps exactly one retry entry point",
  );
  assert.match(
    src,
    /className="btn btn-sm q-retry"\s+data-action="retry-job"/,
    "retry is a visible text button, not a hover-only icon",
  );
  assert.match(src, /<RefreshCw size=\{14\} strokeWidth=\{2\} \/>\s+重试/);
});

test("the history clear action uses the 清空记录 label", () => {
  assert.match(
    src,
    /data-action="clear-finished"[\s\S]{0,260}?清空记录/,
  );
});

test("the clear menu offers failed, completed, and all scopes", () => {
  for (const scope of ["failed", "done", "all"]) {
    assert.match(
      src,
      new RegExp(`data-action="clear-scope"\\s+data-scope="${scope}"`),
      `the clear menu must expose the ${scope} scope`,
    );
  }
  assert.match(src, /清空失败记录/);
  assert.match(src, /清空已完成记录/);
  assert.match(src, /清空全部记录/);
});
