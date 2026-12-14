import { formatBytes } from "../../lib/format";
import { formatDuration } from "../../lib/spaceFormat";
import type { DownloadJob, JobStatus } from "../../types";

export const STATUS_LABEL: Record<JobStatus, string> = {
  pending: "等待中",
  running: "下载中",
  done: "完成",
  failed: "失败",
  paused: "已暂停",
};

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
