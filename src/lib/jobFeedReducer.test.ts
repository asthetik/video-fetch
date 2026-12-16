import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { describe, it } from "node:test";
import type { DownloadJob, JobStatus } from "../types";
import {
  applyProgressPatch,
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

// Wiring guard: the feed hook is the only queue listener surface and must
// listen to the two download events, reload on unknown/terminal patches, and
// force a reload on restore so a coalesced stale snapshot cannot resurrect a
// deleted row.
const HOOK = join(import.meta.dirname, "..", "hooks", "useJobFeed.ts");
const hook = readFileSync(HOOK, "utf8");

describe("useJobFeed wiring", () => {
  it("listens only to download://progress and download://restored", () => {
    const events = [...hook.matchAll(/listen<[^>]*>\("([^"]+)"/g)].map((m) => m[1]);
    assert.deepEqual(events, ["download://progress", "download://restored"]);
  });

  it("reloads on an unknown id and force-reloads on a terminal patch", () => {
    assert.match(hook, /if \(result\.kind === "unknown"\) \{[\s\S]{0,200}?void reload\(\);/);
    assert.match(
      hook,
      /if \(result\.terminal\) \{[\s\S]{0,1000}?requestSeqRef\.current \+= 1;[\s\S]{0,160}?invalidateJobListLoader\(\);[\s\S]{0,400}?if \(terminalTimerRef\.current === null\) \{[\s\S]{0,120}?terminalTimerRef\.current = setTimeout\(\(\) => \{[\s\S]{0,200}?void reload\(\{ force: true \}\);/,
      "a terminal patch must invalidate older in-flight reloads and the loader slot, then force-reload through one guarded coalescing timer",
    );
    assert.match(
      hook,
      /return \(\) => \{[\s\S]{0,200}?clearTimeout\(terminalTimerRef\.current\);[\s\S]{0,120}?listeners\.dispose\(\);/,
      "the coalescing timer must be cleared when the feed unmounts",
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

  it("forces a reload on restore", () => {
    assert.match(
      hook,
      /"download:\/\/restored", \(\) => \{[\s\S]{0,160}?void reload\(\{ force: true \}\);/,
    );
  });

  it("stores backend raw order (no sortJobs in the feed) and exposes the contract", () => {
    assert.equal(hook.includes("sortJobs("), false, "sorting belongs to the consumer");
    assert.match(hook, /return \{ jobs, loading, error, reload, applyPatch, retry \};/);
  });
});
