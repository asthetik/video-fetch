import type { DownloadJob, JobStatus } from "../types";

function rank(status: JobStatus): number {
  switch (status) {
    case "running":
      return 0;
    case "pending":
      return 1;
    case "paused":
      return 2;
    case "failed":
      return 3;
    case "done":
      return 4;
  }
}

/** Statuses that keep a job in the queue's active area (paused is resumable). */
export function isActiveStatus(status: JobStatus): boolean {
  return status === "pending" || status === "running" || status === "paused";
}

/** Stable status ordering; within the same status, keep input relative order. */
export function sortJobs(jobs: DownloadJob[]): DownloadJob[] {
  return [...jobs]
    .map((job, index) => ({ job, index }))
    .sort((a, b) => {
      const diff = rank(a.job.status) - rank(b.job.status);
      return diff !== 0 ? diff : a.index - b.index;
    })
    .map(({ job }) => job);
}
