import assert from "node:assert/strict";
import { describe, it } from "node:test";
import type { DownloadJob, JobStatus } from "../types";
import {
  RECENT_DONE_LIMIT,
  RECENT_FAILED_LIMIT,
  groupQueueTasks,
  partitionQueueTasks,
  showDoneToggle,
} from "./queueGroups.ts";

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
    title: `title-${id}`,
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

function kindAndId(tasks: ReturnType<typeof groupQueueTasks>): string[] {
  return tasks.map((t) => (t.kind === "group" ? `group:${t.batchId}` : t.id));
}

describe("groupQueueTasks", () => {
  it("returns an empty list for an empty input", () => {
    assert.deepEqual(groupQueueTasks([]), []);
  });

  it("keeps a stored title ending in '· P<n>' verbatim", () => {
    const jobs = [
      job("p1", "pending", {
        batch_id: "b",
        title: "某教程 · P12",
        page_index: 1,
      }),
      job("p2", "pending", {
        batch_id: "b",
        title: "某教程 · P12",
        page_index: 2,
      }),
    ];
    const [group] = groupQueueTasks(jobs);
    if (group.kind !== "group") return assert.fail("expected group");
    assert.equal(
      group.title,
      "某教程 · P12",
      "the raw title is stored without a page suffix; stripping would eat real title text",
    );
  });

  it("keeps single jobs ungrouped and groups by batch_id", () => {
    const jobs = [
      job("s1", "running"),
      job("a1", "pending", { batch_id: "b1", title: "合集", page_index: 1 }),
      job("a2", "pending", { batch_id: "b1", title: "合集", page_index: 2 }),
      job("s2", "done"),
    ];
    const tasks = groupQueueTasks(jobs);
    assert.deepEqual(kindAndId(tasks), ["s1", "group:b1", "s2"]);
    const group = tasks[1];
    assert.equal(group.kind, "group");
    if (group.kind === "group") {
      assert.deepEqual(group.jobs.map((j) => j.id), ["a1", "a2"]);
      assert.equal(group.total, 2);
      assert.equal(group.title, "合集");
    }
  });

  it("labels YouTube collection batches without Bilibili wording", () => {
    const jobs = [
      job("v1", "pending", {
        batch_id: "yt1",
        video_id: "dQw4w9WgXcQ",
        title: "视频一",
        platform: "youtube",
      }),
      job("v2", "pending", {
        batch_id: "yt1",
        video_id: "ABCDEFGHIJK",
        title: "视频二",
        platform: "youtube",
      }),
    ];
    const [group] = groupQueueTasks(jobs);
    assert.equal(group.kind, "group");
    if (group.kind === "group") {
      assert.equal(group.title, "批量下载 · 2 项");
    }
  });

  it("groups a space batch under the generic title when videos differ", () => {
    const jobs = [
      job("v1", "pending", { batch_id: "b2", video_id: "BV1", title: "视频一" }),
      job("v2", "pending", { batch_id: "b2", video_id: "BV2", title: "视频二" }),
    ];
    const [group] = groupQueueTasks(jobs);
    assert.equal(group.kind, "group");
    if (group.kind === "group") {
      assert.equal(group.title, "空间批量 · 2 项");
    }
  });

  it("labels favorites and watch-later batches distinctly from space batches", () => {
    const cases = [
      ["batch-favorites-1-1", "收藏夹批量 · 2 项"],
      ["batch-watchlater-1-1", "稍后再看批量 · 2 项"],
      ["batch-space-1-1", "空间批量 · 2 项"],
    ] as const;
    for (const [batchId, expected] of cases) {
      const jobs = [
        job(`${batchId}-a`, "pending", {
          batch_id: batchId,
          video_id: "BV1",
          title: "视频一",
        }),
        job(`${batchId}-b`, "pending", {
          batch_id: batchId,
          video_id: "BV2",
          title: "视频二",
        }),
      ];
      const [group] = groupQueueTasks(jobs);
      assert.equal(group.kind, "group");
      if (group.kind === "group") {
        assert.equal(group.title, expected);
      }
    }
  });

  it("orders tasks by the best child status and keeps input order within a status", () => {
    const jobs = [
      job("d", "done"),
      job("g1a", "done", { batch_id: "g1", page_index: 1 }),
      job("g1b", "running", { batch_id: "g1", page_index: 2 }),
      job("r", "running"),
      job("f", "failed"),
      job("g2", "paused", { batch_id: "g2" }),
    ];
    // g1 ranks with running and sits at the position of its first sorted
    // child relative to the unbatched running row; g2's one child keeps it a
    // plain row at the paused rank.
    assert.deepEqual(kindAndId(groupQueueTasks(jobs)), [
      "group:g1",
      "r",
      "g2",
      "f",
      "d",
    ]);
  });

  it("aggregates mixed child states (mean progress, summed known speed/bytes)", () => {
    const jobs = [
      job("a", "running", {
        batch_id: "b",
        progress: 0.5,
        speed: 1_000_000,
        downloaded_bytes: 100,
        total_bytes: 1000,
      }),
      job("b", "running", {
        batch_id: "b",
        progress: 0.25,
        speed: 3_000_000,
        downloaded_bytes: 50,
        total_bytes: 500,
      }),
      job("c", "pending", { batch_id: "b", progress: 0 }),
      job("d", "done", { batch_id: "b", progress: 1, file_size: 4000 }),
      job("e", "failed", { batch_id: "b", progress: 0.1 }),
    ];
    const [group] = groupQueueTasks(jobs);
    assert.equal(group.kind, "group");
    if (group.kind !== "group") return;
    assert.equal(group.status, "running");
    assert.equal(group.total, 5);
    assert.equal(group.doneCount, 1);
    assert.equal(group.failedCount, 1);
    assert.equal(group.progress, (0.5 + 0.25 + 0 + 1 + 0.1) / 5);
    assert.equal(group.speed, 4_000_000);
    assert.equal(group.downloadedBytes, 150);
    assert.equal(group.totalBytes, 1500);
  });

  it("degrades live-only aggregates to null when no child reports them", () => {
    const jobs = [
      job("a", "pending", { batch_id: "b", progress: 0 }),
      job("b", "done", { batch_id: "b", progress: 1 }),
    ];
    const [group] = groupQueueTasks(jobs);
    assert.equal(group.kind, "group");
    if (group.kind !== "group") return;
    assert.equal(group.speed, null);
    assert.equal(group.downloadedBytes, null);
    assert.equal(group.totalBytes, null);
    assert.equal(Number.isFinite(group.progress), true);
    assert.equal(group.progress, 0.5);
  });

  it("sums only children with a complete byte pair and ignores NaN/zero", () => {
    const jobs = [
      job("a", "running", {
        batch_id: "b",
        speed: Number.NaN,
        downloaded_bytes: 200,
        total_bytes: 800,
      }),
      job("b", "running", {
        batch_id: "b",
        speed: 2_000,
        downloaded_bytes: 10, // no total_bytes: pair incomplete
      }),
      job("c", "running", {
        batch_id: "b",
        downloaded_bytes: Number.NaN,
        total_bytes: 0,
      }),
    ];
    const [group] = groupQueueTasks(jobs);
    if (group.kind !== "group") return assert.fail("expected a group");
    assert.equal(group.speed, 2_000);
    assert.equal(group.downloadedBytes, 200);
    assert.equal(group.totalBytes, 800);
  });

  it("orders multi-P children by page within a status and flags multiPage", () => {
    const jobs = [
      job("p3", "pending", { batch_id: "b", page_index: 3, title: "合集" }),
      job("p1", "pending", { batch_id: "b", page_index: 1, title: "合集" }),
      job("p2", "running", { batch_id: "b", page_index: 2, title: "合集" }),
    ];
    const [group] = groupQueueTasks(jobs);
    assert.equal(group.kind, "group");
    if (group.kind !== "group") return;
    assert.equal(group.multiPage, true);
    assert.deepEqual(
      group.jobs.map((j) => `${j.page_index}:${j.status}`),
      ["2:running", "1:pending", "3:pending"],
    );
  });

  it("marks a space batch as non-multiPage and keeps its status-sorted order", () => {
    const jobs = [
      job("v1", "pending", { batch_id: "s", video_id: "BV1", title: "视频一" }),
      job("v2", "pending", { batch_id: "s", video_id: "BV2", title: "视频二" }),
    ];
    const [group] = groupQueueTasks(jobs);
    if (group.kind !== "group") return assert.fail("expected group");
    assert.equal(group.multiPage, false);
    assert.deepEqual(
      group.jobs.map((j) => j.id),
      ["v1", "v2"],
    );
  });

  it("renders a single-job batch as a plain single row", () => {
    const only = job("only", "pending", {
      batch_id: "s1",
      video_id: "BV1",
      title: "视频一",
    });
    const tasks = groupQueueTasks([only]);
    assert.equal(tasks.length, 1, "a one-item batch must not become a group");
    assert.equal(tasks[0].kind, "single");
    assert.equal(tasks[0].id, "only");
    if (tasks[0].kind === "single") {
      assert.equal(tasks[0].job, only);
      assert.equal(tasks[0].status, "pending");
    }
  });

  it("unwraps single-job batches in every status while keeping real batches grouped", () => {
    const jobs = [
      job("only-active", "running", { batch_id: "b-active" }),
      job("only-failed", "failed", { batch_id: "b-failed" }),
      job("only-done", "done", { batch_id: "b-done" }),
      job("big1", "pending", {
        batch_id: "b-big",
        video_id: "BV1",
        title: "一",
      }),
      job("big2", "pending", {
        batch_id: "b-big",
        video_id: "BV2",
        title: "二",
      }),
    ];
    const tasks = groupQueueTasks(jobs);
    assert.deepEqual(kindAndId(tasks), [
      "only-active",
      "group:b-big",
      "only-failed",
      "only-done",
    ]);
    const part = partitionQueueTasks(tasks);
    assert.deepEqual(
      part.active.map((t) => t.id),
      ["only-active", "batch:b-big"],
    );
    assert.deepEqual(
      part.failed.map((t) => t.id),
      ["only-failed"],
    );
    assert.equal(part.failed[0].kind, "single");
    assert.deepEqual(
      part.doneJobs.map((j) => j.id),
      ["only-done"],
    );
  });

  it("keeps a multi-child batch grouped when some children already ended", () => {
    const jobs = [
      job("done-child", "done", { batch_id: "b", page_index: 1 }),
      job("running-child", "running", { batch_id: "b", page_index: 2 }),
      job("failed-child", "failed", { batch_id: "b", page_index: 3 }),
    ];
    const [group] = groupQueueTasks(jobs);
    assert.equal(group.kind, "group");
    if (group.kind !== "group") {
      return;
    }
    assert.equal(group.total, 3);
    assert.equal(group.doneCount, 1);
    assert.equal(group.failedCount, 1);
    const part = partitionQueueTasks([group]);
    assert.equal(part.active.length, 1);
    assert.deepEqual(
      part.doneJobs.map((j) => j.id),
      ["done-child"],
    );
  });

  it("previews a completed single-job batch once while idle", () => {
    const jobs = [
      job("only", "done", {
        batch_id: "b",
        updated_at: "2026-12-21 13:51:39",
      }),
    ];
    const part = partitionQueueTasks(groupQueueTasks(jobs));
    assert.equal(part.active.length, 0);
    assert.equal(part.failed.length, 0);
    assert.deepEqual(
      part.doneJobs.map((j) => j.id),
      ["only"],
    );
    assert.deepEqual(
      part.recentDone.map((j) => j.id),
      ["only"],
    );
  });

  it("treats a legacy null/absent batch_id as a standalone row", () => {
    const legacy = job("legacy", "done", { batch_id: null });
    const missing = job("missing", "done");
    // The helper always seeds batch_id: null; delete the key so this case
    // really exercises an undefined batch_id (legacy/older wire payloads).
    delete (missing as Partial<typeof missing>).batch_id;
    assert.equal(
      Object.hasOwn(missing, "batch_id"),
      false,
      "the absent case must actually omit the key",
    );
    const tasks = groupQueueTasks([legacy, missing]);
    assert.deepEqual(kindAndId(tasks), ["legacy", "missing"]);
  });
});

