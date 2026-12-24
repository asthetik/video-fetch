import { useCallback, useEffect, useRef, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { api } from "../lib/tauri";
import { loadJobsFromStore, invalidateJobListLoader } from "../lib/jobListLoader";
import { toErrorMessage } from "../lib/asyncAction";
import { createListenerBag } from "../lib/listenerBag";
import {
  applyProgressPatch,
  newlyFailedIds,
  orderFailedByRecency,
  pruneFailureRanks,
  replaceJob,
} from "../lib/jobFeedReducer";
import type { DownloadProgressPayload } from "../lib/downloadProgress";
import type { DownloadJob } from "../types";

/** Trailing wait before a terminal patch triggers its forced reload. */
const TERMINAL_RELOAD_MS = 200;
/** Upper bound on how long a resettable burst may postpone the forced reload. */
const FORCED_RELOAD_MAX_WAIT_MS = 1000;
/** How long a failure rank survives after its row leaves the failed set
 * (matches the backend's 60 s RecentDeletedJobs undo window, so an undo —
 * from the queue or from history — restores the row's 最近失败 position). */
const FAILURE_RECENCY_ABSENCE_TTL_MS = 60_000;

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
  // First reload time an id was seen missing from the failed set. A rank is
  // kept for the undo window so a restored failed row gets its old slot back
  // regardless of which surface deleted it.
  const failureAbsentSinceRef = useRef(new Map<string, number>());

  const markFailed = useCallback((id: string, refresh = true) => {
    // refresh=false keeps a rank still held for the undo grace window: an
    // unknown-id tick (the row is absent because it was just deleted) must
    // not promote a deleted failure above the failures that happened later.
    if (!refresh && failureRecencyRef.current.has(id)) {
      return;
    }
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
      // Record failures this reload is the first to observe (the progress
      // event may land after it). Marking in reverse gives the fresh list's
      // first row the highest counter.
      const recency = failureRecencyRef.current;
      for (const id of newlyFailedIds(jobsRef.current, list).reverse()) {
        markFailed(id);
      }
      // Reconcile failure ranks: present ids clear their absence marker and
      // keep their rank (undo grace window); missing ids prune after 60 s.
      const nowMs = Date.now();
      const failedIds = new Set(
        list.filter((job) => job.status === "failed").map((job) => job.id),
      );
      pruneFailureRanks(
        recency,
        failureAbsentSinceRef.current,
        failedIds,
        nowMs,
        FAILURE_RECENCY_ABSENCE_TTL_MS,
      );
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
    } else if (job.status !== "failed") {
      // A retried/resumed row is no longer failed: drop any stale failure
      // recency so a later re-failure is ranked as a fresh failure.
      failureRecencyRef.current.delete(job.id);
      failureAbsentSinceRef.current.delete(job.id);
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
    // so the deleted row cannot be resurrected when it lands. The failure
    // rank is intentionally left in place: the absence grace window keeps it
    // for the undo TTL so a restore (queue or history) gets its old slot.
    invalidateInFlightReload();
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
        // snapshot lacks it): schedule a forced fetch fresh. No invalidation
        // here: an unknown tick has changed nothing locally, and bumping the
        // generation on every tick would keep dropping the very reload that
        // is about to add the row. The forced reload bumps the generation
        // itself, superseding any older in-flight response. A failed row
        // records its recency only if it has none: a deleted row's rank may
        // still be held for the undo grace window and must not be promoted by
        // a stray tick. The reload's prune step drops it if the row is gone.
        if (patch.status === "failed") {
          markFailed(patch.id, false);
        }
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
    // event instead of relying on the deleting page still being mounted. The
    // reload keeps the row's failure rank (still inside the absence grace
    // window) so a restored failed row returns to its old 最近失败 slot.
    void listen<string>("download://restored", () => {
      // A restore is a mutation (a row came back): drop any pre-restore
      // snapshot and debounce a burst (bulk undo restores rows one by one)
      // into one trailing forced fetch.
      invalidateInFlightReload();
      scheduleForcedReload();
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
