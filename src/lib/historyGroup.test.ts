import test from "node:test";
import assert from "node:assert/strict";
import {
  formatHistoryTime,
  groupHistoryByDate,
  summarizeHistoryBatch,
} from "./historyGroup.ts";
import type { DownloadJob } from "../types.ts";

// Local wall-clock anchor: noon on 2026-12-24 (a Thursday). Stamps are
// derived per timezone so the local-day buckets hold wherever CI runs.
const NOW = new Date(2026, 11, 24, 12, 0, 0);

/** UTC "YYYY-MM-DD HH:MM:SS" for a local wall-clock time. */
function stampAt(
  month: number,
  day: number,
  hour: number,
  minute = 0,
  year = 2026,
): string {
  return new Date(year, month - 1, day, hour, minute)
    .toISOString()
    .slice(0, 19)
    .replace("T", " ");
}

function job(
  id: string,
  createdAt: string | null,
  partial: Partial<DownloadJob> = {},
): DownloadJob {
  return {
    id,
    url: "u",
    video_id: "v",
    page_index: 1,
    format_id: "f",
    title: id,
    uploader: "",
    output_template: "t",
    status: "done",
    progress: 1,
    created_at: createdAt,
    batch_id: null,
    platform: "bilibili",
    ...partial,
  };
}

test("sections use day labels for the last week, months beyond, and unknown for null dates", () => {
  const jobs = [
    job("today", stampAt(12, 24, 10)),
    job("yesterday", stampAt(12, 23, 22)),
    job("d2", stampAt(12, 22, 9)),
    job("d5", stampAt(12, 19, 16)),
    job("monthA", stampAt(12, 14, 8)),
    job("monthB", stampAt(10, 25, 8)),
    job("unknown", null),
  ];
  const sections = groupHistoryByDate(jobs, { now: NOW });
  assert.deepEqual(
    sections.map((s) => s.label),
    [
      "今天 · 12月24日",
      "昨天 · 12月23日",
      "12月22日 周二",
      "12月19日 周六",
      "2026年12月",
      "2026年10月",
      "时间未知",
    ],
  );
  const sectionOf = (id: string) =>
    sections.find((s) => s.entities.some((e) => e.kind === "job" && e.job.id === id));
  assert.equal(sectionOf("today")?.label, "今天 · 12月24日");
  assert.equal(sectionOf("d2")?.label, "12月22日 周二");
  assert.equal(sectionOf("monthB")?.label, "2026年10月");
});

test("sections and entities sort newest first regardless of input order", () => {
  const jobs = [
    job("old", stampAt(7, 10, 10)),
    job("mid", stampAt(8, 12, 10)),
    job("late", stampAt(8, 20, 10)),
    job("todayEarly", stampAt(12, 24, 8)),
    job("todayLate", stampAt(12, 24, 11)),
  ];
  const sections = groupHistoryByDate(jobs, { now: NOW });
  assert.deepEqual(
    sections.map((s) => s.label),
    ["今天 · 12月24日", "2026年8月", "2026年7月"],
  );
  assert.deepEqual(
    sections[0].entities.map((e) => (e.kind === "job" ? e.job.id : e.batchId)),
    ["todayLate", "todayEarly"],
  );
  assert.deepEqual(
    sections[1].entities.map((e) => (e.kind === "job" ? e.job.id : e.batchId)),
    ["late", "mid"],
  );
});

test("same batch_id rows collapse into one batch entity with page-ordered children", () => {
  const jobs = [
    job("b1-p3", stampAt(12, 24, 10), {
      batch_id: "b1",
      page_index: 3,
      title: "Batch",
      file_size: 300,
    }),
    job("b1-p1", stampAt(12, 24, 10), {
      batch_id: "b1",
      page_index: 1,
      title: "Batch",
      file_size: 100,
    }),
    job("b1-p2", stampAt(12, 24, 10), {
      batch_id: "b1",
      page_index: 2,
      title: "Batch",
      status: "failed",
    }),
    job("single", stampAt(12, 24, 9)),
  ];
  const sections = groupHistoryByDate(jobs, { now: NOW });
  assert.equal(sections.length, 1);
  const [first, second] = sections[0].entities;
  assert.equal(first.kind, "batch");
  assert.equal(second.kind, "job");
  if (first.kind !== "batch") {
    return;
  }
  assert.equal(first.batchId, "b1");
  assert.deepEqual(
    first.visible.map((j) => j.page_index),
    [1, 2, 3],
  );
  assert.equal(first.summary.total, 3);
  assert.equal(first.summary.done, 2);
  assert.equal(first.summary.failed, 1);
  assert.equal(first.summary.size, 400);
  assert.equal(first.summary.first.page_index, 1);
  assert.equal(sections[0].count, 4);
  assert.equal(sections[0].size, 400);
});