describe("partitionQueueTasks", () => {
  it("splits active, capped recent failed, and all done jobs", () => {
    const jobs = [
      job("r", "running"),
      job("pa", "paused"),
      job("f1", "failed"),
      job("f2", "failed"),
      job("f3", "failed"),
      job("f4", "failed"),
      job("d1", "done"),
      job("d2", "done"),
    ];
    const part = partitionQueueTasks(groupQueueTasks(jobs));
    assert.deepEqual(
      part.active.map((t) => t.id),
      ["r", "pa"],
    );
    assert.equal(part.failed.length, RECENT_FAILED_LIMIT);
    assert.deepEqual(
      part.failed.map((t) => t.id),
      ["f1", "f2", "f3"],
    );
    assert.equal(part.failedTotal, 4);
    assert.deepEqual(
      part.doneJobs.map((j) => j.id),
      ["d1", "d2"],
    );
  });

  it("keeps done children of an active group in the done footer", () => {
    const jobs = [
      job("a", "running", { batch_id: "b" }),
      job("b", "done", { batch_id: "b", page_index: 2 }),
      job("c", "done", { batch_id: "b", page_index: 3 }),
    ];
    const part = partitionQueueTasks(groupQueueTasks(jobs));
    assert.equal(part.active.length, 1);
    assert.deepEqual(
      part.doneJobs.map((j) => j.id),
      ["b", "c"],
    );
    assert.equal(part.failedTotal, 0);
  });

  it("puts a batch with only failed/done children in the failed area", () => {
    const jobs = [
      job("a", "failed", { batch_id: "b" }),
      job("b", "done", { batch_id: "b", page_index: 2 }),
    ];
    const part = partitionQueueTasks(groupQueueTasks(jobs));
    assert.equal(part.active.length, 0);
    assert.equal(part.failed.length, 1);
    assert.equal(part.failed[0].kind, "group");
    assert.equal(part.failedTotal, 1);
    assert.deepEqual(
      part.doneJobs.map((j) => j.id),
      ["b"],
    );
    assert.deepEqual(
      part.recentDone.map((j) => j.id),
      ["b"],
    );
  });

  it("keeps paused rows active when a peer fails", () => {
    const jobs = [
      job("r", "failed"),
      job("pa", "paused"),
      job("f-old", "failed"),
    ];
    const part = partitionQueueTasks(groupQueueTasks(jobs));
    assert.deepEqual(
      part.active.map((t) => t.id),
      ["pa"],
    );
    assert.deepEqual(
      part.failed.map((t) => t.id),
      ["r", "f-old"],
    );
  });

  it("collects done jobs even when failures exist and nothing is active", () => {
    const jobs = [
      job("f1", "failed"),
      job("d1", "done"),
      job("d2", "done"),
    ];
    const part = partitionQueueTasks(groupQueueTasks(jobs));
    assert.equal(part.active.length, 0);
    assert.equal(part.failedTotal, 1);
    assert.deepEqual(
      part.doneJobs.map((j) => j.id),
      ["d1", "d2"],
    );
    assert.deepEqual(
      part.recentDone.map((j) => j.id),
      ["d1", "d2"],
    );
  });

  it("previews the head of doneJobs while idle, capped at RECENT_DONE_LIMIT", () => {
    const jobs = Array.from({ length: RECENT_DONE_LIMIT + 2 }, (_, i) =>
      job(`d${i}`, "done"),
    );
    const part = partitionQueueTasks(groupQueueTasks(jobs));
    assert.equal(part.active.length, 0);
    assert.equal(part.recentDone.length, RECENT_DONE_LIMIT);
    assert.deepEqual(
      part.recentDone.map((j) => j.id),
      part.doneJobs.slice(0, RECENT_DONE_LIMIT).map((j) => j.id),
    );
    assert.deepEqual(
      part.recentDone.map((j) => j.id),
      jobs.slice(0, RECENT_DONE_LIMIT).map((j) => j.id),
    );
  });

  it("previews a fully done multi-P batch in page order while idle", () => {
    const jobs = [
      job("p3", "done", { batch_id: "b", page_index: 3 }),
      job("p1", "done", { batch_id: "b", page_index: 1 }),
      job("p2", "done", { batch_id: "b", page_index: 2 }),
    ];
    const part = partitionQueueTasks(groupQueueTasks(jobs));
    assert.equal(part.active.length, 0);
    assert.deepEqual(
      part.recentDone.map((j) => j.id),
      ["p1", "p2", "p3"],
    );
  });

  it("hides the done preview while any task is active", () => {
    const jobs = [
      job("r", "running"),
      job("pa", "paused"),
      job("d1", "done"),
      job("d2", "done"),
    ];
    const part = partitionQueueTasks(groupQueueTasks(jobs));
    assert.equal(part.active.length, 2);
    assert.deepEqual(
      part.doneJobs.map((j) => j.id),
      ["d1", "d2"],
    );
    assert.deepEqual(part.recentDone, []);
  });

  it("orders doneJobs and the preview by completion time, newest first", () => {
    const jobs = [
      job("d-old", "done", { updated_at: "2026-12-16 10:00:00" }),
      job("d-new", "done", { updated_at: "2026-12-21 13:51:39" }),
      job("d-mid", "done", { updated_at: "2026-12-17 12:00:00" }),
      job("d-undated", "done"),
    ];
    const part = partitionQueueTasks(groupQueueTasks(jobs));
    assert.deepEqual(
      part.doneJobs.map((j) => j.id),
      ["d-new", "d-mid", "d-old", "d-undated"],
    );
    assert.deepEqual(
      part.recentDone.map((j) => j.id),
      ["d-new", "d-mid", "d-old", "d-undated"],
    );
  });

  it("orders multi-P done children by completion time, not page order", () => {
    const jobs = [
      job("p1", "done", {
        batch_id: "b",
        page_index: 1,
        updated_at: "2026-12-21 13:00:00",
      }),
      job("p2", "done", {
        batch_id: "b",
        page_index: 2,
        updated_at: "2026-12-21 13:02:00",
      }),
      job("p3", "done", {
        batch_id: "b",
        page_index: 3,
        updated_at: "2026-12-21 13:01:00",
      }),
    ];
    const part = partitionQueueTasks(groupQueueTasks(jobs));
    assert.deepEqual(
      part.recentDone.map((j) => j.id),
      ["p2", "p3", "p1"],
    );
  });

  it("puts the idle preview first only when the newest completion is newer", () => {
    const doneNewer = partitionQueueTasks(
      groupQueueTasks([
        job("f1", "failed", { updated_at: "2026-12-15 11:04:04" }),
        job("d1", "done", { updated_at: "2026-12-21 13:51:39" }),
      ]),
    );
    assert.equal(doneNewer.recentDoneFirst, true);
    assert.deepEqual(
      doneNewer.recentDone.map((j) => j.id),
      ["d1"],
    );
    const failNewer = partitionQueueTasks(
      groupQueueTasks([
        job("f1", "failed", { updated_at: "2026-12-21 13:51:40" }),
        job("d1", "done", { updated_at: "2026-12-21 13:51:39" }),
      ]),
    );
    assert.equal(failNewer.recentDoneFirst, false);
    const tied = partitionQueueTasks(
      groupQueueTasks([
        job("f1", "failed", { updated_at: "2026-12-21 13:51:39" }),
        job("d1", "done", { updated_at: "2026-12-21 13:51:39" }),
      ]),
    );
    assert.equal(tied.recentDoneFirst, false, "a tie keeps failures on top");
  });

  it("stays failure-first when either side has no timestamp", () => {
    const undatedDone = partitionQueueTasks(
      groupQueueTasks([
        job("f1", "failed", { updated_at: "2026-12-15 11:04:04" }),
        job("d1", "done"),
      ]),
    );
    assert.equal(undatedDone.recentDoneFirst, false);
    const undatedFailed = partitionQueueTasks(
      groupQueueTasks([
        job("f1", "failed"),
        job("d1", "done", { updated_at: "2026-12-21 13:51:39" }),
      ]),
    );
    assert.equal(undatedFailed.recentDoneFirst, false);
  });

  it("compares the newest failure across every failed row, not just the capped slice", () => {
    const jobs = [
      job("f1", "failed", { updated_at: "2026-12-10 00:00:00" }),
      job("f2", "failed", { updated_at: "2026-12-10 00:00:00" }),
      job("f3", "failed", { updated_at: "2026-12-10 00:00:00" }),
      job("f4", "failed", { updated_at: "2026-12-22 00:00:00" }),
      job("d1", "done", { updated_at: "2026-12-21 13:51:39" }),
    ];
    const part = partitionQueueTasks(groupQueueTasks(jobs));
    assert.equal(part.failed.length, RECENT_FAILED_LIMIT);
    assert.deepEqual(
      part.failed.map((t) => t.id),
      ["f4", "f1", "f2"],
      "the newest failure must survive the slice at the top of 最近失败",
    );
    assert.equal(part.recentDoneFirst, false);
  });

  it("orders 最近失败 by actual failure time, not backend creation order", () => {
    // Restart snapshot: B was created later (list_jobs order is created_at
    // DESC) but A failed an hour after B.
    const jobs = [
      job("f-b", "failed", { updated_at: "2026-12-21 10:02:00" }),
      job("f-a", "failed", { updated_at: "2026-12-21 11:00:00" }),
      job("f-undated", "failed"),
    ];
    const part = partitionQueueTasks(groupQueueTasks(jobs));
    assert.deepEqual(
      part.failed.map((t) => t.id),
      ["f-a", "f-b", "f-undated"],
      "timestamped failures sort newest first; undated rows keep their order after them",
    );
  });

  it("orders failed batches by their newest failed child's failure time", () => {
    const jobs = [
      // b1 failed earlier but its done sibling finished later: the batch's
      // failure time is its failed child's, not its latest write.
      job("b1-fail", "failed", {
        batch_id: "b1",
        updated_at: "2026-12-21 09:00:00",
      }),
      job("b1-done", "done", {
        batch_id: "b1",
        updated_at: "2026-12-21 12:00:00",
      }),
      job("b2-fail", "failed", {
        batch_id: "b2",
        updated_at: "2026-12-21 11:00:00",
      }),
      job("b2-done", "done", {
        batch_id: "b2",
        updated_at: "2026-12-21 08:00:00",
      }),
    ];
    const part = partitionQueueTasks(groupQueueTasks(jobs));
    assert.deepEqual(
      part.failed.map((t) => (t.kind === "group" ? t.batchId : t.id)),
      ["b2", "b1"],
    );
  });

  it("decides the idle flip from the failures the 最近失败 section shows", () => {
    // The only failure newer than the completion belongs to an active batch:
    // its failed child is not in 最近失败, so the visible failure head is
    // older than the completion and the preview stays above the failed section.
    const jobs = [
      job("g-run", "running", {
        batch_id: "b",
        updated_at: "2026-12-21 12:00:00",
      }),
      job("g-fail", "failed", {
        batch_id: "b",
        updated_at: "2026-12-21 12:30:00",
      }),
      job("f", "failed", { updated_at: "2026-12-21 09:00:00" }),
      job("d", "done", { updated_at: "2026-12-21 10:00:00" }),
    ];
    const part = partitionQueueTasks(groupQueueTasks(jobs));
    assert.equal(part.active.length, 1);
    assert.deepEqual(
      part.failed.map((t) => t.id),
      ["f"],
    );
    assert.equal(part.recentDoneFirst, true);
  });

  it("flips from the sorted failure head when an older-created row failed latest", () => {
    // The backend list is created_at DESC, so the early-created row that
    // failed at 11:00 sorts to the visible head above the completion at 10:30.
    const jobs = [
      job("f-created-late", "failed", {
        updated_at: "2026-12-21 09:00:00",
      }),
      job("f-created-early", "failed", {
        updated_at: "2026-12-21 11:00:00",
      }),
      job("f-old-1", "failed", { updated_at: "2026-12-20 08:00:00" }),
      job("f-old-2", "failed", { updated_at: "2026-12-20 09:00:00" }),
      job("d", "done", { updated_at: "2026-12-21 10:30:00" }),
    ];
    const part = partitionQueueTasks(groupQueueTasks(jobs));
    assert.deepEqual(
      part.failed.map((t) => t.id),
      ["f-created-early", "f-created-late", "f-old-2"],
    );
    assert.equal(
      part.recentDoneFirst,
      false,
      "the visible newest failure is newer than the completion",
    );
  });

  it("orders sub-second stamps by milliseconds and treats second-precision stamps as their second's start", () => {
    const doneLaterSameSecond = partitionQueueTasks(
      groupQueueTasks([
        job("f1", "failed", { updated_at: "2026-12-21 13:51:39.100" }),
        job("d1", "done", { updated_at: "2026-12-21 13:51:39.900" }),
      ]),
    );
    assert.equal(doneLaterSameSecond.recentDoneFirst, true);
    const failedLaterSameSecond = partitionQueueTasks(
      groupQueueTasks([
        job("f1", "failed", { updated_at: "2026-12-21 13:51:39.900" }),
        job("d1", "done", { updated_at: "2026-12-21 13:51:39.100" }),
      ]),
    );
    assert.equal(failedLaterSameSecond.recentDoneFirst, false);
    const legacySecondVsMillisecond = partitionQueueTasks(
      groupQueueTasks([
        job("f1", "failed", { updated_at: "2026-12-21 13:51:39" }),
        job("d1", "done", { updated_at: "2026-12-21 13:51:39.050" }),
      ]),
    );
    assert.equal(
      legacySecondVsMillisecond.recentDoneFirst,
      true,
      "a legacy second-precision stamp sorts as the start of its second",
    );
  });
});

describe("showDoneToggle", () => {
  function part(activeCount: number, doneCount: number) {
    return partitionQueueTasks(
      groupQueueTasks([
        ...Array.from({ length: activeCount }, (_, i) =>
          job(`r${i}`, "running"),
        ),
        ...Array.from({ length: doneCount }, (_, i) => job(`d${i}`, "done")),
      ]),
    );
  }

  it("hides the toggle only while the idle preview lists every done row", () => {
    assert.equal(showDoneToggle(false, part(0, 0)), false);
    assert.equal(showDoneToggle(false, part(0, 8)), false);
    assert.equal(showDoneToggle(false, part(0, 9)), true);
    assert.equal(showDoneToggle(false, part(1, 2)), true);
  });

  it("keeps the toggle while expanded so the list can fold back", () => {
    assert.equal(showDoneToggle(true, part(0, 2)), true);
    assert.equal(showDoneToggle(true, part(0, 8)), true);
  });
});
