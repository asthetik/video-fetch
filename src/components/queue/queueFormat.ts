import { formatBytes } from "../../lib/format.ts";
import { formatDuration } from "../../lib/spaceFormat.ts";
import type { QueueGroupTask } from "../../lib/queueGroups";
import type { DownloadJob, JobStatus } from "../../types.ts";

export const STATUS_LABEL: Record<JobStatus, string> = {
  pending: "等待中",
  running: "下载中",
  done: "完成",
  failed: "失败",
  paused: "已暂停",
};

/** Parent-row chip copy. Every status shows the same completion fraction so
 * "N / M" never flips between done and failed children; the failed count
 * reads in its own label next to the chip. */
export function groupChipText(group: QueueGroupTask): string {
  const completed = `已完成 ${group.doneCount} / ${group.total}`;
  switch (group.status) {
    case "running":
      return `下载中 · ${completed}`;
    case "pending":
      return `等待中 · ${completed}`;
    case "paused":
      return `已暂停 · ${completed}`;
    case "failed":
      return `失败 · ${completed}`;
    case "done":
      return `完成 ${group.doneCount} / ${group.total}`;
  }
}

export function formatSpeed(bps?: number | null): string | null {
  if (bps == null || !Number.isFinite(bps) || bps <= 0) {
    return null;
  }
  return `${formatBytes(bps)}/s`;
}

export function formatEta(seconds?: number | null): string | null {
  if (seconds == null || !Number.isFinite(seconds) || seconds <= 0) {
    return null;
  }
  return formatDuration(Math.round(seconds));
}

export function jobLabel(job: DownloadJob): string {
  return job.page_index > 1 ? `${job.title} · P${job.page_index}` : job.title;
}

/** Clamp to 0..1 and round to a whole percentage for bars and chips. */
export function roundPct(progress: number): number {
  const clamped = Number.isFinite(progress)
    ? Math.min(1, Math.max(0, progress))
    : 0;
  return Math.round(clamped * 100);
}
