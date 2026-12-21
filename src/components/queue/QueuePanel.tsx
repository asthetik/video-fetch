import { useState } from "react";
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
  actions: QueueRowActions;
  groupActions: QueueGroupActions;
  onOpenHistory: () => void;
  onClearFinished: () => void;
  busy: boolean;
}

/**
 * The bordered queue panel: active tasks (groups and singles), recent failed
 * tasks, and the sticky completed footer (which previews recent completions
 * while idle), separated by 1px hairline borders. Expansion state is local
 * and resets on remount: active groups start open, the completed list starts
 * folded.
 */
export function QueuePanel({
  active,
  failed,
  failedTotal,
  doneJobs,
  recentDone,
  actions,
  groupActions,
  onOpenHistory,
  onClearFinished,
  busy,
}: QueuePanelProps) {
  const [collapsedGroups, setCollapsedGroups] = useState<Set<string>>(
    () => new Set(),
  );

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

  return (
    <div className="q-list">
      <AnimatePresence initial={false}>{active.map(renderTask)}</AnimatePresence>
      {failed.length > 0 && (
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
      )}
      {doneJobs.length > 0 && (
        <QueueDoneFooter
          doneJobs={doneJobs}
          recentDone={recentDone}
          onClear={onClearFinished}
          busy={busy}
          actions={actions}
        />
      )}
    </div>
  );
}
