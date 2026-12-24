import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join } from "node:path";

// The redesigned history page adds row selection + bulk delete with undo, a
// scoped clear menu, batch rows, and a pause action for active rows. Node
// tests cannot mount React, so the wiring is pinned in source. Each assertion
// names the behavior its regression would break.
const SOURCE = join(import.meta.dirname, "..", "pages", "HistoryPage.tsx");
const src = readFileSync(SOURCE, "utf8");

function sliceBetween(startMarker: string, endMarker: string): string {
  const start = src.indexOf(startMarker);
  assert.notEqual(start, -1, `missing marker: ${startMarker}`);
  const end = src.indexOf(endMarker, start);
  assert.notEqual(end, -1, `missing end marker: ${endMarker}`);
  return src.slice(start, end);
}

test("selection bar exposes bulk delete and clear selection over selected terminal rows", () => {
  assert.match(src, /className="sel-bar" role="region" aria-label="批量操作"/);
  const bar = sliceBetween('className="sel-bar"', "</div>\n      )}");
  assert.match(bar, /data-action="delete-selected"/);
  assert.match(bar, /data-action="clear-selection"/);
  assert.match(bar, /已选 \{selectedCount\} 项/);
  // Selection is derived against existing terminal rows only, so counter and
  // delete action can never reference rows that reloaded away.
  assert.match(
    src,
    /const selectedJobs = useMemo\(\s*\(\) => terminalJobs\.filter\(\(j\) => selected\.has\(j\.id\)\),/,
  );
  // Only terminal rows render a checkbox; active rows keep a spacer so the
  // status badges stay aligned.
  const row = sliceBetween("function renderRow(", "function renderBatchBadge(");
  assert.match(row, /<span className="h-check-slot" aria-hidden="true" \/>/);
  assert.match(row, /data-check="job"/);
});

test("batch delete targets finished history rows only", () => {
  const apply = sliceBetween(
    "async function applyDeleteBatch(",
    "async function applyDeleteSelected(",
  );
  assert.match(
    apply,
    /j\.status === "done" \|\| j\.status === "failed"/,
    "batch delete must not cancel active children that history has no per-row delete for",
  );
  const pending = sliceBetween(
    "const pendingBatch = useMemo(",
    "useEffect(() => {\n    if (finishedTotal === 0",
  );
  assert.match(pending, /j\.status === "done" \|\| j\.status === "failed"/);
});

test("batch and multi-select deletes are undoable through the backend graveyard", () => {
  const batch = sliceBetween(
    "async function applyDeleteBatch(",
    "async function applyDeleteSelected(",
  );
  assert.match(batch, /undoToast\(succeeded\.map\(\(j\) => j\.id\)\)/);
  assert.match(batch, /已删除 \$\{succeeded\.length\} 条批次记录 · 本地文件不受影响/);
  const selected = sliceBetween(
    "async function applyDeleteSelected(",
    "function renderByLine(",
  );
  assert.match(selected, /已删除 \$\{succeeded\.length\} 条任务记录 · 本地文件不受影响/);
  assert.match(selected, /undoToast\(succeeded\.map\(\(j\) => j\.id\)\)/);
  const undo = sliceBetween("async function undoDeletedJobs(", "function undoToast(");
  assert.match(undo, /await api\.restoreDeletedJob\(id\)/);
  assert.match(undo, /await loadJobs\(\{ force: true \}\)/);
  assert.match(undo, /已恢复 \$\{restored\} 条任务记录/);
  // The graveyard evicts entries beyond its cap, so larger bulk deletes must
  // not offer an undo action that would come back partial.
  const toast = sliceBetween("function undoToast(", "async function applyDeleteBatch(");
  assert.match(toast, /ids\.length > HISTORY_UNDO_CAP/);
  assert.match(toast, /duration: 8000/);
});

test("partial bulk-delete failures keep survivor state honest and offer undo only for deleted rows", () => {
  for (const [start, end] of [
    ["async function applyDeleteBatch(", "async function applyDeleteSelected("],
    ["async function applyDeleteSelected(", "function renderByLine("],
  ] as const) {
    const block = sliceBetween(start, end);
    assert.match(
      block,
      /const \{ succeeded, firstError \} = await deleteJobList\(/,
      "each delete must record which rows actually succeeded",
    );
    assert.match(
      block,
      /if \(succeeded\.length > 0\) \{[\s\S]*?setAllJobs\(\(prev\) => prev\.filter\(\(j\) => !ids\.has\(j\.id\)\)\);/,
      "only succeeded ids leave local state",
    );
    assert.match(
      block,
      /onJobsChanged\?\.\(\);\n[\s\S]*?if \(firstError === null\) \{[\s\S]*?\} else if \(succeeded\.length === 0\) \{[\s\S]*?\} else \{/,
      "both the success and the partial-failure branch report outcomes",
    );
    assert.match(block, /undoToast\(succeeded\.map\(\(j\) => j\.id\)\)/);
  }
});

test("active rows pause through pauseJob and only a parked row toasts success", () => {
  const pause = sliceBetween("async function handlePause(", "async function handleCancel(");
  assert.match(pause, /const updated = await api\.pauseJob\(job\.id\)/);
  assert.match(pause, /if \(pauseParked\(updated\)\)/);
  assert.match(pause, /任务已结束，未执行暂停/);
  assert.match(pause, /已暂停：\$\{jobLabel\(job\)\}（可在下载队列中继续）/);
  // The page must not compare against "paused" itself (see
  // historyCancelWiring): that decision lives in pauseParked.
  assert.doesNotMatch(pause, /["']paused["']/);
  const row = sliceBetween("function renderRow(", "function renderBatchBadge(");
  assert.match(row, /action="pause-job"/);
});

test("history reloads drop stale responses that settle after a newer reload", () => {
  const load = sliceBetween("const loadJobs = useCallback(", "useEffect(() => {\n    void loadJobs();");
  assert.match(load, /const seq = \+\+loadSeqRef\.current;/);
  assert.equal(
    (load.match(/if \(seq !== loadSeqRef\.current\) \{\n\s+return;\n\s+\}/g) ?? []).length,
    2,
    "success and error paths must drop a stale list response",
  );
  assert.match(
    load,
    /if \(seq === loadSeqRef\.current\) \{\n\s+setLoading\(false\);\n\s+\}/,
    "a stale response must not settle the loading state of a newer reload",
  );
});

test("terminal events and mutations drop in-flight pre-change snapshots", () => {
  assert.match(
    src,
    /import \{\s*invalidateJobListLoader,\s*loadJobsFromStore,\s*\} from "\.\.\/lib\/jobListLoader";/,
    "history uses the shared loader's invalidation seam",
  );
  const invalidate = sliceBetween(
    "const invalidateInFlightLoad = useCallback(",
    "// The first history frame",
  );
  assert.match(
    invalidate,
    /loadSeqRef\.current \+= 1;\s*invalidateJobListLoader\(\);[\s\S]{0,240}?setLoading\(false\);/,
    "invalidating drops the generation, the loader slot and any stuck spinner together",
  );
  const progress = sliceBetween(
    'void listen<DownloadProgressPayload>("download://progress"',
    "// An undo on one surface must refresh the other",
  );
  assert.match(
    progress,
    /if \(patch\.status === "done" \|\| patch\.status === "failed"\) \{[\s\S]{0,180}?void loadJobs\(\{ force: true \}\);/,
    "a terminal patch must force a fresh list instead of attaching to a pre-terminal snapshot",
  );
  const pause = sliceBetween("async function handlePause(", "async function handleCancel(");
  assert.match(
    pause,
    /const updated = await api\.pauseJob\(job\.id\);\s*invalidateInFlightLoad\(\);/,
  );
  const cancel = sliceBetween("async function handleCancel(", "async function handleRetry(");
  assert.match(
    cancel,
    /const updated = await api\.cancelJob\(id\);\s*invalidateInFlightLoad\(\);/,
  );
  const retry = sliceBetween("async function handleRetry(", "function clearConfirmMessage(");
  assert.match(
    retry,
    /const updated = await api\.retryJob\(job\.id\);\s*invalidateInFlightLoad\(\);/,
  );
  const singleDelete = sliceBetween("async function applyDelete(", "async function undoDelete(");
  assert.match(
    singleDelete,
    /await api\.deleteJob\(job\.id, choice === "record_and_file"\);\s*invalidateInFlightLoad\(\);/,
  );
  const batchDelete = sliceBetween(
    "async function applyDeleteBatch(",
    "async function applyDeleteSelected(",
  );
  assert.match(
    batchDelete,
    /if \(succeeded\.length > 0\) \{[\s\S]{0,200}?invalidateInFlightLoad\(\);\s*setExpanded\(/,
    "a batch delete that removed rows must invalidate before its optimistic filter",
  );
  const selectedDelete = sliceBetween(
    "async function applyDeleteSelected(",
    "function renderByLine(",
  );
  assert.match(
    selectedDelete,
    /if \(succeeded\.length > 0\) \{[\s\S]{0,200}?invalidateInFlightLoad\(\);\s*setSelected\(/,
    "a multi-select delete that removed rows must invalidate before its optimistic filter",
  );
});

test("batch children format their time against the batch's section anchor", () => {
  const batch = sliceBetween("function renderBatch(", "const pendingBatchFolder");
  assert.match(
    batch,
    /renderRow\(job, false, timeJob\)/,
    "expanded children must receive the anchor day the section label names",
  );
  assert.match(
    src,
    /function renderMeta\(\s*job: DownloadJob,\s*active: boolean,\s*sectionAnchor: DownloadJob \| null = null,\s*\) \{/,
  );
  assert.match(
    src,
    /<span>\{formatHistoryTime\(job, undefined, sectionAnchor\)\}<\/span>/,
    "row time formatting must compare the row's day with the section anchor",
  );
  assert.match(
    src,
    /function renderRow\(\s*job: DownloadJob,\s*active: boolean,\s*sectionAnchor: DownloadJob \| null = null,\s*\) \{/,
  );
});

test("closing the clear-records confirmation restores focus to the toolbar trigger", () => {
  assert.match(src, /const clearButtonRef = useRef<HTMLButtonElement>\(null\);/);
  assert.match(
    src,
    /data-action="clear-finished"[\s\S]{0,120}?ref=\{clearButtonRef\}/,
    "the menu trigger must hold the ref used as the dialog opener",
  );
  assert.match(
    src,
    /<ConfirmDialog\s+open=\{confirmClear !== null\}\s+opener=\{clearButtonRef\.current\}/,
    "the clear dialog needs the explicit opener because its focused menuitem unmounts with the menu",
  );
});

test("the chosen clear scope reaches the backend and forces a fresh reload", () => {
  const clear = sliceBetween(
    "async function handleClearFinished(",
    "function askClear(",
  );
  assert.match(
    clear,
    /const result = await api\.clearFinishedJobs\(\s*null,\s*scope === "all" \? null : scope,?\s*\);/,
    "the menu scope must ride the status argument, not always send null",
  );
  assert.match(clear, /已清空 \$\{result\.cleared\} 条记录/);
  assert.match(
    clear,
    /toast\.success\(`已清空 \$\{result\.cleared\} 条记录`\);\n[\s\S]{0,160}?await loadJobs\(\{ force: true \}\);/,
    "a reload started before the delete must not resurrect cleared rows",
  );
});

test("batch checkbox drives indeterminate state and toggles the whole terminal batch", () => {
  const batch = sliceBetween("function renderBatch(", "const pendingBatchFolder");
  assert.match(batch, /el\.indeterminate = someSel && !allSel;/);
  assert.match(
    batch,
    /const selectionIds = entity\.jobs\s*\.filter\(\(j\) => j\.status === "done" \|\| j\.status === "failed"\)\s*\.map\(\(j\) => j\.id\);/,
    "batch selection must cover the batch's finished rows, not the filtered window",
  );
  assert.match(batch, /onChange=\{\(\) => toggleSelectedJobs\(selectionIds, !allSel\)\}/);
  assert.match(batch, /aria-expanded=\{isExpanded\}/);
  assert.match(batch, /data-check="batch"/);
  assert.match(
    batch,
    /renderRow\(job, false, timeJob\)/,
    "children carry no batch flag; the shared multi-P set decides their P badge, and the batch anchor keeps cross-day child times dated",
  );
  assert.match(
    batch,
    /\{entity\.multiPage && \(\s*<span className="p-badge">\{countBadge\}<\/span>\s*\)\}/,
    "collection titles already end in · N 项, so only multi-P rows add the count badge",
  );
  assert.match(
    batch,
    /uploaders\.length > 1\s*\? "多位 UP 主"\s*: uploaders\[0\]/,
    "a single shared uploader wins over an empty newest-row uploader",
  );
});
