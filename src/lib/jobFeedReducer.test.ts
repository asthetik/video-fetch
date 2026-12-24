import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { describe, it } from "node:test";
import type { DownloadJob, JobStatus } from "../types";
import {
  applyProgressPatch,
  newlyFailedIds,
  orderFailedByRecency,
  pruneFailureRanks,
  replaceJob,
} from "./jobFeedReducer.ts";
import { groupQueueTasks, partitionQueueTasks } from "./queueGroups.ts";
import type { DownloadProgressPayload } from "./downloadProgress.ts";

function job(
  id: string,
  status: JobStatus,
  overrides: Partial<DownloadJob> = {},
): DownloadJob {
  return {
    id,
    url: "https://www.bilibili.com/video/BV1",
    video_id: "BV1",
    page_index: 1,
    format_id: "80",
    title: id,
    uploader: "",
    output_template: "%(title)s.%(ext)s",
    status,
    progress: status === "done" ? 1 : 0,
    error: status === "failed" ? "网络错误" : null,
    output_path: null,
    batch_id: null,
    platform: "bilibili",
    ...overrides,
  };
}

function patch(
  id: string,
  status: JobStatus,
  extra: Partial<DownloadProgressPayload> = {},
): DownloadProgressPayload {
  return { id, status, progress: 0.4, ...extra };
}

describe("applyProgressPatch", () => {
  it("merges in place without sorting the raw snapshot", () => {
    const jobs = [
      job("done", "done", { progress: 1 }),
      job("run", "running", { progress: 0.1 }),
      job("pend", "pending", { progress: 0 }),
    ];
    const result = applyProgressPatch(jobs, patch("run", "running", { progress: 0.6 }));
    assert.equal(result.kind, "merged");
    assert.deepEqual(
      result.jobs.map((j) => j.id),
      ["done", "run", "pend"],
      "the feed keeps backend raw order; queueGroups sorts at render time",
    );
    assert.equal(result.jobs[1].progress, 0.6);
    if (result.kind === "merged") {
      assert.equal(result.terminal, false);
    }
  });

  it("reports an unknown id without touching the snapshot", () => {
    const jobs = [job("a", "running")];
    const result = applyProgressPatch(jobs, patch("missing", "running"));
    assert.equal(result.kind, "unknown");
    assert.equal(result.jobs, jobs);
  });

  it("flags done and failed patches as terminal, others not", () => {
    const base = [job("a", "running")];
    for (const [status, terminal] of [
      ["done", true],
      ["failed", true],
      ["running", false],
      ["pending", false],
      ["paused", false],
    ] as const) {
      const result = applyProgressPatch(base, patch("a", status));
      assert.equal(result.kind, "merged");
      if (result.kind === "merged") {
        assert.equal(result.terminal, terminal, `${status} terminal flag`);
      }
    }
  });

  it("moves a newly failed row ahead of older failed rows so the failed list stays newest-first", () => {
    const jobs = [
      job("r", "running"),
      job("f-old", "failed"),
      job("p", "pending"),
    ];
    const result = applyProgressPatch(jobs, patch("r", "failed", { error: "网络错误" }));
    assert.equal(result.kind, "merged");
    const tasks = groupQueueTasks(result.jobs);
    const part = partitionQueueTasks(tasks);
    assert.deepEqual(
      part.failed.map((t) => t.id),
      ["r", "f-old"],
    );
    assert.deepEqual(
      part.active.map((t) => t.id),
      ["p"],
    );
  });

  it("does not force a reload on a repeated terminal patch for an already terminal row", () => {
    const jobs = [job("done", "done", { progress: 1 })];
    const result = applyProgressPatch(jobs, patch("done", "done", { progress: 1 }));
    assert.equal(result.kind, "merged");
    if (result.kind === "merged") {
      assert.equal(result.terminal, false, "mergeJob ignored the patch; nothing changed");
    }
    const failed = [job("f", "failed")];
    const again = applyProgressPatch(failed, patch("f", "failed"));
    if (again.kind !== "merged") return assert.fail("expected merged");
    assert.equal(again.terminal, false);
  });

  it("drops a stale running patch for a paused row (mergeJob guard)", () => {
    const jobs = [job("pa", "paused", { progress: 0.3 })];
    const result = applyProgressPatch(jobs, patch("pa", "running", { progress: 0.9 }));
    assert.equal(result.kind, "merged");
    assert.equal(result.jobs[0].status, "paused");
    assert.equal(result.jobs[0].progress, 0.3);
  });

  it("keeps batch_id/platform from the snapshot when a patch merges", () => {
    const jobs = [job("a", "running", { batch_id: "b1", platform: "bilibili" })];
    const result = applyProgressPatch(jobs, patch("a", "running", { progress: 0.7 }));
    const merged = result.kind === "merged" ? result.jobs[0] : null;
    assert.equal(merged?.batch_id, "b1");
    assert.equal(merged?.platform, "bilibili");
  });
});

