import { motion, usePresence } from "motion/react";
import {
  Check,
  FolderOpen,
  Pause,
  Play,
  RefreshCw,
  Trash2,
  X,
} from "lucide-react";
import { formatBytes } from "../../lib/format";
import type { DownloadJob } from "../../types";
import { IconButton } from "../IconButton";
import {
  STATUS_LABEL,
  formatEta,
  formatSpeed,
  jobLabel,
  roundPct,
} from "./queueFormat";

export interface QueueRowActions {
  onPause: (job: DownloadJob) => void;
  onResume: (job: DownloadJob) => void;
  onCancel: (job: DownloadJob) => void;
  onRetry: (job: DownloadJob) => void;
  onDelete: (job: DownloadJob) => void;
  onOpenFolder: (job: DownloadJob) => void;
}

interface QueueItemRowProps {
  job: DownloadJob;
  /** "child" indents the row inside an expanded group. */
  variant?: "single" | "child";
  actions: QueueRowActions;
  /** A group/bulk operation is running: lock row actions to avoid interleaving. */
  busy?: boolean;
}

/** One job row: standalone task, group child, or an entry in the done list. */
export function QueueItemRow({
  job,
  variant = "single",
  actions,
  busy = false,
}: QueueItemRowProps) {
  const speed = job.status === "running" ? formatSpeed(job.speed) : null;
  const eta = job.status === "running" ? formatEta(job.eta) : null;
  const bytes =
    job.status === "running" &&
    job.downloaded_bytes != null &&
    job.total_bytes != null &&
    job.total_bytes > 0
      ? `${formatBytes(job.downloaded_bytes)} / ${formatBytes(job.total_bytes)}`
      : null;
  const pct = roundPct(job.progress);
  const isDone = job.status === "done";
  const isFailed = job.status === "failed";
  const [isPresent] = usePresence();
  return (
    <motion.div
      layout
      initial={{ opacity: 0, y: -6 }}
      animate={{ opacity: 1, y: 0 }}
      exit={{ opacity: 0, y: -6 }}
      transition={{ duration: 0.15 }}
      className={`q-row${variant === "child" ? " q-child" : ""}`}
      data-status={job.status}
      data-row-key={job.id}
      data-exiting={isPresent ? undefined : "true"}
      // The exit copy is about to unmount: inert keeps its controls from
      // taking a click or focus that would drop to the page body, and
      // pointer-events covers WebKit before Safari 15.5, which ignores inert.
      inert={isPresent ? undefined : true}
      style={isPresent ? undefined : { pointerEvents: "none" }}
    >
      {isFailed && (
        <span className="h-status failed" aria-hidden="true">
          <X size={14} strokeWidth={2} />
        </span>
      )}
      {isDone && (
        <span className="h-status done" aria-hidden="true">
          <Check size={14} strokeWidth={2} />
        </span>
      )}
      <div className="q-main">
        <div className="q-title" title={jobLabel(job)}>
          {jobLabel(job)}
        </div>
        {(job.status === "running" ||
          job.status === "pending" ||
          (job.status === "paused" && job.progress > 0)) && (
          <div className="progress">
            <span style={{ width: `${pct}%` }} />
          </div>
        )}
        <div className="q-meta">
          {isDone ? (
            <>
              <span className="q-chip done">{STATUS_LABEL.done}</span>
              {job.file_size != null && job.file_size > 0 && (
                <span className="q-err">{formatBytes(job.file_size)}</span>
              )}
            </>
          ) : (
            <>
              <span className={`q-chip ${job.status}`}>
                {STATUS_LABEL[job.status]}
                {job.status === "running" && ` ${pct}%`}
                {job.status === "paused" && job.progress > 0 && ` ${pct}%`}
              </span>
              {job.error && (
                <span className="q-err" title={job.error}>
                  {job.error}
                </span>
              )}
            </>
          )}
        </div>
      </div>
      {(speed || eta || bytes) && (
        <div className="q-nums">
          {speed && <span className="speed">{speed}</span>}
          {bytes && <span className="bytes">{bytes}</span>}
          {eta && <span className="bytes">剩余 {eta}</span>}
        </div>
      )}
      <div className="q-actions">
        {(job.status === "pending" || job.status === "running") && (
          <>
            <IconButton
              icon={Pause}
              label="暂停"
              action="pause-job"
              disabled={busy}
              onClick={() => actions.onPause(job)}
            />
            <IconButton
              icon={X}
              label="取消"
              action="cancel-job"
              disabled={busy}
              onClick={() => actions.onCancel(job)}
            />
          </>
        )}
        {job.status === "paused" && (
          <>
            <IconButton
              icon={Play}
              label="继续"
              action="resume-job"
              disabled={busy}
              onClick={() => actions.onResume(job)}
            />
            <IconButton
              icon={X}
              label="取消"
              action="cancel-job"
              disabled={busy}
              onClick={() => actions.onCancel(job)}
            />
          </>
        )}
        {isFailed && (
          <button
            type="button"
            className="btn btn-sm q-retry"
            data-action="retry-job"
            disabled={busy}
            onClick={() => actions.onRetry(job)}
          >
            <RefreshCw size={14} strokeWidth={2} />
            重试
          </button>
        )}
        {isDone && job.output_path && (
          <IconButton
            icon={FolderOpen}
            label="打开文件夹"
            disabled={busy}
            onClick={() => actions.onOpenFolder(job)}
          />
        )}
        <IconButton
          icon={Trash2}
          label="删除"
          danger
          disabled={busy}
          onClick={() => actions.onDelete(job)}
        />
      </div>
    </motion.div>
  );
}
