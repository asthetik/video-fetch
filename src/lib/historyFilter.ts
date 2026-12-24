import type { DownloadJob } from "../types";

export type HistoryStatusFilter = "all" | "done" | "failed";

export interface HistoryFilterOptions {
  query: string;
  status: HistoryStatusFilter;
}

/**
 * Client-side history search: case-insensitive match against title, uploader,
 * output path, and failure reason. The status filter only narrows by row
 * status; query matching is shared with the toolbar counts.
 */
export function historyMatchesQuery(job: DownloadJob, query: string): boolean {
  const q = query.trim().toLowerCase();
  if (!q) {
    return true;
  }
  return [job.title, job.uploader ?? "", job.output_path ?? "", job.error ?? ""].some(
    (field) => field.toLowerCase().includes(q),
  );
}

/** Client-side history filtering: query match plus optional status scope. */
export function filterHistoryJobs(
  jobs: DownloadJob[],
  { query, status }: HistoryFilterOptions,
): DownloadJob[] {
  return jobs.filter((job) => {
    if (status !== "all" && job.status !== status) {
      return false;
    }
    return historyMatchesQuery(job, query);
  });
}

/**
 * The jobs the history page renders and counts: everything except paused.
 * Paused jobs live only in the download queue (an active, resumable state);
 * the in-progress pinned group shows pending/running via its own filter.
 */
export function historyVisibleJobs(jobs: DownloadJob[]): DownloadJob[] {
  return jobs.filter((job) => job.status !== "paused");
}
