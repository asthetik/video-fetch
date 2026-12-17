import assert from "node:assert/strict";
import { describe, it } from "node:test";
import type { DownloadJob, JobStatus } from "../types";
import { filterJobsByPlatform, isActiveStatus, sortJobs } from "./queueJobs.ts";

function job(
  id: string,
  status: JobStatus,
  page_index = 1,
): DownloadJob {
  return {
    id,
    url: "https://example.com",
    video_id: "BV1",
    page_index,
    format_id: "80",
    title: id,
    uploader: "",
    output_template: "%(title)s.%(ext)s",
    status,
    progress: status === "done" ? 1 : 0,
    error: status === "failed" ? "用户取消下载" : null,
    output_path: null,
    batch_id: null,
    platform: "bilibili",
  };
}

describe("sortJobs", () => {
  it("orders running before pending before failed before done", () => {
    const input = [
      job("d", "done"),
      job("f", "failed"),
      job("p", "pending"),
      job("r", "running"),
    ];
    assert.deepEqual(
      sortJobs(input).map((j) => j.id),
      ["r", "p", "f", "d"],
    );
  });

  it("is stable within a status", () => {
    const input = [
      job("f1", "failed"),
      job("f2", "failed"),
      job("r1", "running"),
      job("r2", "running"),
    ];
    assert.deepEqual(
      sortJobs(input).map((j) => j.id),
      ["r1", "r2", "f1", "f2"],
    );
  });
});

describe("filterJobsByPlatform", () => {
  it("keeps only the displayed source and leaves all jobs when unscoped", () => {
    const jobs = [
      job("b1", "pending"),
      { ...job("y1", "running"), platform: "youtube" },
      { ...job("y2", "done"), platform: "youtube" },
    ];
    assert.deepEqual(
      filterJobsByPlatform(jobs, "youtube").map((j) => j.id),
      ["y1", "y2"],
    );
    assert.deepEqual(
      filterJobsByPlatform(jobs, "bilibili").map((j) => j.id),
      ["b1"],
    );
    assert.deepEqual(
      filterJobsByPlatform(jobs, undefined).map((j) => j.id),
      ["b1", "y1", "y2"],
    );
    assert.deepEqual(
      filterJobsByPlatform(jobs, null).map((j) => j.id),
      ["b1", "y1", "y2"],
    );
    assert.deepEqual(
      filterJobsByPlatform(jobs, " youtube ").map((j) => j.id),
      ["y1", "y2"],
    );
    assert.deepEqual(
      filterJobsByPlatform(jobs, "   ").map((j) => j.id),
      ["b1", "y1", "y2"],
    );
  });
});

describe("paused jobs", () => {
  it("sorts paused after pending and before failed", () => {
    const input = [
      job("f", "failed"),
      job("pa", "paused"),
      job("r", "running"),
      job("p", "pending"),
      job("d", "done"),
    ];
    assert.deepEqual(
      sortJobs(input).map((j) => j.id),
      ["r", "p", "pa", "f", "d"],
    );
  });

  it("counts paused as active (resumable)", () => {
    assert.equal(isActiveStatus("paused"), true);
    for (const status of ["pending", "running"] as JobStatus[]) {
      assert.equal(isActiveStatus(status), true);
    }
    for (const status of ["failed", "done"] as JobStatus[]) {
      assert.equal(isActiveStatus(status), false);
    }
  });
});

// The queue-level ordering/failed-pinning/partition behavior previously
// tested here through upsertJob/partitionQueueJobs now lives in
// queueGroups.test.ts (grouping + partition) and jobFeedReducer.test.ts
// (raw-order merge + newly-failed-first placement).
