import type { DownloadJob, JobStatus } from "../types";
import { isActiveStatus, sortJobs } from "./queueJobs.ts";

/** Failed tasks shown inline before the "在历史查看" link; the rest live in history. */
export const RECENT_FAILED_LIMIT = 3;

/** Done rows previewed above the folded summary while nothing is active. */
export const RECENT_DONE_LIMIT = 8;

/** Status order used for a task's aggregate: the best child status wins. */
const STATUS_PRIORITY: JobStatus[] = [
  "running",
  "pending",
  "paused",
  "failed",
  "done",
];

export interface QueueGroupTask {
  kind: "group";
  /** Stable React key, prefixed so it can never collide with a job id. */
  id: string;
  batchId: string;
  title: string;
  /** Children in sorted order (all statuses). */
  jobs: DownloadJob[];
  /** Best-ranked child status (running < pending < paused < failed < done). */
  status: JobStatus;
  total: number;
  doneCount: number;
  failedCount: number;
  /** Mean child progress, clamped to 0..1. */
  progress: number;
  /** Sum of known live speeds; null when no child reports one. */
  speed: number | null;
  /** Sum of known live byte counters; null when no child reports a pair. */
  downloadedBytes: number | null;
  totalBytes: number | null;
  /** True when every child shares one video (multi-P); false for space batches. */
  multiPage: boolean;
}

interface QueueSingleTask {
  kind: "single";
  id: string;
  job: DownloadJob;
  status: JobStatus;
}

export type QueueTask = QueueGroupTask | QueueSingleTask;

export interface QueuePartition {
  /** Pending / running / paused tasks (groups included). */
  active: QueueTask[];
  /** Most recent failed tasks, capped at RECENT_FAILED_LIMIT. */
  failed: QueueTask[];
  /** Total failed jobs across every task, for the "共 N 条" history link. */
  failedTotal: number;
  /** Every done job (standalone or a done child of a group), newest completion first. */
  doneJobs: DownloadJob[];
  /** The first doneJobs entries; non-empty only while nothing is active. */
  recentDone: DownloadJob[];
  /**
   * True when the newest completion is newer than the newest failure in the
   * 最近失败 list; the idle preview then renders above the failed section
   * instead of below it.
   */
  recentDoneFirst: boolean;
}

function bestStatus(jobs: DownloadJob[]): JobStatus {
  let best: JobStatus = "done";
  let bestRank = STATUS_PRIORITY.indexOf(best);
  for (const job of jobs) {
    const rank = STATUS_PRIORITY.indexOf(job.status);
    if (rank !== -1 && rank < bestRank) {
      best = job.status;
      bestRank = rank;
    }
  }
  return best;
}

function finitePositive(value?: number | null): number | null {
  return value != null && Number.isFinite(value) && value > 0 ? value : null;
}

function sumKnownSpeeds(jobs: DownloadJob[]): number | null {
  let total = 0;
  let any = false;
  for (const job of jobs) {
    const speed = finitePositive(job.speed);
    if (speed != null) {
      total += speed;
      any = true;
    }
  }
  return any ? total : null;
}

/**
 * Sum live byte counters only over children that report a usable pair.
 * Missing live fields must degrade to null (the row falls back to the
 * "N / M 项完成" copy) — never to NaN or "0 B / 0 B".
 */
function sumKnownBytes(
  jobs: DownloadJob[],
): { downloaded: number | null; total: number | null } {
  let downloaded = 0;
  let total = 0;
  let any = false;
  for (const job of jobs) {
    const totalBytes = finitePositive(job.total_bytes);
    if (totalBytes == null) {
      continue;
    }
    const downloadedBytes = job.downloaded_bytes;
    if (
      downloadedBytes == null ||
      !Number.isFinite(downloadedBytes) ||
      downloadedBytes < 0
    ) {
      continue;
    }
    downloaded += downloadedBytes;
    total += totalBytes;
    any = true;
  }
  return any ? { downloaded, total } : { downloaded: null, total: null };
}

function groupTitle(
  jobs: DownloadJob[],
  sameVideo: boolean,
  batchId: string,
): string {
  const first = jobs[0];
  // The stored title is the raw video title; the " · P<n>" suffix is only a
  // per-row display label, so it must never be stripped here (a real title
  // ending in "· P12" stays intact).
  if (sameVideo) {
    return first.title;
  }
  const label =
    first.platform === "youtube"
      ? "批量下载"
      : batchId.startsWith("batch-favorites-")
        ? "收藏夹批量"
        : batchId.startsWith("batch-watchlater-")
          ? "稍后再看批量"
          : "空间批量";
  return `${label} · ${jobs.length} 项`;
}

