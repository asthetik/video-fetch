import { useLayoutEffect, useRef, useState } from "react";
import { ChevronRight } from "lucide-react";
import { formatBytes } from "../../lib/format";
import type { DownloadJob } from "../../types";
import { QueueItemRow, type QueueRowActions } from "./QueueItemRow";

/** Done rows rendered per batch before the "显示更多" button. */
const DONE_RENDER_LIMIT = 100;

interface QueueDoneFooterProps {
  doneJobs: DownloadJob[];
  /** Done rows previewed above the summary while folded; empty unless idle. */
  recentDone: DownloadJob[];
  onClear: () => void;
  busy: boolean;
  actions: QueueRowActions;
}

/**
 * Sticky bottom of the queue panel: completed count and known total size,
 * a toggle that expands the completed rows (windowed), and "清空已完成".
 * While folded, the recentDone preview (the panel leaves it empty unless
 * idle) shows the head of the done list above the summary so a finished
 * download stays visible without expanding.
 */
export function QueueDoneFooter({
  doneJobs,
  recentDone,
  onClear,
  busy,
  actions,
}: QueueDoneFooterProps) {
  // Local to the footer so the folded default also comes back after the
  // footer unmounts with an empty done list and remounts on the next finish.
  const [expanded, setExpanded] = useState(false);
  const [limit, setLimit] = useState(DONE_RENDER_LIMIT);
  const groupRef = useRef<HTMLDivElement>(null);
  const focusGroupRef = useRef(false);
  const visible = doneJobs.slice(0, limit);
  const hidden = doneJobs.length - visible.length;
  useLayoutEffect(() => {
    if (!focusGroupRef.current) {
      return;
    }
    focusGroupRef.current = false;
    if (hidden === 0) {
      groupRef.current?.focus({ preventScroll: true });
    }
  }, [hidden]);
  const totalBytes = doneJobs.reduce((sum, job) => {
    const size = job.file_size;
    return size != null && Number.isFinite(size) && size > 0
      ? sum + size
      : sum;
  }, 0);
  return (
    <>
      {expanded && (
        <div
          className="done-children"
          id="queue-done-children"
          role="group"
          aria-label="已完成任务"
          tabIndex={-1}
          ref={groupRef}
        >
          {visible.map((job) => (
            <QueueItemRow
              key={job.id}
              job={job}
              actions={actions}
              busy={busy}
            />
          ))}
          {hidden > 0 && (
            <div className="done-more">
              <button
                type="button"
                className="btn btn-outline"
                onClick={() => {
                  if (limit + DONE_RENDER_LIMIT >= doneJobs.length) {
                    focusGroupRef.current = true;
                  }
                  setLimit((n) => n + DONE_RENDER_LIMIT);
                }}
              >
                显示更多（还有 {hidden} 条）
              </button>
            </div>
          )}
        </div>
      )}
      {!expanded && recentDone.length > 0 && (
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
      )}
      <div className="done-summary">
        <button
          type="button"
          className="icon-btn done-toggle"
          aria-expanded={expanded}
          aria-controls={expanded ? "queue-done-children" : undefined}
          aria-label={`${expanded ? "收起已完成" : "展开已完成"} ${doneJobs.length} 项`}
          title={expanded ? "收起已完成" : "展开已完成"}
          onClick={() => setExpanded((value) => !value)}
        >
          <ChevronRight size={14} strokeWidth={2} />
        </button>
        <span className="done-label">已完成 {doneJobs.length} 项</span>
        {totalBytes > 0 && (
          <span className="done-bytes">共 {formatBytes(totalBytes)}</span>
        )}
        <span className="done-spacer" />
        <button
          type="button"
          className="btn btn-ghost"
          data-action="clear-finished"
          disabled={busy}
          onClick={onClear}
        >
          清空已完成
        </button>
      </div>
    </>
  );
}
