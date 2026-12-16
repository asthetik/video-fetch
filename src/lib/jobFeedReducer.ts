import type { DownloadJob } from "../types";
import { type DownloadProgressPayload, mergeJob } from "./downloadProgress.ts";

/**
 * Outcome of merging one `download://progress` event into the feed snapshot.
 * `unknown` means the event names a row the snapshot has never seen (the
 * list was not loaded yet or another surface enqueued it): the hook reloads.
 * `terminal` means the patch settled the row: the hook reloads so persisted
 * fields (output_path, file_size) replace the live-only event fields.
 */
export type ProgressPatchResult =
  | { kind: "unknown"; jobs: DownloadJob[] }
  | { kind: "merged"; jobs: DownloadJob[]; terminal: boolean };

/**
 * Put `job` into the raw-order snapshot without sorting it.
 *
 * An existing row keeps its slot — a ticking progress bar must not reshuffle
 * the stored snapshot, sorting is the consumer's job (`queueGroups`). The one
 * exception is a row that just became failed: it moves ahead of every failed
 * row that was already there, so the failed section stays newest-first
 * after the consumer's stable sort.
 */
function placeJob(jobs: DownloadJob[], job: DownloadJob): DownloadJob[] {
  const index = jobs.findIndex((j) => j.id === job.id);
  const existing = index >= 0 ? jobs[index] : null;
  const next = [...jobs];
  if (existing) {
    next.splice(index, 1);
  }
  const newlyFailed = job.status === "failed" && existing?.status !== "failed";
  if (newlyFailed) {
    const firstFailed = next.findIndex((j) => j.status === "failed");
    next.splice(firstFailed < 0 ? next.length : firstFailed, 0, job);
  } else {
    next.splice(index >= 0 ? index : next.length, 0, job);
  }
  return next;
}

export function applyProgressPatch(
  jobs: DownloadJob[],
  patch: DownloadProgressPayload,
): ProgressPatchResult {
  const index = jobs.findIndex((j) => j.id === patch.id);
  if (index < 0) {
    return { kind: "unknown", jobs };
  }
  const previous = jobs[index];
  const merged = mergeJob(previous, patch);
  return {
    kind: "merged",
    jobs: placeJob(jobs, merged),
    // A patch on a row that is already terminal is ignored by mergeJob, so a
    // repeated terminal event must not force another reload.
    terminal:
      merged !== previous &&
      (patch.status === "done" || patch.status === "failed"),
  };
}

/**
 * Merge a job returned by a mutation (pause/resume/cancel/retry) into the
 * snapshot. Existing rows keep their slot; an unseen row is appended unless
 * it is failed. No sorting here either — see `placeJob`.
 */
export function replaceJob(
  jobs: DownloadJob[],
  job: DownloadJob,
): DownloadJob[] {
  return placeJob(jobs, job);
}

/**
 * Re-assert the session's failure recency after a fresh list_jobs snapshot.
 * list_jobs orders rows by created_at DESC, so a job that failed just now but
 * was created earlier would drop back down (or out of the 3-row failed slice)
 * once the terminal forced reload lands, undoing placeJob's hoist. Rows known
 * to have failed this session come first, newest failure first; every other
 * row keeps the backend order in its original slot.
 */
export function orderFailedByRecency(
  jobs: DownloadJob[],
  recency: ReadonlyMap<string, number>,
): DownloadJob[] {
  if (recency.size === 0) {
    return jobs;
  }
  const failed = jobs.filter((job) => job.status === "failed");
  if (failed.length === 0) {
    return jobs;
  }
  const known = failed
    .filter((job) => recency.has(job.id))
    .sort((a, b) => (recency.get(b.id) ?? 0) - (recency.get(a.id) ?? 0));
  if (known.length === 0) {
    return jobs;
  }
  const ordered = [
    ...known,
    ...failed.filter((job) => !recency.has(job.id)),
  ];
  let index = 0;
  return jobs.map((job) =>
    job.status === "failed" ? ordered[index++] : job,
  );
}

/**
 * Ids that were non-failed in the previous snapshot and are failed in the
 * fresh one (backend list order). A reload can be the first place a failure
 * becomes visible when the progress event lands after it, so the hook records
 * failure recency for these transitions too. Rows absent from the previous
 * snapshot (initial load, newly enqueued) are excluded so a first page of
 * legacy failures never gets marked as freshly failed in reverse order.
 */
export function newlyFailedIds(
  previous: DownloadJob[],
  fresh: DownloadJob[],
): string[] {
  const previousStatus = new Map(
    previous.map((job) => [job.id, job.status]),
  );
  return fresh
    .filter(
      (job) =>
        job.status === "failed" &&
        previousStatus.has(job.id) &&
        previousStatus.get(job.id) !== "failed",
    )
    .map((job) => job.id);
}

/**
 * Reconcile the session's failure ranks with a fresh failed-id set.
 *
 * - A present id clears its absence marker and keeps its rank (a delete
 *   followed by undo within the grace window therefore restores the old
 *   最近失败 slot, regardless of which surface deleted the row).
 * - A missing id records when it was first seen missing; once it has been
 *   absent for at least `ttlMs` (matching the backend's undo window) its rank
 *   and marker are dropped.
 *
 * Mutates both maps in place.
 */
export function pruneFailureRanks(
  recency: Map<string, number>,
  absentSince: Map<string, number>,
  failedIds: ReadonlySet<string>,
  nowMs: number,
  ttlMs: number,
): void {
  for (const id of [...recency.keys()]) {
    if (failedIds.has(id)) {
      absentSince.delete(id);
      continue;
    }
    const since = absentSince.get(id);
    if (since === undefined) {
      absentSince.set(id, nowMs);
    } else if (nowMs - since >= ttlMs) {
      recency.delete(id);
      absentSince.delete(id);
    }
  }
}
