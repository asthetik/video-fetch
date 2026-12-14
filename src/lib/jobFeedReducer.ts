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