/**
 * Multi-P children display in page order within each status (enqueue order
 * would otherwise be reversed: the backend lists newest rows first). Space
 * batches keep the already-status-sorted order.
 */
function orderGroupJobs(
  jobs: DownloadJob[],
  sameVideo: boolean,
): DownloadJob[] {
  if (!sameVideo) {
    return jobs;
  }
  return [...jobs].sort((a, b) => {
    const diff =
      STATUS_PRIORITY.indexOf(a.status) - STATUS_PRIORITY.indexOf(b.status);
    return diff !== 0 ? diff : a.page_index - b.page_index;
  });
}

function makeGroup(batchId: string, jobs: DownloadJob[]): QueueGroupTask {
  const first = jobs[0];
  const sameVideo = jobs.every((job) => job.video_id === first.video_id);
  jobs = orderGroupJobs(jobs, sameVideo);
  const total = jobs.length;
  let progressSum = 0;
  let doneCount = 0;
  let failedCount = 0;
  for (const job of jobs) {
    const progress = Number.isFinite(job.progress)
      ? Math.min(1, Math.max(0, job.progress))
      : 0;
    progressSum += progress;
    if (job.status === "done") {
      doneCount += 1;
    } else if (job.status === "failed") {
      failedCount += 1;
    }
  }
  const bytes = sumKnownBytes(jobs);
  return {
    kind: "group",
    id: `batch:${batchId}`,
    batchId,
    title: groupTitle(jobs, sameVideo, batchId),
    jobs,
    status: bestStatus(jobs),
    total,
    doneCount,
    failedCount,
    progress: total > 0 ? progressSum / total : 0,
    speed: sumKnownSpeeds(jobs),
    downloadedBytes: bytes.downloaded,
    totalBytes: bytes.total,
    multiPage: sameVideo && total > 1,
  };
}

/**
 * Collapse batch jobs into group tasks, keeping unbatched jobs as single
 * rows. The backend order is the input; `sortJobs` semantics decide the task
 * order (best status first, input order within a status), and each group
 * sits at the position of its highest-priority child.
 */
export function groupQueueTasks(jobs: DownloadJob[]): QueueTask[] {
  const sorted = sortJobs(jobs);
  const batches = new Map<string, DownloadJob[]>();
  const entries: Array<
    { kind: "group"; batchId: string } | { kind: "single"; job: DownloadJob }
  > = [];
  for (const job of sorted) {
    const batchId = job.batch_id ?? null;
    if (!batchId) {
      entries.push({ kind: "single", job });
      continue;
    }
    const existing = batches.get(batchId);
    if (existing) {
      existing.push(job);
    } else {
      batches.set(batchId, [job]);
      entries.push({ kind: "group", batchId });
    }
  }
  return entries.map((entry) => {
    if (entry.kind === "single") {
      return {
        kind: "single" as const,
        id: entry.job.id,
        job: entry.job,
        status: entry.job.status,
      };
    }
    const batchJobs = batches.get(entry.batchId) ?? [];
    // The backend also mints a batch id for a one-item enqueue (e.g. a
    // collection pick where every other item was skipped). Grouping it would
    // render the same job twice — once as the group header and once as its
    // expanded child — so it stays a plain single row.
    if (batchJobs.length === 1) {
      const only = batchJobs[0];
      return {
        kind: "single" as const,
        id: only.id,
        job: only,
        status: only.status,
      };
    }
    return makeGroup(entry.batchId, batchJobs);
  });
}

/**
 * Order done rows by completion time: `updated_at` descending (SQLite UTC
 * datetimes compare lexicographically). Rows without a timestamp keep their
 * relative order after timestamped rows.
 */
function sortDoneByCompletion(jobs: DownloadJob[]): DownloadJob[] {
  return [...jobs].sort((a, b) => {
    const av = a.updated_at ?? "";
    const bv = b.updated_at ?? "";
    if (av === bv) {
      return 0;
    }
    if (!av) {
      return 1;
    }
    if (!bv) {
      return -1;
    }
    return av < bv ? 1 : -1;
  });
}

/** Newest failure timestamp among a failed task's failed children. */
function latestFailedStamp(task: QueueTask): string {
  const jobs = task.kind === "single" ? [task.job] : task.jobs;
  let latest = "";
  for (const job of jobs) {
    if (job.status !== "failed") {
      continue;
    }
    const stamp = job.updated_at ?? "";
    if (stamp > latest) {
      latest = stamp;
    }
  }
  return latest;
}

/**
 * Order failed tasks by their actual failure time (`updated_at` descending,
 * undated last) like done rows. The backend list is created_at DESC and the
 * feed's session recency only covers failures observed live, so neither
 * matches restart history or failed children that tied on creation order.
 */