describe("replaceJob", () => {
  it("replaces an existing row in its original slot", () => {
    const jobs = [job("a", "running"), job("b", "pending"), job("c", "done")];
    const next = replaceJob(jobs, job("b", "paused"));
    assert.deepEqual(
      next.map((j) => `${j.id}:${j.status}`),
      ["a:running", "b:paused", "c:done"],
    );
  });

  it("appends an unseen non-failed row", () => {
    const jobs = [job("a", "done")];
    const next = replaceJob(jobs, job("new", "pending"));
    assert.deepEqual(
      next.map((j) => j.id),
      ["a", "new"],
    );
  });

  it("places an unseen failed row ahead of existing failed rows", () => {
    const jobs = [job("f-old", "failed"), job("p", "pending")];
    const next = replaceJob(jobs, job("f-new", "failed"));
    const part = partitionQueueTasks(groupQueueTasks(next));
    assert.deepEqual(
      part.failed.map((t) => t.id),
      ["f-new", "f-old"],
    );
  });

  it("retry pending leaves the failed group", () => {
    const base = [job("f", "failed"), job("r", "running")];
    const next = replaceJob(base, job("f", "pending"));
    const part = partitionQueueTasks(groupQueueTasks(next));
    assert.deepEqual(
      part.active.map((t) => t.id),
      ["r", "f"],
    );
    assert.equal(part.failed.length, 0);
  });
});

describe("orderFailedByRecency", () => {
  it("leaves the backend order untouched when nothing failed this session", () => {
    const jobs = [job("f1", "failed"), job("r", "running"), job("f2", "failed")];
    const ordered = orderFailedByRecency(jobs, new Map());
    assert.equal(ordered, jobs, "no session failures: keep the snapshot as-is");
  });

  it("re-asserts failure recency so a just-failed old row stays first after reload", () => {
    // list_jobs orders by created_at DESC: the row created later sits first,
    // while the long-running row that just failed sits last. The session
    // recency map must hoist it back to the front of the failed block so the
    // 3-row recent-failed slice cannot drop it.
    const snapshot = [
      job("f-created-later", "failed"),
      job("still-running", "running"),
      job("long-running", "failed"),
    ];
    const ordered = orderFailedByRecency(
      snapshot,
      new Map([["long-running", 1]]),
    );
    assert.deepEqual(
      ordered.map((j) => j.id),
      ["long-running", "still-running", "f-created-later"],
    );
    const part = partitionQueueTasks(groupQueueTasks(ordered));
    assert.deepEqual(
      part.failed.map((t) => t.id),
      ["long-running", "f-created-later"],
    );
  });

  it("orders multiple session failures newest-failure-first", () => {
    const snapshot = [
      job("a", "failed"),
      job("b", "failed"),
      job("c", "failed"),
    ];
    const ordered = orderFailedByRecency(
      snapshot,
      new Map([
        ["a", 1],
        ["c", 2],
      ]),
    );
    assert.deepEqual(
      ordered.map((j) => j.id),
      ["c", "a", "b"],
    );
  });

  it("ignores recency entries for rows that are no longer failed", () => {
    const snapshot = [job("retried", "pending"), job("f", "failed")];
    const ordered = orderFailedByRecency(
      snapshot,
      new Map([
        ["retried", 5],
        ["f", 1],
      ]),
    );
    assert.deepEqual(
      ordered.map((j) => j.id),
      ["retried", "f"],
    );
  });
});