test("batch aggregates read allJobs while visible children follow the filtered window", () => {
  const all = [
    job("b2-p1", stampAt(12, 24, 10), { batch_id: "b2", page_index: 1, file_size: 100 }),
    job("b2-p2", stampAt(12, 24, 10), { batch_id: "b2", page_index: 2, file_size: 100 }),
    job("b2-p3", stampAt(12, 24, 10), { batch_id: "b2", page_index: 3, status: "failed" }),
  ];
  // The failed-filtered window only contains P3.
  const sections = groupHistoryByDate([all[2]], { now: NOW, allJobs: all });
  const entity = sections[0].entities[0];
  assert.equal(entity.kind, "batch");
  if (entity.kind !== "batch") {
    return;
  }
  assert.deepEqual(
    entity.visible.map((j) => j.id),
    ["b2-p3"],
  );
  assert.equal(entity.summary.total, 3);
  assert.equal(entity.summary.done, 2);
  assert.equal(entity.summary.failed, 1);
  assert.equal(entity.summary.size, 200);
});

test("a batch whose rows span two days renders once under its newest row", () => {
  const jobs = [
    job("b-p1", stampAt(12, 23, 23, 50), { batch_id: "b", page_index: 1 }),
    job("b-p2", stampAt(12, 24, 0, 10), { batch_id: "b", page_index: 2 }),
  ];
  const sections = groupHistoryByDate(jobs, { now: NOW });
  assert.deepEqual(
    sections.map((s) => s.label),
    ["今天 · 12月24日"],
  );
  assert.equal(sections[0].entities.length, 1);
  assert.equal(sections[0].count, 2);
  const entity = sections[0].entities[0];
  assert.equal(entity.kind, "batch");
  if (entity.kind !== "batch") {
    return;
  }
  assert.deepEqual(
    entity.visible.map((j) => j.id),
    ["b-p1", "b-p2"],
  );
  assert.equal(entity.summary.total, 2);
});

test("summarizeHistoryBatch excludes paused rows and counts active ones", () => {
  const kids = [
    job("p1", stampAt(12, 24, 10), {
      batch_id: "b",
      page_index: 1,
      status: "paused",
    }),
    job("p2", stampAt(12, 24, 10), {
      batch_id: "b",
      page_index: 2,
      status: "running",
      file_size: 50,
    }),
    job("p3", stampAt(12, 24, 11), {
      batch_id: "b",
      page_index: 3,
      status: "done",
      file_size: 70,
    }),
  ];
  const summary = summarizeHistoryBatch(kids);
  assert.ok(summary);
  assert.equal(summary.total, 2);
  assert.equal(summary.done, 1);
  assert.equal(summary.failed, 0);
  assert.equal(summary.active, 1);
  assert.equal(summary.size, 120);
  assert.equal(summary.first.id, "p2");
  assert.equal(summary.latest.id, "p3");
});

test("summarizeHistoryBatch returns null when every row is paused", () => {
  assert.equal(
    summarizeHistoryBatch([
      job("p1", stampAt(12, 24, 10), { batch_id: "b", status: "paused" }),
    ]),
    null,
  );
  assert.equal(summarizeHistoryBatch([]), null);
});

test("formatHistoryTime shows HH:MM for today/yesterday, MM-DD HH:MM older, — when missing", () => {
  assert.equal(formatHistoryTime(job("a", stampAt(12, 24, 9, 5)), NOW), "09:05");
  assert.equal(formatHistoryTime(job("b", stampAt(12, 23, 22, 18)), NOW), "22:18");
  assert.equal(
    formatHistoryTime(job("c", stampAt(11, 28, 20, 15)), NOW),
    "11-28 20:15",
  );
  assert.equal(formatHistoryTime(job("d", null), NOW), "—");
});

test("empty input yields no sections", () => {
  assert.deepEqual(groupHistoryByDate([], { now: NOW }), []);
});