function sortFailedByRecency(tasks: QueueTask[]): QueueTask[] {
  return [...tasks].sort((a, b) => {
    const av = latestFailedStamp(a);
    const bv = latestFailedStamp(b);
    if (av === bv) {
      return 0;
    }
    if (!av) {
      return 1;
    }
    if (!bv) {
      return -1;
    }
    return av < bv ? 1 : -1;
  });
}

/**
 * Whether the completed summary shows its expand/collapse toggle.
 *
 * `recentDone` is the head of `doneJobs` while idle and empty while a task is
 * active, so a folded summary offers expansion only when the idle preview
 * does not already list every done row. An expanded list always keeps the
 * toggle so it can fold back.
 */
export function showDoneToggle(
  expanded: boolean,
  partition: Pick<QueuePartition, "doneJobs" | "recentDone">,
): boolean {
  return (
    expanded || partition.recentDone.length < partition.doneJobs.length
  );
}

/**
 * Split grouped tasks into the panel's areas: active rows, recent failures,
 * the completed jobs behind the sticky footer, and the idle preview of the
 * first completed rows. `recentDoneFirst` reports whether the newest
 * completion is newer than the newest failure so the two idle sections can
 * be ordered by recency.
 */
export function partitionQueueTasks(tasks: QueueTask[]): QueuePartition {
  const active: QueueTask[] = [];
  const failedAll: QueueTask[] = [];
  const doneJobs: DownloadJob[] = [];
  let failedTotal = 0;
  for (const task of tasks) {
    const jobs = task.kind === "single" ? [task.job] : task.jobs;
    for (const job of jobs) {
      if (job.status === "failed") {
        failedTotal += 1;
      } else if (job.status === "done") {
        doneJobs.push(job);
      }
    }
    if (isActiveStatus(task.status)) {
      active.push(task);
    } else if (task.status === "failed") {
      failedAll.push(task);
    }
  }
  const orderedDone = sortDoneByCompletion(doneJobs);
  const latestDone = orderedDone[0]?.updated_at ?? null;
  // Both idle sections order and decide their flip from their own sorted
  // head: a failure hidden in an active task or cut by the slice must not
  // outweigh the failures the 最近失败 list actually shows.
  const orderedFailed = sortFailedByRecency(failedAll);
  const latestFailed =
    orderedFailed.length > 0
      ? latestFailedStamp(orderedFailed[0]) || null
      : null;
  return {
    active,
    failed: orderedFailed.slice(0, RECENT_FAILED_LIMIT),
    failedTotal,
    doneJobs: orderedDone,
    // Idle only: while anything is still downloading, completions stay in
    // the folded footer instead of pushing active rows down.
    recentDone:
      active.length === 0 ? orderedDone.slice(0, RECENT_DONE_LIMIT) : [],
    // A tie keeps the failures on top, like the layout before timestamps.
    recentDoneFirst:
      latestDone !== null && latestFailed !== null && latestDone > latestFailed,
  };
}

/**
 * Keyboard focus captured while its control is still attached: the element,
 * its row key, the control's `data-action` (null when it has none) and every
 * row key in DOM order at that moment. A row that later swaps or moves its
 * buttons detaches the element, which can no longer tell which row it belonged
 * to, so the row is resolved here instead.
 */
export interface RowFocusRecord {
  el: Element;
  rowKey: string;
  action: string | null;
  rowKeys: readonly string[];
}

/** One `[data-row-key]` node as a commit leaves it. */
export interface RowPresence {
  key: string;
  /** AnimatePresence is animating the node out; it is no longer a destination. */
  exiting: boolean;
}

/**
 * Destination rows, nearest first, for focus the recorded row can no longer
 * hold (it moved to another section, swapped its buttons, or left). The live
 * row with the same key comes first when it exists. Otherwise the rows that
 * followed the recorded one in DOM order, then those above it, keep only the
 * live ones: like a listbox deleting its focused item, focus goes to the next
 * item and to the previous one when it was last. Exiting nodes are skipped:
 * within the exit window the old node still carries the key. Empty when no
 * live row remains.
 */
export function focusRestoreRows(
  record: Pick<RowFocusRecord, "rowKey" | "rowKeys">,
  rows: readonly RowPresence[],
): string[] {
  const live = new Set(
    rows.filter((row) => !row.exiting).map((row) => row.key),
  );
  if (live.has(record.rowKey)) return [record.rowKey];
  const at = record.rowKeys.indexOf(record.rowKey);
  const remaining = (keys: readonly string[]) =>
    keys.filter((key) => live.has(key));
  return [
    ...remaining(record.rowKeys.slice(at + 1)),
    ...remaining(record.rowKeys.slice(0, at).reverse()),
  ];
}
