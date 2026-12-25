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
  // The per-row restored events are ignored during the loop, so the loop
  // itself lands every restored row through one trailing forced reload.
  assert.match(undo, /dropInFlightLoad\(\);\s*scheduleForcedReload\(\);\s*onJobsChanged\?\.\(\);/);
  assert.doesNotMatch(undo, /loadJobs\(/, "one reload per undo: no immediate load beside the trailing one");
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
  const drop = sliceBetween(
    "const dropInFlightLoad = useCallback(",
    "// Debounce a burst of drops",
  );
  assert.match(
    drop,
    /loadSeqRef\.current \+= 1;\s*invalidateJobListLoader\(\);/,
    "invalidating drops the generation and the loader slot together",
  );
  const invalidate = sliceBetween(
    "const invalidateInFlightLoad = useCallback(",
    "// A reload armed right before unmounting",
  );
  assert.match(
    invalidate,
    /dropInFlightLoad\(\);\s*setLoading\(false\);\s*scheduleForcedReload\(\);/,
    "a mutation drops the generation, the loader slot and any stuck spinner together, then re-issues the load",
  );
  const progress = sliceBetween(
    'void listen<DownloadProgressPayload>("download://progress"',
    "// An undo on one surface must refresh the other",
  );
  assert.match(
    progress,
    /if \(patch\.status === "done" \|\| patch\.status === "failed"\) \{[\s\S]{0,420}?dropInFlightLoad\(\);\s*scheduleForcedReload\(\);/,
    "a terminal patch must drop pre-terminal snapshots now and schedule a forced reload instead of attaching to one",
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
  assert.match(
    retry,
    /setSelected\(\(prev\) => \{[\s\S]{0,160}?next\.delete\(job\.id\);/,
    "a retried row must leave the selection: kept, the finished row comes back pre-selected under the sel-bar",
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

test("terminal bursts and mutations coalesce into one trailing forced reload", () => {
  // One forced full-table list_jobs per terminal event (a batch settling or
  // being cancelled emits one per row) froze the window; the queue feed's
  // useJobFeed debounces the same storm and history mirrors it.
  const schedule = sliceBetween(
    "const scheduleForcedReload = useCallback(",
    "// A mutation drops its pre-mutation snapshot",
  );
  assert.match(
    schedule,
    /const now = Date\.now\(\);[\s\S]*?if \(now - firstAt < FORCED_RELOAD_MAX_WAIT_MS\) \{\s*clearTimeout\(forcedReloadTimerRef\.current\);\s*\} else \{\s*return;\s*\}/,
    "a burst may reset the trailing timer only until the max wait, so the reload is never starved",
  );
  assert.match(
    schedule,
    /if \(forcedReloadTimerRef\.current !== null\) \{[\s\S]*?\} else \{\s*forcedReloadFirstAtRef\.current = now;\s*\}\s*forcedReloadTimerRef\.current = setTimeout\(/,
    "the first drop of a burst must record its arrival time: without that start every later drop reads firstAt as now, resets the timer and a continuous stream postpones the reload forever",
  );
  assert.equal(
    (schedule.match(/forcedReloadFirstAtRef\.current = now;/g) ?? []).length,
    1,
    "only the first drop of a burst records the start: a copy on every drop would starve the reload the same way",
  );
  assert.match(
    schedule,
    /forcedReloadTimerRef\.current = setTimeout\(\(\) => \{\s*forcedReloadTimerRef\.current = null;\s*forcedReloadFirstAtRef\.current = null;\s*void loadJobs\(\{ force: true \}\);\s*\}, FORCED_RELOAD_DELAY_MS\);/,
    "the trailing reload must be forced: it must not attach to a pre-event snapshot",
  );
  const progress = sliceBetween(
    'void listen<DownloadProgressPayload>("download://progress"',
    "// An undo on one surface must refresh the other",
  );
  assert.doesNotMatch(
    progress,
    /loadJobs\(\{ force: true \}\)/,
    "the progress handler must not issue a forced list_jobs per event",
  );
  const restored = sliceBetween(
    'void listen<string>("download://restored"',
    "return () => {",
  );
  assert.match(
    restored,
    /dropInFlightLoad\(\);\s*scheduleForcedReload\(\);/,
    "a restore drops the pre-restore snapshot and lands through the same trailing reload",
  );
  assert.match(
    src,
    /useEffect\(\s*\(\) => \(\) => \{\s*if \(forcedReloadTimerRef\.current !== null\) \{\s*clearTimeout\(forcedReloadTimerRef\.current\);/,
    "an armed reload must be cleared on unmount instead of firing list_jobs for a page that is gone",
  );
});

test("a mutation issues one forced reload: an immediate one replaces the trailing reload it already armed", () => {
  // invalidateInFlightLoad arms a trailing forced reload; a second immediate
  // loadJobs({ force: true }) from the same mutation sent the full-table
  // request twice, once now and once when the timer fired. A terminal event
  // arming that timer while a delete, a clear or an all-failed bulk loop was
  // in flight did the same to their direct loads.
  const flush = sliceBetween(
    "const flushForcedReload = useCallback(",
    "// A mutation drops its pre-mutation snapshot",
  );
  assert.match(
    flush,
    /if \(forcedReloadTimerRef\.current !== null\) \{\s*clearTimeout\(forcedReloadTimerRef\.current\);\s*forcedReloadTimerRef\.current = null;\s*forcedReloadFirstAtRef\.current = null;\s*\}\s*return loadJobs\(\{ force: true \}\);/,
    "the immediate forced reload must cancel the armed trailing one first",
  );
  // The scheduler owns every forced load — its trailing timer and its
  // flush — so no other path can stack a request beside an armed reload.
  const schedule = sliceBetween(
    "const scheduleForcedReload = useCallback(",
    "// The forced reload a mutation needs now",
  );
  assert.equal(
    (schedule.match(/loadJobs\(\{ force: true \}\)/g) ?? []).length,
    1,
    "the trailing timer issues its forced load",
  );
  assert.equal(
    (flush.match(/loadJobs\(\{ force: true \}\)/g) ?? []).length,
    1,
    "the flush issues its forced load",
  );
  assert.equal(
    (src.match(/loadJobs\(\{ force: true \}\)/g) ?? []).length,
    2,
    "a direct loadJobs({ force: true }) anywhere else would stack a second request beside an armed reload",
  );
  for (const [start, end] of [
    ["async function applyDeleteBatch(", "async function applyDeleteSelected("],
    ["async function applyDeleteSelected(", "function renderByLine("],
  ] as const) {
    const block = sliceBetween(start, end);
    const branches =
      /if \(firstError === null\) \{[\s\S]*?\} else if \(succeeded\.length === 0\) \{([\s\S]*?)\} else \{([\s\S]*?)\n {6}\}/.exec(
        block,
      );
    assert.ok(branches, "a bulk delete must report a partial failure separately");
    assert.match(branches[2], /await flushForcedReload\(\);/);
    assert.doesNotMatch(
      branches[2],
      /loadJobs\(/,
      "the partial-failure branch follows a succeeded part that already armed the trailing reload: it must flush that reload, not stack a second request",
    );
    assert.match(
      branches[1],
      /await flushForcedReload\(\);/,
      "nothing deleted arms no trailing reload of its own, but a terminal event meanwhile may have: the all-failed branch must replace that reload, not stack a direct load beside it",
    );
    assert.doesNotMatch(branches[1], /loadJobs\(/);
  }
  const singleDelete = sliceBetween("async function applyDelete(", "async function undoDelete(");
  assert.match(
    singleDelete,
    /\} catch \(err\) \{\s*toast\.error\(toErrorMessage\(err\)\);\s*await flushForcedReload\(\);\s*\}/,
    "a failed row delete goes through the scheduler as well",
  );
  assert.doesNotMatch(singleDelete, /loadJobs\(/);
  const clear = sliceBetween("async function handleClearFinished(", "function askClear(");
  assert.match(clear, /await flushForcedReload\(\);\s*onJobsChanged\?\.\(\);/);
  assert.doesNotMatch(
    clear,
    /loadJobs\(/,
    "a clear in flight while a terminal event armed its reload must still send one request",
  );
});

test("a restore this page issued itself arms exactly one reload, whatever order its event arrives in", () => {
  // The backend emits download://restored before the restore call returns.
  // With the listener and the undo path each arming a trailing reload, two
  // went out whenever the pair fell more than the trailing delay apart. The
  // undo path records its ids before the call, and the listener consumes the
  // event of a recorded id instead of arming its own reload.
  assert.match(src, /const ownRestoresRef = useRef\(new Set<string>\(\)\);/);
  const restored = sliceBetween(
    'void listen<string>("download://restored"',
    "return () => {",
  );
  assert.match(
    restored,
    /\(event\) => \{\s*if \(ownRestoresRef\.current\.delete\(event\.payload\)\) \{\s*return;\s*\}(?:\s*\/\/[^\n]*)*\s*dropInFlightLoad\(\);\s*scheduleForcedReload\(\);/,
    "the event of an own restore must be consumed before the arming pair runs",
  );
  const undoSingle = sliceBetween(
    "async function undoDelete(",
    "// Group/multi deletes are explicitly non-atomic",
  );
  assert.match(
    undoSingle,
    /async function undoDelete\(id: string\) \{\s*ownRestoresRef\.current\.add\(id\);\s*try \{\s*await api\.restoreDeletedJob\(id\);/,
    "the id must be recorded before the call: the event can arrive before the response",
  );
  assert.match(
    undoSingle,
    /\} catch \(err\) \{\s*ownRestoresRef\.current\.delete\(id\);\s*toast\.error/,
    "a failed restore emits no event and must not leave its id recorded",
  );
  assert.match(undoSingle, /\} finally \{[\s\S]*?dropInFlightLoad\(\);\s*scheduleForcedReload\(\);\s*\}/);
  assert.doesNotMatch(undoSingle, /loadJobs\(/);
  const undoMulti = sliceBetween("async function undoDeletedJobs(", "function undoToast(");
  assert.match(
    undoMulti,
    /for \(const id of ids\) \{\s*ownRestoresRef\.current\.add\(id\);\s*try \{\s*await api\.restoreDeletedJob\(id\);[\s\S]*?\} catch \{\s*ownRestoresRef\.current\.delete\(id\);\s*failed \+= 1;\s*\}\s*\}/,
    "every row of a multi undo records its id, and a failed one drops it",
  );
  assert.match(undoMulti, /dropInFlightLoad\(\);\s*scheduleForcedReload\(\);\s*onJobsChanged\?\.\(\);/);
  assert.doesNotMatch(undoMulti, /loadJobs\(/);
});

test("a selection deleted out of a collapsed batch arms the batch row's focus hand-off", () => {
  // The batch checkbox selects children a collapsed batch never renders, so
  // no removed id is in the DOM order and the plain plan leaves only the
  // page title. The batch row stands in for them.
  const arm = sliceBetween("function armRowFocus(", "function rowActionButton(");
  assert.match(
    arm,
    /const hiddenBatchId = rowIds\.some\(\(id\) => removedIds\.has\(id\)\)\s*\? null\s*: \(allJobs\.find\(\(j\) => j\.id === anchorId\)\?\.batch_id \?\? null\);/,
    "only a removal the DOM order does not show looks up the anchor's batch",
  );
  assert.match(
    arm,
    /if \(hiddenBatchId !== null\) \{\s*setRowFocus\(\s*planHiddenBatchFocus\(\s*rowIds,\s*anchorId,\s*removedIds,\s*hiddenBatchId,\s*allJobs\.filter\(\(j\) => j\.batch_id === hiddenBatchId\),\s*shownFinished,\s*\),\s*\);\s*return;\s*\}/,
    "the plan reads the batch's whole pool and the windowed rows it renders from",
  );
});

test("every row-removing action hands keyboard focus off through armRowFocus", () => {
  // Each action removes the row or opener that held focus; the page records
  // where focus was so the commit lands it on a row that still exists. A
  // branch that drops the call leaves focus on the page title instead.
  for (const [label, start, end, call] of [
    ["cancel", "async function handleCancel(", "async function handleRetry(", /armRowFocus\(id, new Set\(\[id\]\)\);/],
    ["single-row delete", "async function applyDelete(", "async function undoDelete(", /armRowFocus\(job\.id, new Set\(\[job\.id\]\)\);/],
    ["batch delete", "async function applyDeleteBatch(", "async function applyDeleteSelected(", /armRowFocus\(batchId, new Set\(\[\.\.\.ids, batchId\]\)\);/],
    ["selection delete", "async function applyDeleteSelected(", "function renderByLine(", /armRowFocus\(jobs\[0\]\.id, ids\);/],
  ] as const) {
    assert.match(
      sliceBetween(start, end),
      call,
      `${label} must arm the row focus hand-off`,
    );
  }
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
    /toast\.success\(`已清空 \$\{result\.cleared\} 条记录`\);\n[\s\S]{0,240}?await flushForcedReload\(\);/,
    "a reload started before the delete must not resurrect cleared rows, and one scheduler reload replaces any a terminal event armed meanwhile",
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
