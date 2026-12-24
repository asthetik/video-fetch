import { useLayoutEffect, useRef, useState } from "react";
import { ChevronRight } from "lucide-react";
import { formatBytes } from "../../lib/format";
import type { DownloadJob } from "../../types";
import { QueueItemRow, type QueueRowActions } from "./QueueItemRow";

/** Done rows rendered per batch before the "显示更多" button. */
const DONE_RENDER_LIMIT = 100;

interface QueueDoneFooterProps {
  doneJobs: DownloadJob[];
  /** Owned by the panel so the idle preview above hides while expanded. */
  expanded: boolean;
  /** Whether the summary shows the toggle; false when the folded preview already lists every done row. */
  showToggle: boolean;
  onToggle: () => void;
  busy: boolean;
  actions: QueueRowActions;
}

/**
 * Sticky bottom of the queue panel: completed count, known total size and a
 * toggle that expands the completed rows (windowed) when the folded preview
 * does not already show all of them.
 * The panel owns `expanded` so the idle recent-completions preview and this
 * expanded list stay mutually exclusive; the render window stays local and
 * resets when the footer unmounts with an empty done list.
 */
export function QueueDoneFooter({
  doneJobs,
  expanded,
  showToggle,
  onToggle,
  busy,
  actions,
}: QueueDoneFooterProps) {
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
      <div
        className={`done-summary${showToggle ? "" : " done-summary-static"}`}
      >
        {showToggle && (
          <button
            type="button"
            className="icon-btn done-toggle"
            aria-expanded={expanded}
            aria-controls={expanded ? "queue-done-children" : undefined}
            aria-label={`${expanded ? "收起已完成" : "展开已完成"} ${doneJobs.length} 项`}
            title={expanded ? "收起已完成" : "展开已完成"}
            onClick={onToggle}
          >
            <ChevronRight size={14} strokeWidth={2} />
          </button>
        )}
        <span className="done-label">已完成 {doneJobs.length} 项</span>
        {totalBytes > 0 && (
          <span className="done-bytes">共 {formatBytes(totalBytes)}</span>
        )}
      </div>
    </>
  );
}