describe("newlyFailedIds", () => {
  it("returns only rows that were non-failed before and failed now", () => {
    const previous = [
      job("was-running", "running"),
      job("already-failed", "failed"),
      job("still-running", "running"),
    ];
    const fresh = [
      job("was-running", "failed"),
      job("already-failed", "failed"),
      job("still-running", "running"),
    ];
    assert.deepEqual(newlyFailedIds(previous, fresh), ["was-running"]);
  });

  it("excludes rows missing from the previous snapshot (initial load / new rows)", () => {
    const previous = [job("known-running", "running")];
    const fresh = [
      job("legacy-failed", "failed"),
      job("known-running", "failed"),
    ];
    assert.deepEqual(
      newlyFailedIds(previous, fresh),
      ["known-running"],
      "an initial page of old failures must not be marked as freshly failed",
    );
    assert.deepEqual(newlyFailedIds([], fresh), []);
  });

  it("keeps the fresh backend order so reversed marking preserves it", () => {
    const previous = [job("a", "running"), job("b", "running")];
    const fresh = [job("a", "failed"), job("b", "failed")];
    assert.deepEqual(newlyFailedIds(previous, fresh), ["a", "b"]);
  });
});

describe("pruneFailureRanks", () => {
  const TTL = 60_000;

  it("records the first absence without dropping the rank, then prunes at the TTL boundary", () => {
    const recency = new Map([["a", 1]]);
    const absentSince = new Map<string, number>();
    pruneFailureRanks(recency, absentSince, new Set(["b"]), 1000, TTL);
    assert.equal(recency.get("a"), 1, "the rank must survive its first absence");
    assert.equal(absentSince.get("a"), 1000);

    pruneFailureRanks(recency, absentSince, new Set(["b"]), 30_000, TTL);
    assert.equal(recency.get("a"), 1, "still inside the undo grace window");
    assert.equal(absentSince.get("a"), 1000, "the first absence time must not move");

    pruneFailureRanks(recency, absentSince, new Set(["b"]), 61_000, TTL);
    assert.equal(recency.has("a"), false, "absent for the full TTL: rank pruned");
    assert.equal(absentSince.has("a"), false);
  });

  it("does not prune one millisecond before the TTL", () => {
    const recency = new Map([["a", 1]]);
    const absentSince = new Map([["a", 1000]]);
    pruneFailureRanks(recency, absentSince, new Set(), 60_999, TTL);
    assert.equal(recency.get("a"), 1);
    assert.equal(absentSince.get("a"), 1000);
  });

  it("clears the absence marker when the row comes back (undo) and keeps its old rank", () => {
    const recency = new Map([
      ["a", 1],
      ["b", 2],
    ]);
    const absentSince = new Map([["a", 1000]]);
    pruneFailureRanks(recency, absentSince, new Set(["a"]), 50_000, TTL);
    assert.equal(absentSince.has("a"), false, "present row clears its absence marker");
    assert.equal(recency.get("a"), 1, "the restored row keeps its old rank");

    // b failed after a, so b (higher rank) stays ahead; a does not jump to the top.
    const ordered = orderFailedByRecency(
      [job("a", "failed"), job("b", "failed")],
      recency,
    );
    assert.deepEqual(
      ordered.map((j) => j.id),
      ["b", "a"],
    );
  });

  it("ignores ids with no failure rank", () => {
    const recency = new Map<string, number>();
    const absentSince = new Map<string, number>();
    pruneFailureRanks(recency, absentSince, new Set(["x"]), 1000, TTL);
    assert.equal(recency.size, 0);
    assert.equal(absentSince.size, 0);
  });
});

// Wiring guard: the feed hook is the only queue listener surface and must
// listen to the two download events, reload on unknown/terminal patches, and
// force a reload on restore so a coalesced stale snapshot cannot resurrect a
// deleted row.
const HOOK = join(import.meta.dirname, "..", "hooks", "useJobFeed.ts");
const hook = readFileSync(HOOK, "utf8");

