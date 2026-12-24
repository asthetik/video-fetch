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

/** Keep only jobs belonging to the displayed source (undefined = all jobs). */
export function filterJobsByPlatform(
  jobs: DownloadJob[],
  platform?: string | null,
): DownloadJob[] {
  const scope = platform?.trim();
  if (!scope) {
    return jobs;
  }
  return jobs.filter((job) => job.platform === scope);
}

/** Statuses that keep a job in the queue's active area (paused is resumable). */
export function isActiveStatus(status: JobStatus): boolean {
  return status === "pending" || status === "running" || status === "paused";
}

/**
 * True when a pause call actually parked the row. A row that finished or
 * failed before the pause landed comes back in its terminal status unchanged.
 */
export function pauseParked(job: Pick<DownloadJob, "status">): boolean {
  return job.status === "paused";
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
