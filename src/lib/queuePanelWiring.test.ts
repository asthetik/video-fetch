import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { test } from "node:test";

// Node tests cannot mount React, so the queue panel's behavior that lives in
// JSX/event handlers is pinned in source: group actions are sequential
// per-child API calls reporting the success/failure split, and the
// "清空记录" confirm states that it also clears done/failed history.
const QUEUE = join(import.meta.dirname, "..", "components", "DownloadQueue.tsx");
const PANEL = join(import.meta.dirname, "..", "components", "queue", "QueuePanel.tsx");
const GROUP = join(import.meta.dirname, "..", "components", "queue", "QueueGroupRow.tsx");
const ITEM = join(import.meta.dirname, "..", "components", "queue", "QueueItemRow.tsx");
const FOOTER = join(import.meta.dirname, "..", "components", "queue", "QueueDoneFooter.tsx");
const STYLES = join(import.meta.dirname, "..", "styles", "pages.css");
const queue = readFileSync(QUEUE, "utf8");
const panel = readFileSync(PANEL, "utf8");
const group = readFileSync(GROUP, "utf8");
const item = readFileSync(ITEM, "utf8");
const footer = readFileSync(FOOTER, "utf8");
const styles = readFileSync(STYLES, "utf8");

test("group op failures log their cause and only group header titles are flex-row titles", () => {
  assert.match(
    queue,
    /catch \(err\) \{\s*failed \+= 1;\s*logUi\(/,
    "a failed child call must log its cause instead of being swallowed",
  );
  assert.match(styles, /\.q-group-head \.q-title \{/);
  assert.doesNotMatch(
    styles,
    /\.q-group \.q-title \{/,
    "the header-only flex title rule must not match child rows (it breaks ellipsis)",
  );
});

test("group actions walk children in order through the single-job APIs", () => {
  assert.match(queue, /for \(const job of groupTargets\(group, op\)\)/);
  for (const call of [
    "const updated = await api.pauseJob(job.id);\n              applyPatch(updated);",
    "const updated = await api.resumeJob(job.id);\n              applyPatch(updated);",
    "const updated = await api.cancelJob(job.id);\n              applyPatch(updated);",
    "await api.deleteJob(job.id, false);",
  ]) {
    assert.ok(queue.includes(call), `group op must call ${call}`);
  }
  assert.match(
    queue,
    /const parts = \[`成功 \$\{ok\} 项`\];\s*if \(ended > 0\) \{\s*parts\.push\(`已结束 \$\{ended\} 项`\);\s*\}\s*parts\.push\(`失败 \$\{failed\} 项`\);\s*const summary = parts\.join\("，"\);/,
    "the aggregated toast must report success, naturally-ended and failed splits",
  );
  assert.match(
    queue,
    /await api\.deleteJob\(job\.id, false\);\n\s+\/\/ Drop the row at once[\s\S]{0,140}?removeJob\(job\.id\);/,
    "each successful group delete must drop the row locally, not wait for the end-of-op reload",
  );
  assert.match(
    queue,
    /await api\.deleteJob\(job\.id, choice === "record_and_file"\);\n\s+\/\/ Remove the row locally right away:[\s\S]{0,160}?removeJob\(job\.id\);/,
    "applyDelete must remove the row optimistically so a failed follow-up reload cannot leave a phantom row",
  );
  assert.match(
    queue,
    /if \(updated\.status === "done"\) \{\s*outcome = "ended";\s*\} else if \(updated\.status !== "paused"\) \{\s*outcome = "failed";/,
    "a pause that landed on a naturally finished row counts as ended; a failed row stays in the failure bucket",
  );
  assert.match(
    queue,
    /if \(updated\.status === "failed"\) \{\s*outcome = "ok";\s*\} else if \(updated\.status === "done"\) \{\s*outcome = "ended";\s*\} else \{\s*outcome = "failed";/,
    "a cancel that landed on an already-done row counts as ended, not a failure",
  );
  assert.match(
    queue,
    /outcome =\s*updated\.status === "pending" \|\| updated\.status === "running"\s*\? "ok"\s*: "failed";/,
    "a resume must land in pending/running to count as a success",
  );
  for (const fn of ["handleCancel", "handleRetry", "handlePause", "handleResume"]) {
    assert.match(
      queue,
      new RegExp(`async function ${fn}\\(id: string\\) \\{\\n    if \\(bulkBusyRef\\.current\\) \\{\\n      return;`),
      `${fn} must refuse to interleave with a running group/bulk operation`,
    );
  }
  assert.match(
    queue,
    /if \(!pendingCancelGroupLive \|\| groupTargets\(pendingCancelGroupLive, "cancel"\)\.length === 0\) \{\n      setPendingCancelGroup\(null\);/,
    "a group cancel dialog whose children all settled must close itself",
  );
  assert.match(
    queue,
    /if \(pendingDeleteGroup && !pendingDeleteGroupLive\) \{\n      setPendingDeleteGroup\(null\);/,
    "a group delete dialog must close once its group left the list",
  );
  assert.match(
    queue,
    /if \(failed > 0\) \{\n        toast\.warning\(summary\);\n      \} else \{\n        toast\.success\(summary\);\n      \}\n      await reload\(\{ force: true \}\);/,
    "the group op must report the split and force a reload afterwards",
  );
  assert.match(
    queue,
    /case "pause":\n      return group\.jobs\.filter\(\n        \(job\) => job\.status === "pending" \|\| job\.status === "running",\n      \);/,
    "pause only touches pending/running children (others would error per child)",
  );
  assert.match(queue, /case "resume":\n      return group\.jobs\.filter\(\(job\) => job\.status === "paused"\);/);
  assert.match(queue, /case "cancel":\n      return group\.jobs\.filter\(\(job\) => isActiveStatus\(job\.status\)\);/);
  assert.match(queue, /case "delete":\n      return group\.jobs;/);
});

test("source pages filter the queue and scope bulk actions to their platform", () => {
  const app = readFileSync(join(import.meta.dirname, "..", "App.tsx"), "utf8");
  assert.match(queue, /filterJobsByPlatform\(jobs, platformScope\)/);
  assert.match(queue, /const tasks = groupQueueTasks\(scopedJobs\);/);
  assert.match(queue, /api\.pauseAllJobs\(platform\)/);
  assert.match(
    queue,
    /data-action="pause-all"[\s\S]{0,200}?>\s*全部暂停\s*<\/button>/,
  );
  assert.match(
    queue,
    /data-action="resume-all"[\s\S]{0,200}?>\s*全部继续\s*<\/button>/,
  );
  assert.match(
    queue,
    /data-action="cancel-all"[\s\S]{0,200}?>\s*全部取消\s*<\/button>/,
  );
  assert.doesNotMatch(
    queue,
    /当前来源|其他来源|对应来源|该来源|全部来源/,
    "platform-scoped copy names the platform instead of the internal 来源 term",
  );
  assert.match(queue, /api\.resumeAllJobs\(platform\)/);
  assert.match(queue, /api\.cancelAllJobs\(platform\)/);
  assert.match(queue, /api\.clearFinishedJobs\(platform\)/);
  assert.match(
    queue,
    /const scopeLabel = platformScope\s*\?\s*\(sourceLabelForPlatform\(platformScope\) \?\? platformScope\)\s*:\s*null;/,
    "the scope label resolves from the platform id, not the raw scope",
  );
  assert.match(
    queue,
    /const otherActivePlatforms = \[\s*\.\.\.new Set\(otherActiveJobs\.map\(\(job\) => job\.platform\)\),\s*\];/,
    "the hint collects the platforms of all unfinished jobs outside the scope",
  );
  assert.match(
    queue,
    /otherActivePlatforms\.length === 1\s*\?\s*\(sourceLabelForPlatform\(otherActivePlatforms\[0\]\) \?\?/,
    "a single other platform resolves its page label from the platform id",
  );
  assert.match(
    queue,
    /`「\$\{otherActiveLabel\}」页面还有 \$\{otherActiveCount\} 个未完成任务，切换到该页面查看`/,
  );
  assert.match(
    queue,
    /`其他页面还有 \$\{otherActiveCount\} 个未完成任务，切换到对应页面查看`/,
    "several other platforms fall back to a neutral page hint",
  );
  assert.match(
    queue,
    /scopeLabel \? `取消「\$\{scopeLabel\}」的全部下载` : "取消全部下载"/,
    "the cancel-all title keeps the global wording when no scope label exists",
  );
  assert.match(queue, /const cancellableCount = scopedJobs\.filter/);
  assert.match(queue, /const pausableCount = scopedJobs\.filter/);
  assert.match(queue, /const resumableCount = scopedJobs\.filter/);
  assert.match(
    queue,
    /job\.platform !== platformScope && isActiveStatus\(job\.status\)/,
  );
  assert.match(queue, /!loadError && otherActiveCount === 0 && \(/);
  assert.match(
    app,
    /<DownloadQueue[\s\S]{0,500}?platform=\{activeSource \?\? undefined\}/,
  );
});

test("clear-finished confirms and warns that history done/failed rows are cleared too", () => {
  assert.match(
    queue,
    /将清除\$\{scopeLabel \? `「\$\{scopeLabel\}」的` : ""\} \$\{finishedRecordCount\} 条已完成\/失败记录，并同时从下载历史中移除。/,
    "the confirm copy must state the history side effect",
  );
  assert.match(
    queue,
    /title="清空记录"[\s\S]{0,600}?onConfirm=\{\(\) => void handleClearFinished\(\)\}/,
  );
  assert.match(
    queue,
    /await api\.clearFinishedJobs\(platform\);\n      setConfirmClearDone\(false\);[\s\S]{0,200}?await reload\(\{ force: true \}\);/,
    "clear-finished must run the backend clear and force a reload",
  );
  assert.match(
    queue,
    /const finishedRecordCount = doneJobs\.length\s*\+\s*failedTotal;/,
    "the finished-record count is derived from the partition counts",
  );
  assert.equal(
    queue.match(/const finishedRecordCount\b/g)?.length,
    1,
    "the finished-record count is declared once",
  );
  assert.equal(
    queue.match(/doneJobs\.length\s*\+\s*failedTotal/g)?.length,
    1,
    "the header condition and confirm copy reuse the derived count",
  );
  assert.match(
    queue,
    /\{finishedRecordCount > 0 && \(\s*<button\s+type="button"\s+className="btn btn-ghost danger"\s+data-action="clear-finished"\s+disabled=\{bulkBusy\}\s+onClick=\{\(\) => setConfirmClearDone\(true\)\}\s*>\s*清空记录\s*<\/button>\s*\)\}\s*<IconButton\s+icon=\{HistoryIcon\}/,
    "the queue header exposes the danger clear-finished button directly left of the history icon, only when finished records exist",
  );
  assert.doesNotMatch(
    footer,
    /clear-finished|清空记录|onClear/,
    "the done footer keeps only the summary and expand toggle",
  );
  assert.doesNotMatch(
    panel,
    /clear-finished|清空记录|onClearFinished/,
    "the queue list panel no longer hosts a clear action in either state",
  );
});

test("done footer is sticky, folded by default, and guarded against zero-byte copy", () => {
  assert.match(
    panel,
    /const \[doneExpanded, setDoneExpanded\] = useState\(false\);/,
    "the panel owns the folded default so the preview and the expanded list can swap order",
  );
  assert.match(
    panel,
    /useEffect\(\(\) => \{\s*if \(doneJobs\.length === 0\) \{\s*setDoneExpanded\(false\);\s*\}\s*\}, \[doneJobs\.length\]\);/,
    "the completed list refolds when the footer unmounts with an empty done list",
  );
  assert.doesNotMatch(
    footer,
    /setExpanded|useState\(false\)/,
    "the footer takes the expansion as a prop; its window state resets on unmount",
  );
  const doneSummary = /\.done-summary \{([\s\S]*?)\n\}/.exec(styles)?.[1] ?? "";
  assert.match(
    doneSummary,
    /position: sticky;/,
    "the completed footer must stay pinned while the expanded done list scrolls",
  );
  assert.match(doneSummary, /bottom: 0;/, "the sticky footer must pin to the bottom edge");
  assert.match(panel, /const \[collapsedGroups, setCollapsedGroups\] = useState<Set<string>>\(\n    \(\) => new Set\(\),\n  \);/, "active groups start expanded");
  assert.match(footer, /aria-expanded=\{expanded\}/);
  assert.match(footer, /aria-controls=\{expanded \? "queue-done-children" : undefined\}/);
  assert.match(footer, /aria-label=\{`\$\{expanded \? "收起已完成" : "展开已完成"\} \$\{doneJobs\.length\} 项`\}/);
  assert.match(footer, /id="queue-done-children"/);
  assert.match(footer, /已完成 \{doneJobs\.length\} 项/);
  assert.match(footer, /totalBytes > 0 && \([\s\S]{0,120}?共 \{formatBytes\(totalBytes\)\}/, "only shown when a positive total is known");
  assert.match(footer, /size != null && Number\.isFinite\(size\) && size > 0/);
  assert.match(footer, /const DONE_RENDER_LIMIT = 100;/, "expanded done rows must be windowed");
  assert.match(footer, /const visible = doneJobs\.slice\(0, limit\);/, "render only the visible window of done rows");
  assert.match(footer, /\{hidden > 0 && \([\s\S]{0,700}?显示更多（还有 \{hidden\} 条）/, "long done lists must offer a show-more control");
  assert.match(
    footer,
    /if \(limit \+ DONE_RENDER_LIMIT >= doneJobs\.length\) \{\s*focusGroupRef\.current = true;\s*\}\s*setLimit\(\(n\) => n \+ DONE_RENDER_LIMIT\);/,
    "show-more must widen the window by one render batch and arm the final-batch focus handoff",
  );
  assert.match(
    panel,
    /\{doneJobs\.length > 0 && \(\s*<QueueDoneFooter/,
    "the footer unmounts when the last done job is cleared so its render window resets on remount",
  );
  assert.match(
    footer,
    /tabIndex=\{-1\}[\s\S]{0,80}?ref=\{groupRef\}/,
    "the completed-list container must be programmatically focusable",
  );
  assert.match(
    footer,
    /useLayoutEffect\(\(\) => \{[\s\S]{0,120}?if \(!focusGroupRef\.current\) \{\s*return;\s*\}[\s\S]{0,80}?focusGroupRef\.current = false;[\s\S]{0,80}?if \(hidden === 0\) \{\s*groupRef\.current\?\.focus\(\{ preventScroll: true \}\);/,
    "the final show-more batch must hand focus to the list in a layout effect, guarded and one-shot",
  );
});

test("group row shows the PBadge, degrades missing bytes, and folds children", () => {
  assert.match(group, /<span className="q-title-text">\{group\.title\}<\/span>/);
  assert.match(
    group,
    /\{group\.multiPage && \(\n              <span className="p-badge">\{group\.total\} P<\/span>\n            \)\}/,
    "the P badge only shows for multi-P groups; space batches already say N 项 in the title",
  );
  assert.match(
    group,
    /\{hasBytes \? \([\s\S]{0,220}?\) : \(\n            <span className="bytes">\n              \{group\.doneCount\} \/ \{group\.total\} 项完成\n            <\/span>/,
    "missing live bytes must fall back to the N / M 项完成 copy",
  );
  assert.match(group, /const hasBytes = group\.totalBytes != null && group\.downloadedBytes != null;/);
  assert.match(group, /aria-expanded=\{expanded\}/);
  assert.match(group, /aria-controls=\{children\.length > 0 \? childrenId : undefined\}/);
  assert.match(group, /aria-label=\{`\$\{expanded \? "收起分组" : "展开分组"\}：\$\{group\.title\}`\}/);
  assert.match(group, /id=\{childrenId\}[\s\S]{0,90}?hidden=\{!expanded\}/);
  assert.match(group, /role="group"\n          aria-label=\{group\.title\}/);
  assert.match(group, /const children = group\.jobs\.filter\(\(job\) => job\.status !== "done"\);/);
  assert.match(group, /\{hasRunningLike && \([\s\S]{0,160}?label="暂停分组"/);
  assert.match(group, /\{hasPaused && \([\s\S]{0,160}?label="继续分组"/);
  assert.match(group, /\{hasActive && \([\s\S]{0,160}?label="取消分组"/);
  assert.match(group, /label="删除分组"/);
});

test("failed rows keep an inline retry action; children indent; done rows open folder", () => {
  assert.match(item, /className="btn btn-sm q-retry"\n            data-action="retry-job"/);
  assert.match(item, /variant === "child" \? " q-child" : ""/);
  assert.match(item, /isDone && job\.output_path && \(\n          <IconButton\n            icon=\{FolderOpen\}/);
  assert.match(item, /className="h-status failed" aria-hidden="true"/);
  assert.match(item, /className="h-status done" aria-hidden="true"/);
  assert.match(item, /disabled=\{busy\}/, "row actions lock while a group/bulk op runs");
});

test("done toggle is withheld while the idle preview already lists every done row", () => {
  assert.match(
    panel,
    /import \{[^}]*\bshowDoneToggle\b[^}]*\} from "\.\.\/\.\.\/lib\/queueGroups";/,
    "the panel takes the toggle decision from the queue partition module",
  );
  assert.match(
    panel,
    /const doneToggleVisible = showDoneToggle\(doneExpanded, \{\s*doneJobs,\s*recentDone,\s*\}\);/,
    "the panel derives visibility from the expansion state and partition arrays",
  );
  assert.match(
    panel,
    /<QueueDoneFooter\s+doneJobs=\{doneJobs\}\s+expanded=\{doneExpanded\}\s+showToggle=\{doneToggleVisible\}/,
    "the panel passes the toggle decision to the summary footer",
  );
  assert.match(
    footer,
    /\{showToggle && \(\s*<button\s+type="button"\s+className="icon-btn done-toggle"/,
    "the summary drops the toggle when there is nothing more to reveal",
  );
  assert.match(
    footer,
    /className=\{`done-summary\$\{showToggle \? "" : " done-summary-static"\}`\}/,
    "the toggle-less summary switches to the slot-reserving modifier",
  );
  assert.match(
    styles,
    /\.done-summary-static::before \{\s*content: "";\s*flex: none;\s*width: 28px;\s*\}/,
    "the toggle-less summary keeps the toggle's slot so the count stays in place",
  );
});

test("idle done preview swaps order with failures by recency and hides when expanded", () => {
  assert.match(
    queue,
    /const \{\s*active: activeTasks,\s*failed,\s*failedTotal,\s*doneJobs,\s*recentDone,\s*recentDoneFirst,\s*\} = partitionQueueTasks\(tasks\);/,
    "the queue must take the partition's idle preview and ordering flag",
  );
  assert.match(
    queue,
    /<QueuePanel[\s\S]{0,260}?doneJobs=\{doneJobs\}\s*recentDone=\{recentDone\}\s*recentDoneFirst=\{recentDoneFirst\}/,
    "the panel must receive the idle preview and its ordering",
  );
  assert.match(
    panel,
    /const recentDonePreview =\s*!doneExpanded && recentDone\.length > 0 \? \([\s\S]{0,400}?id="queue-done-preview"[\s\S]{0,400}?recentDone\.map\(\(job\) => \(\s*<QueueItemRow/,
    "the folded, idle panel previews recentDone under its heading",
  );
  assert.match(
    panel,
    /role="group"\s+aria-labelledby="queue-recent-label"/,
    "the preview group takes its name from the visible heading",
  );
  assert.match(
    panel,
    /<p className="queue-section-label" id="queue-recent-label">\s*最近完成\s*<\/p>/,
    "the 最近完成 heading labels the preview group",
  );
  assert.match(
    panel,
    /const idleSections = recentDoneFirst\s*\?\s*\[\s*<Fragment key="recent-done">\{recentDonePreview\}<\/Fragment>,\s*<Fragment key="recent-failed">\{failedSection\}<\/Fragment>,\s*\]\s*:\s*\[\s*<Fragment key="recent-failed">\{failedSection\}<\/Fragment>,\s*<Fragment key="recent-done">\{recentDonePreview\}<\/Fragment>,\s*\];/,
    "the preview goes above the failed section only when recentDoneFirst, keyed so a flip moves instead of remounting",
  );
  assert.match(panel, /\{idleSections\}/, "the keyed sections render in recency order");
  assert.match(
    panel,
    /useLayoutEffect\(\(\) => \{\s*if \(previousOrderRef\.current === recentDoneFirst\) \{\s*return;\s*\}\s*previousOrderRef\.current = recentDoneFirst;\s*const el = lastFocusedRef\.current;\s*if \(el === null \|\| !listRef\.current\?\.contains\(el\)\) \{\s*return;\s*\}[\s\S]{0,220}?if \(focusLost\) \{\s*\(el as HTMLElement\)\.focus\(\{ preventScroll: true \}\);\s*\}\s*\}, \[recentDoneFirst\]\);/,
    "an order flip restores keyboard focus that the DOM move dropped",
  );
  assert.match(
    panel,
    /onFocusCapture=\{\(event\) => \{\s*lastFocusedRef\.current =\s*event\.target instanceof Element \? event\.target : null;\s*\}\}/,
    "focus inside the list is tracked from focus events, not during render",
  );
  assert.match(
    panel,
    /onBlurCapture=\{\(event\) => \{[\s\S]{0,200}?!listRef\.current\?\.contains\(event\.relatedTarget\)[\s\S]{0,80}?lastFocusedRef\.current = null;/,
    "focus moving out of the list clears the restore record",
  );
  assert.match(
    panel,
    /const clearOnPress = \(\) => \{\s*lastFocusedRef\.current = null;\s*\};/,
    "any pointer press clears the record so a deliberate blur is never undone",
  );
  assert.match(
    panel,
    /const recordOnRelease = \(\) => \{\s*const focused = document\.activeElement;\s*if \(focused !== null && listRef\.current\?\.contains\(focused\)\) \{\s*lastFocusedRef\.current = focused;\s*\}\s*\};\s*document\.addEventListener\("pointerdown", clearOnPress\);\s*document\.addEventListener\("pointerup", recordOnRelease\);/,
    "focus still inside the list is re-recorded on pointerup, after the press's default focus action",
  );
  assert.doesNotMatch(
    panel,
    /const activeEl = document\.activeElement/,
    "no DOM reads during render",
  );
  assert.match(panel, /ref=\{listRef\}/, "the panel tracks its own focusability scope");
  assert.doesNotMatch(
    footer,
    /recentDone|done-recent/,
    "the footer no longer renders the preview: it owns only the expanded list and summary",
  );
  const previewAt = panel.indexOf('className="done-recent"');
  const footerAt = panel.indexOf("<QueueDoneFooter");
  assert.ok(
    previewAt > -1 && previewAt < footerAt,
    "the preview renders above the sticky summary footer",
  );
  assert.match(
    styles,
    /\.done-children \.q-row,\n\.done-recent \.q-row \{/,
    "the preview rows share the expanded done-row styling",
  );
  assert.match(
    styles,
    /\.done-recent \.queue-section-heading \+ \.q-row \{\n  border-top: 0\.5px solid var\(--border-l2\);\n\}/,
    "the heading keeps the hairline separator the failed section rows get",
  );
});
