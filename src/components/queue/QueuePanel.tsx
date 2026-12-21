import { Fragment, useEffect, useLayoutEffect, useRef, useState } from "react";
import { AnimatePresence } from "motion/react";
import type { DownloadJob } from "../../types";
import type { QueueTask } from "../../lib/queueGroups";
import { QueueDoneFooter } from "./QueueDoneFooter";
import { QueueGroupRow, type QueueGroupActions } from "./QueueGroupRow";
import { QueueItemRow, type QueueRowActions } from "./QueueItemRow";

interface QueuePanelProps {
  active: QueueTask[];
  failed: QueueTask[];
  failedTotal: number;
  doneJobs: DownloadJob[];
  recentDone: DownloadJob[];
  recentDoneFirst: boolean;
  actions: QueueRowActions;
  groupActions: QueueGroupActions;
  onOpenHistory: () => void;
  onClearFinished: () => void;
  busy: boolean;
}

/**
 * The bordered queue panel: active tasks (groups and singles), the idle
 * recent-completions preview, recent failed tasks, and the sticky completed
 * footer, separated by 1px hairline borders. While idle, the preview sits
 * above the failed section exactly when its newest completion is newer than
 * the newest failure, and hides once the completed list expands. Group
 * collapse and completed-list expansion are local state: active groups start
 * open, and the completed list refolds when its footer unmounts with an
 * empty done list.
 */
export function QueuePanel({
  active,
  failed,
  failedTotal,
  doneJobs,
  recentDone,
  recentDoneFirst,
  actions,
  groupActions,
  onOpenHistory,
  onClearFinished,
  busy,
}: QueuePanelProps) {
  const [collapsedGroups, setCollapsedGroups] = useState<Set<string>>(
    () => new Set(),
  );
  const [doneExpanded, setDoneExpanded] = useState(false);
  useEffect(() => {
    if (doneJobs.length === 0) {
      setDoneExpanded(false);
    }
  }, [doneJobs.length]);
  const listRef = useRef<HTMLDivElement>(null);
  // Reordering the idle sections moves focused DOM nodes, which blurs them;
  // remember what held focus as this render began and restore it after the
  // commit when the move is what dropped it.
  const activeBeforeRender = useRef<Element | null>(null);
  const activeEl = document.activeElement;
  activeBeforeRender.current =
    activeEl !== null &&
    activeEl !== document.body &&
    activeEl !== document.documentElement
      ? activeEl
      : null;
  useLayoutEffect(() => {
    const el = activeBeforeRender.current;
    activeBeforeRender.current = null;
    if (el === null || !listRef.current?.contains(el)) {
      return;
    }
    const focusLost =
      document.activeElement === null ||
      document.activeElement === document.body ||
      document.activeElement === document.documentElement;
    if (focusLost) {
      (el as HTMLElement).focus({ preventScroll: true });
    }
  });

  function toggleGroup(groupId: string) {
    setCollapsedGroups((prev) => {
      const next = new Set(prev);
      if (next.has(groupId)) {
        next.delete(groupId);
      } else {
        next.add(groupId);
      }
      return next;
    });
  }

  function renderTask(task: QueueTask) {
    if (task.kind === "group") {
      return (
        <QueueGroupRow
          key={task.id}
          group={task}
          expanded={!collapsedGroups.has(task.id)}
          onToggle={toggleGroup}
          groupActions={groupActions}
          actions={actions}
          busy={busy}
        />
      );
    }
    return (
      <QueueItemRow
        key={task.id}
        job={task.job}
        actions={actions}
        busy={busy}
      />
    );
  }

  const failedSection =
    failed.length > 0 ? (
      <>
        <div className="queue-section-heading">
          <p className="queue-section-label">最近失败</p>
          <div className="queue-section-actions">
            {doneJobs.length === 0 && (
              <button
                type="button"
                className="btn-text queue-section-link"
                data-action="clear-finished"
                disabled={busy}
                onClick={onClearFinished}
              >
                清空记录
              </button>
            )}
            <button
              type="button"
              className="btn-text queue-section-link"
              onClick={onOpenHistory}
            >
              共 {failedTotal} 条 · 在历史查看
            </button>
          </div>
        </div>
        <AnimatePresence initial={false}>
          {failed.map(renderTask)}
        </AnimatePresence>
      </>
    ) : null;

  const recentDonePreview =
    !doneExpanded && recentDone.length > 0 ? (
      <div
        className="done-recent"
        id="queue-done-preview"
        role="group"
        aria-labelledby="queue-recent-label"
      >
        <div className="queue-section-heading">
          <p className="queue-section-label" id="queue-recent-label">
            最近完成
          </p>
        </div>
        {recentDone.map((job) => (
          <QueueItemRow
            key={job.id}
            job={job}
            actions={actions}
            busy={busy}
          />
        ))}
      </div>
    ) : null;

  // Keyed fragments keep both sections mounted when the order flips; a plain
  // conditional would remount them and drop keyboard focus mid-interaction.
  const idleSections = recentDoneFirst
    ? [
        <Fragment key="recent-done">{recentDonePreview}</Fragment>,
        <Fragment key="recent-failed">{failedSection}</Fragment>,
      ]
    : [
        <Fragment key="recent-failed">{failedSection}</Fragment>,
        <Fragment key="recent-done">{recentDonePreview}</Fragment>,
      ];

  return (
    <div className="q-list" ref={listRef}>
      <AnimatePresence initial={false}>{active.map(renderTask)}</AnimatePresence>
      {idleSections}
      {doneJobs.length > 0 && (
        <QueueDoneFooter
          doneJobs={doneJobs}
          expanded={doneExpanded}
          onToggle={() => setDoneExpanded((value) => !value)}
          onClear={onClearFinished}
          busy={busy}
          actions={actions}
        />
      )}
    </div>
  );
}
