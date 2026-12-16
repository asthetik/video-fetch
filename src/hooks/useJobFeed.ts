import { useCallback, useEffect, useRef, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { api } from "../lib/tauri";
import { loadJobsFromStore, invalidateJobListLoader } from "../lib/jobListLoader";
import { toErrorMessage } from "../lib/asyncAction";
import { createListenerBag } from "../lib/listenerBag";
import { applyProgressPatch, newlyFailedIds, orderFailedByRecency, replaceJob } from "../lib/jobFeedReducer";
import type { DownloadProgressPayload } from "../lib/downloadProgress";
import type { DownloadJob } from "../types";

/** Trailing wait before a terminal patch triggers its forced reload. */
const TERMINAL_RELOAD_MS = 200;
/** Upper bound on how long a resettable burst may postpone the forced reload. */
const FORCED_RELOAD_MAX_WAIT_MS = 1000;

export interface JobFeed {
  /** Backend-order snapshot; sorting and grouping are derived by the consumer. */
  jobs: DownloadJob[];
  loading: boolean;
  error: string | null;
  reload: (options?: { force?: boolean }) => Promise<void>;
  /** Merge a job returned by a mutation without re-sorting the snapshot. */
  applyPatch: (job: DownloadJob) => void;
  /** Drop a row the backend just deleted so an in-flight reload cannot resurrect it. */
  removeJob: (id: string) => void;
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
  // Trailing timer that coalesces forced reloads (terminal patches and
  // mutation patches) behind one fresh list_jobs call.
  const terminalTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  // When the current debounce window started, so a continuous stream of
  // invalidations cannot postpone the forced reload forever.
  const forcedReloadFirstAtRef = useRef<number | null>(null);
  // Session failure recency (job id -> monotonic failure order). A forced
  // reload returns created_at order, which would otherwise undo the
  // newest-failed-first placement the live patch gave the failed section.
  const failureRecencyRef = useRef(new Map<string, number>());
  const failureCounterRef = useRef(0);
  // Recency of rows deleted this session, kept for the verify-undo window: an
  // undo puts a failed row back and it must keep its place in 最近失败.
  const removedRecencyRef = useRef(new Map<string, number>());

  const markFailed = useCallback((id: string) => {
    failureCounterRef.current += 1;
    failureRecencyRef.current.set(id, failureCounterRef.current);
  }, []);

  // Drop an in-flight reload response and the loader's coalescing slot, so a
  // snapshot taken before the state change behind it cannot land afterwards
  // (or be attached to by the next non-forced load).
  const invalidateInFlightReload = useCallback(() => {
    requestSeqRef.current += 1;
    invalidateJobListLoader();
  }, []);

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
      // A reload can be the first place a failure becomes visible when the
      // progress event lands after it: record those transitions now (reverse
      // order so the fresh list's first row receives the highest counter).
      const recency = failureRecencyRef.current;
      for (const id of newlyFailedIds(jobsRef.current, list).reverse()) {
        if (!recency.has(id)) {
          markFailed(id);
        }
      }
      // Prune recency entries that left the failed set (deleted, retried,
      // restored), then re-assert the surviving failure order on the fresh
      // snapshot.
      const failedIds = new Set(
        list.filter((job) => job.status === "failed").map((job) => job.id),
      );
      for (const id of [...recency.keys()]) {
        if (!failedIds.has(id)) {
          recency.delete(id);
        }
      }
      // Keep the backend's raw order here; queueGroups sorts at render time.
      const ordered = orderFailedByRecency(list, recency);
      jobsRef.current = ordered;
      setJobs(ordered);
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
  }, [markFailed]);

  useEffect(() => {
    void reload();
  }, [reload]);

  // Debounce a burst of invalidations into one trailing forced reload. A
  // continuous stream (e.g. unknown-id progress ticks for several unseen
  // rows) may reset the debounce only until the max wait, after which the
  // armed timer fires anyway so the reload is never starved.
  const scheduleForcedReload = useCallback(() => {
    const now = Date.now();
    if (terminalTimerRef.current !== null) {
      const firstAt = forcedReloadFirstAtRef.current ?? now;
      if (now - firstAt < FORCED_RELOAD_MAX_WAIT_MS) {
        clearTimeout(terminalTimerRef.current);
      } else {
        return;
      }
    } else {
      forcedReloadFirstAtRef.current = now;
    }
    terminalTimerRef.current = setTimeout(() => {
      terminalTimerRef.current = null;
      forcedReloadFirstAtRef.current = null;
      void reload({ force: true });
    }, TERMINAL_RELOAD_MS);
  }, [reload]);

  const applyPatch = useCallback((job: DownloadJob) => {
    const previous = jobsRef.current.find((existing) => existing.id === job.id);
    if (job.status === "failed" && previous?.status !== "failed") {
      markFailed(job.id);
    }
    // The mutation's returned row is authoritative, but a reload started
    // before the mutation still holds a pre-mutation snapshot: drop it and
    // schedule one trailing forced reload (also picking up persisted
    // metadata and reconciling rows the patch does not touch).
    invalidateInFlightReload();
    const next = replaceJob(jobsRef.current, job);
    jobsRef.current = next;
    setJobs(next);
    scheduleForcedReload();
  }, [invalidateInFlightReload, markFailed, scheduleForcedReload]);

  const removeJob = useCallback((id: string) => {
    // An in-flight reload started before the delete carries the row: drop it
    // so the deleted row cannot be resurrected when it lands.
    invalidateInFlightReload();
    const recency = failureRecencyRef.current.get(id);
    if (recency !== undefined) {
      removedRecencyRef.current.set(id, recency);
      failureRecencyRef.current.delete(id);
    }
    const next = jobsRef.current.filter((job) => job.id !== id);
    jobsRef.current = next;
    setJobs(next);
  }, [invalidateInFlightReload]);

  const retry = useCallback(() => {
    setLoading(true);
    void reload();
  }, [reload]);

  useEffect(() => {
    const listeners = createListenerBag();

    void listen<DownloadProgressPayload>("download://progress", (event) => {
      const patch = event.payload;
      const previous = jobsRef.current.find((job) => job.id === patch.id);
      const result = applyProgressPatch(jobsRef.current, patch);
      if (result.kind === "unknown") {
        // A row the snapshot has never seen (or a terminal event whose
        // snapshot lacks it): drop any in-flight pre-event snapshot and let
        // the debounced forced reload fetch fresh (bursts of unknown ticks
        // collapse into one request). A failed row still needs its failure
        // recency recorded so the fresh snapshot cannot drop it down the
        // failed slice; the reload's prune step drops it if the row is gone.
        if (patch.status === "failed") {
          markFailed(patch.id);
        }
        invalidateInFlightReload();
        scheduleForcedReload();
        return;
      }
      jobsRef.current = result.jobs;
      setJobs(result.jobs);
      if (
        result.terminal &&
        patch.status === "failed" &&
        previous?.status !== "failed"
      ) {
        markFailed(patch.id);
      }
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
        invalidateInFlightReload();
        scheduleForcedReload();
      }
    }).then(listeners.track);

    // An undo on one surface must refresh the other: restore emits this
    // event instead of relying on the deleting page still being mounted.
    void listen<string>("download://restored", (event) => {
      // An undone delete puts a failed row back: restore the recency it had
      // when deleted so it keeps its place in the recent-failed slice.
      const stashed = removedRecencyRef.current.get(event.payload);
      if (stashed !== undefined) {
        removedRecencyRef.current.delete(event.payload);
        failureRecencyRef.current.set(event.payload, stashed);
      }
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

  return { jobs, loading, error, reload, applyPatch, removeJob, retry };
}