describe("useJobFeed wiring", () => {
  it("listens only to download://progress and download://restored", () => {
    const events = [...hook.matchAll(/listen(?:<[^>]*>)?\("([^"]+)"/g)].map((m) => m[1]);
    assert.deepEqual(events, ["download://progress", "download://restored"]);
    assert.equal(
      (hook.match(/\.then\(listeners\.track\)/g) ?? []).length,
      events.length,
      "every listener must be tracked by the bag",
    );
  });

  it("reloads on an unknown id and force-reloads on a terminal patch", () => {
    assert.match(
      hook,
      /if \(result\.kind === "unknown"\) \{[\s\S]{0,900}?if \(patch\.status === "failed"\) \{\s*markFailed\(patch\.id, false\);\s*\}[\s\S]{0,80}?scheduleForcedReload\(\);\s*return;/,
      "an unseen row's event must record failed recency without overriding a retained undo-window rank, then schedule the coalesced forced reload",
    );
    const unknownAt = hook.indexOf('if (result.kind === "unknown")');
    const unknownBlock = hook.slice(unknownAt, hook.indexOf("return;", unknownAt));
    assert.doesNotMatch(
      unknownBlock,
      /invalidateInFlightReload/,
      "an unknown tick must not bump the generation: it would keep dropping the reload about to add the row",
    );
    assert.match(
      hook,
      /const invalidateInFlightReload = useCallback\(\(\) => \{[\s\S]{0,120}?requestSeqRef\.current \+= 1;[\s\S]{0,80}?invalidateJobListLoader\(\);/,
      "one helper must bump the generation and drop the loader's coalescing slot",
    );
    assert.match(hook, /const TERMINAL_RELOAD_MS = 200;/);
    assert.match(hook, /const FORCED_RELOAD_MAX_WAIT_MS = 1000;/);
    assert.match(
      hook,
      /const scheduleForcedReload = useCallback\(\(\) => \{[\s\S]{0,900}?if \(now - firstAt < FORCED_RELOAD_MAX_WAIT_MS\) \{\s*clearTimeout\(terminalTimerRef\.current\);\s*\} else \{\s*return;\s*\}\s*\} else \{\s*forcedReloadFirstAtRef\.current = now;\s*\}[\s\S]{0,500}?terminalTimerRef\.current = setTimeout\(\(\) => \{[\s\S]{0,160}?terminalTimerRef\.current = null;[\s\S]{0,80}?forcedReloadFirstAtRef\.current = null;[\s\S]{0,80}?void reload\(\{ force: true \}\);/,
      "the coalescer must debounce bursts with a max-wait cap (recording the window start), and reset both timer refs before firing the forced reload",
    );
    assert.match(
      hook,
      /if \(result\.terminal\) \{[\s\S]{0,900}?invalidateInFlightReload\(\);[\s\S]{0,120}?scheduleForcedReload\(\);/,
      "a terminal patch must drop older in-flight reloads and schedule the coalesced forced reload",
    );
    assert.match(
      hook,
      /return \(\) => \{[\s\S]{0,200}?clearTimeout\(terminalTimerRef\.current\);[\s\S]{0,120}?listeners\.dispose\(\);/,
      "the coalescing timer must be cleared when the feed unmounts",
    );
  });

  it("mutation patches invalidate in-flight reloads and schedule a forced reload", () => {
    assert.match(
      hook,
      /const applyPatch = useCallback\(\(job: DownloadJob\) => \{[\s\S]{0,1200}?invalidateInFlightReload\(\);[\s\S]{0,120}?const next = replaceJob\(jobsRef\.current, job\);[\s\S]{0,200}?scheduleForcedReload\(\);/,
      "a mutation response must win over a pre-mutation in-flight snapshot and be reconciled by the trailing forced reload",
    );
    assert.equal(
      (hook.match(/replaceJob\(jobsRef\.current, job\)/g) ?? []).length,
      1,
      "the mutation patch must still go through replaceJob once",
    );
  });

  it("removeJob drops the row locally and invalidates in-flight reloads", () => {
    assert.match(
      hook,
      /const removeJob = useCallback\(\(id: string\) => \{[\s\S]{0,500}?invalidateInFlightReload\(\);[\s\S]{0,500}?const next = jobsRef\.current\.filter\(\(job\) => job\.id !== id\);[\s\S]{0,120}?setJobs\(next\);/,
      "a deleted row must leave the snapshot immediately and never be resurrected by an in-flight reload",
    );
  });

  it("loads the list on mount", () => {
    assert.match(
      hook,
      /useEffect\(\(\) => \{\s*void reload\(\);\s*\}, \[reload\]\);/,
      "the feed must issue its initial non-forced load on mount",
    );
  });

  it("drops a stale reload response once a newer reload started", () => {
    assert.match(hook, /const seq = \+\+requestSeqRef\.current;/);
    assert.equal(
      (hook.match(/if \(seq !== requestSeqRef\.current\) \{\n\s+return;\n\s+\}/g) ?? []).length,
      2,
      "success and error paths must drop a stale reload response",
    );
    assert.match(
      hook,
      /if \(seq === requestSeqRef\.current\) \{\n\s+setLoading\(false\);\n\s+\}/,
      "a stale response must not settle the loading state of a newer reload",
    );
  });

  it("uses a synchronous snapshot ref so a tick and a mutation merge in order", () => {
    assert.match(hook, /const jobsRef = useRef<DownloadJob\[\]>\(\[\]\);/);
    assert.match(hook, /const result = applyProgressPatch\(jobsRef\.current, patch\);/);
    assert.match(hook, /const next = replaceJob\(jobsRef\.current, job\);/);
  });

  it("forces a reload on restore; the failure rank survives the undo grace window", () => {
    assert.match(hook, /const FAILURE_RECENCY_ABSENCE_TTL_MS = 60_000;/);
    assert.match(
      hook,
      /"download:\/\/restored", \(\) => \{[\s\S]{0,240}?invalidateInFlightReload\(\);[\s\S]{0,120}?scheduleForcedReload\(\);/,
      "a restore drops pre-restore snapshots and coalesces bulk-undo bursts into one trailing forced reload",
    );
    const removeStart = hook.indexOf("const removeJob = useCallback");
    const removeBlock = hook.slice(
      removeStart,
      hook.indexOf("}, [invalidateInFlightReload]);", removeStart),
    );
    assert.ok(removeBlock.length > 0, "removeJob must exist");
    assert.doesNotMatch(
      removeBlock,
      /failureRecencyRef/,
      "removeJob must not drop the failure rank: the absence grace window keeps it for undo",
    );
  });

  it("stores backend raw order (no sortJobs in the feed) and exposes the contract", () => {
    assert.equal(hook.includes("sortJobs("), false, "sorting belongs to the consumer");
    assert.match(
      hook,
      /return \{ jobs, loading, error, reload, applyPatch, removeJob, retry \};/,
    );
  });

  it("re-asserts session failure recency on every reload snapshot", () => {
    assert.match(
      hook,
      /const ordered = orderFailedByRecency\(list, recency\);[\s\S]{0,80}?jobsRef\.current = ordered;[\s\S]{0,80}?setJobs\(ordered\);/,
      "a fresh list_jobs snapshot must go through the recency ordering before it lands",
    );
    assert.match(
      hook,
      /pruneFailureRanks\(\s*recency,\s*failureAbsentSinceRef\.current,\s*failedIds,\s*nowMs,\s*FAILURE_RECENCY_ABSENCE_TTL_MS,\s*\);/,
      "the reload must reconcile failure ranks through the undo grace window helper",
    );
    assert.match(
      hook,
      /const markFailed = useCallback\(\(id: string, refresh = true\) => \{[\s\S]{0,240}?if \(!refresh && failureRecencyRef\.current\.has\(id\)\) \{\s*return;\s*\}/,
      "markFailed(refresh=false) must keep a rank retained for the undo window",
    );
    assert.match(
      hook,
      /if \(\s*result\.terminal &&\s*patch\.status === "failed" &&\s*previous\?\.status !== "failed"\s*\) \{\s*markFailed\(patch\.id\);/,
      "a live transition into failed must record its failure recency",
    );
    assert.match(
      hook,
      /if \(job\.status === "failed" && previous\?\.status !== "failed"\) \{\s*markFailed\(job\.id\);/,
      "a mutation result that lands a row in failed must record its failure recency too",
    );
    assert.match(
      hook,
      /for \(const id of newlyFailedIds\(jobsRef\.current, list\)\.reverse\(\)\) \{\s*markFailed\(id\);\s*\}/,
      "a reload that first observes a failure transition must record its recency too, overriding any stale rank",
    );
    assert.match(
      hook,
      /else if \(job\.status !== "failed"\) \{\s*\/\/ A retried\/resumed row[\s\S]{0,160}?failureRecencyRef\.current\.delete\(job\.id\);\s*failureAbsentSinceRef\.current\.delete\(job\.id\);/,
      "a retried/resumed row must drop its stale failure recency and absence marker",
    );
  });
});
