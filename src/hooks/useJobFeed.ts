import { useCallback, useEffect, useRef, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { api } from "../lib/tauri";
import { loadJobsFromStore, invalidateJobListLoader } from "../lib/jobListLoader";
import { toErrorMessage } from "../lib/asyncAction";
import { createListenerBag } from "../lib/listenerBag";
import { applyProgressPatch, replaceJob } from "../lib/jobFeedReducer";
import type { DownloadProgressPayload } from "../lib/downloadProgress";
import type { DownloadJob } from "../types";

/** Trailing wait before a terminal patch triggers its forced reload. */
const TERMINAL_RELOAD_MS = 200;

export interface JobFeed {
  /** Backend-order snapshot; sorting and grouping are derived by the consumer. */
  jobs: DownloadJob[];
  loading: boolean;
  error: string | null;
  reload: (options?: { force?: boolean }) => Promise<void>;
  /** Merge a job returned by a mutation without re-sorting the snapshot. */
  applyPatch: (job: DownloadJob) => void;
  /** Manual retry: resets loading first so clicks cannot stack concurrent loads. */
  retry: () => void;
}

/**
 * Live job feed for the download queue (v1: queue only — HistoryPage keeps
 * its own loader). Listens to `download://progress` and `download://restored`
 * only: progress patches merge in place, an unknown id or a terminal patch
 * triggers a reload, and a restore forces one so a stale coalesced snapshot
 * cannot resurrect deleted rows. The feed stores backend order; consumers
 * derive sorting/grouping (`sortJobs` / `queueGroups`).
 */
export function useJobFeed(): JobFeed {
  const [jobs, setJobs] = useState<DownloadJob[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  // Synchronous mirror of `jobs`: event handlers and mutations read the
  // latest snapshot without waiting for a render (two progress events in one
  // tick must not both merge onto the same stale array).
  const jobsRef = useRef<DownloadJob[]>([]);
  // Generation of the newest reload: a slow non-forced response that settles
  // after a forced reload must not overwrite the fresher snapshot or error.
  const requestSeqRef = useRef(0);
  // Trailing timer that coalesces a finishing batch's terminal reloads.
  const terminalTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);

  const reload = useCallback(async (options: { force?: boolean } = {}) => {
    const seq = ++requestSeqRef.current;
    try {
      // The shared loader merges concurrent reloads (terminal-event
      // storms) into one list_jobs call. Mutations pass force: true — a
      // coalesced snapshot taken before the mutation would resurrect
      // deleted rows.
      const list = await loadJobsFromStore(
        async () => api.listJobs(),
        options,
      );
      if (seq !== requestSeqRef.current) {
        return;
      }
      // Keep the backend's raw order here; queueGroups sorts at render time.
      jobsRef.current = list;
      setJobs(list);
      setError(null);
    } catch (err) {
      if (seq !== requestSeqRef.current) {
        return;
      }
      // The persistent error state in the queue replaces the old transient
      // toast: a failed load must not masquerade as an empty queue.
      setError(toErrorMessage(err));
    } finally {
      if (seq === requestSeqRef.current) {
        setLoading(false);
      }
    }
  }, []);

  useEffect(() => {
    void reload();
  }, [reload]);

  const applyPatch = useCallback((job: DownloadJob) => {
    const next = replaceJob(jobsRef.current, job);
    jobsRef.current = next;
    setJobs(next);
  }, []);

  const retry = useCallback(() => {
    setLoading(true);
    void reload();
  }, [reload]);

  useEffect(() => {
    const listeners = createListenerBag();

    void listen<DownloadProgressPayload>("download://progress", (event) => {
      const patch = event.payload;
      const result = applyProgressPatch(jobsRef.current, patch);
      if (result.kind === "unknown") {
        // A row the snapshot has never seen: fetch the full list (coalesced
        // with any in-flight load).
        void reload();
        return;
      }
      jobsRef.current = result.jobs;
      setJobs(result.jobs);
      if (result.terminal) {
        // Terminal rows pick up persisted metadata (output_path, file_size)
        // the live event payload does not carry. Force: a reload started
        // before the terminal write must not overwrite the settled row. One
        // trailing reload covers every child finishing in the same burst.
        // Invalidate any in-flight reload now: the timer defers reload()'s own
        // seq bump, so an older response could otherwise land mid-window and
        // overwrite this patch with a pre-terminal snapshot. Also drop the
        // loader's coalescing slot so a non-forced reload started during the
        // window cannot attach to that pre-terminal request with a newer seq.
        requestSeqRef.current += 1;
        invalidateJobListLoader();
        if (terminalTimerRef.current === null) {
          terminalTimerRef.current = setTimeout(() => {
            terminalTimerRef.current = null;
            void reload({ force: true });
          }, TERMINAL_RELOAD_MS);
        }
      }
    }).then(listeners.track);

    // An undo on one surface must refresh the other: restore emits this
    // event instead of relying on the deleting page still being mounted.
    void listen<string>("download://restored", () => {
      // A restore is a mutation (a row came back): force a fresh fetch.
      void reload({ force: true });
    }).then(listeners.track);

    return () => {
      if (terminalTimerRef.current !== null) {
        clearTimeout(terminalTimerRef.current);
        terminalTimerRef.current = null;
      }
      listeners.dispose();
    };
  }, [reload]);

  return { jobs, loading, error, reload, applyPatch, retry };
}
