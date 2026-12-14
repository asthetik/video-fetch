import { ChevronRight } from "lucide-react";
import { formatBytes } from "../../lib/format";
import type { DownloadJob } from "../../types";
import { QueueItemRow, type QueueRowActions } from "./QueueItemRow";

interface QueueDoneFooterProps {
  doneJobs: DownloadJob[];
  expanded: boolean;
  onToggle: () => void;
  onClear: () => void;
  busy: boolean;
  actions: QueueRowActions;
}

/**
 * Sticky bottom of the queue panel: completed count and known total size,
 * a toggle that expands the completed rows, and "清空已完成".
 */
export function QueueDoneFooter({
  doneJobs,
  expanded,
  onToggle,
  onClear,
  busy,
  actions,
}: QueueDoneFooterProps) {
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
        >
          {doneJobs.map((job) => (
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
          onClick={onToggle}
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
