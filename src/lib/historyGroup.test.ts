import test from "node:test";
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import {
  formatHistoryTime,
  groupHistoryByDate,
  historyBatchIsMultiPage,
  historyBatchTitle,
  historyJobLabel,
  historyJobShowsPage,
  latestHistoryJob,
  multiPageBatchIds,
  planHiddenBatchFocus,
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

test("a row stamped ahead of the local clock keeps its plain date instead of a second 今天", () => {
  // created_at can outrun the viewer's clock (clock set back, a database
  // copied from a fast machine); it still sorts first but must not claim
  // to be today.
  const clockSkewed = [
    job("now", stampAt(12, 24, 10)),
    job("ahead", stampAt(12, 25, 9)),
  ];
  const sections = groupHistoryByDate(clockSkewed, { now: NOW });
  assert.deepEqual(
    sections.map((s) => s.label),
    ["12月25日 周五", "今天 · 12月24日"],
  );
  assert.deepEqual(
    sections[0].entities.map((e) => (e.kind === "job" ? e.job.id : e.batchId)),
    ["ahead"],
  );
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

test("a filtered batch anchors under its visible row, not a hidden newer sibling", () => {
  const newerDone = job("b-p2", stampAt(12, 24, 9), {
    batch_id: "b",
    page_index: 2,
    status: "done",
  });
  const olderFailed = job("b-p1", stampAt(12, 23, 9), {
    batch_id: "b",
    page_index: 1,
    status: "failed",
  });
  const sections = groupHistoryByDate([olderFailed], {
    now: NOW,
    allJobs: [newerDone, olderFailed],
  });
  assert.deepEqual(
    sections.map((s) => s.label),
    ["昨天 · 12月23日"],
  );
  const entity = sections[0].entities[0];
  assert.equal(entity.kind, "batch");
  if (entity.kind !== "batch") {
    return;
  }
  // Aggregates describe the whole batch, while the displayed time follows
  // the windowed child the section actually shows.
  assert.equal(entity.summary.total, 2);
  assert.equal(latestHistoryJob(entity.visible)?.id, "b-p1");
});

test("multi-P batches share one video_id, show the video title, and order children by page", () => {
  const jobs = [
    job("p2", stampAt(12, 24, 10), { batch_id: "b", page_index: 2, title: "Same" }),
    job("p1", stampAt(12, 24, 10), { batch_id: "b", page_index: 1, title: "Same" }),
  ];
  const sections = groupHistoryByDate(jobs, { now: NOW });
  const entity = sections[0].entities[0];
  assert.equal(entity.kind, "batch");
  if (entity.kind !== "batch") {
    return;
  }
  assert.equal(entity.multiPage, true);
  assert.equal(entity.title, "Same");
  assert.deepEqual(
    entity.jobs.map((j) => j.id),
    ["p1", "p2"],
  );
  assert.deepEqual(
    entity.visible.map((j) => j.id),
    ["p1", "p2"],
  );
});

test("collection batches label their source and keep children newest first", () => {
  const jobs = [
    job("c1", stampAt(12, 24, 9), {
      batch_id: "batch-favorites-1",
      video_id: "BV1",
      title: "第一",
      uploader: "A",
    }),
    job("c2", stampAt(12, 24, 10), {
      batch_id: "batch-favorites-1",
      video_id: "BV2",
      title: "第二",
      uploader: "B",
    }),
  ];
  const sections = groupHistoryByDate(jobs, { now: NOW });
  const entity = sections[0].entities[0];
  assert.equal(entity.kind, "batch");
  if (entity.kind !== "batch") {
    return;
  }
  assert.equal(entity.multiPage, false);
  assert.equal(entity.title, "收藏夹批量 · 2 项");
  assert.deepEqual(
    entity.visible.map((j) => j.id),
    ["c2", "c1"],
  );
  assert.deepEqual(
    entity.jobs.map((j) => j.id),
    ["c2", "c1"],
  );
});

test("a multi-P batch keeps its video identity when one page survives", () => {
  const onlyFirst = [
    job("p1", stampAt(12, 24, 9), {
      batch_id: "batch-123",
      page_index: 1,
      video_id: "BV1",
      title: "同一视频",
    }),
  ];
  const onlyLater = [
    job("p3", stampAt(12, 24, 9), {
      batch_id: "batch-123",
      page_index: 3,
      video_id: "BV1",
      title: "同一视频",
    }),
  ];
  assert.equal(historyBatchIsMultiPage(onlyFirst), true);
  assert.equal(historyBatchIsMultiPage(onlyLater), true);
  assert.equal(historyBatchTitle(onlyLater, "batch-123"), "同一视频");
  // A one-row batch renders as that plain row (the queue's one-item rule);
  // the page badge carries the multi-P identity.
  const sections = groupHistoryByDate(onlyLater, { now: NOW });
  const entity = sections[0].entities[0];
  assert.equal(entity.kind, "job");
  if (entity.kind !== "job") {
    return;
  }
  assert.equal(entity.job.id, "p3");
  assert.equal(historyJobLabel(entity.job, multiPageBatchIds(onlyLater)), "同一视频 · P3");
});

test("a one-row batch renders as a plain job row, like the queue's one-item rule", () => {
  // A collection pick whose other items were skipped keeps its batch_id on
  // the lone stored row; a batch header would hide the row's only actions
  // behind an expand click.
  const lone = [
    job("s1", stampAt(12, 24, 9), {
      batch_id: "batch-space-1",
      video_id: "BV1",
      title: "甲",
    }),
  ];
  const sections = groupHistoryByDate(lone, { now: NOW });
  assert.deepEqual(
    sections[0].entities.map((e) => (e.kind === "job" ? e.job.id : e.batchId)),
    ["s1"],
  );
  assert.equal(sections[0].entities[0].kind, "job");
  assert.equal(sections[0].count, 1);
  // Two rows of the batch still collapse into one batch entity.
  const pair = [
    lone[0],
    job("s2", stampAt(12, 24, 10), {
      batch_id: "batch-space-1",
      video_id: "BV2",
      title: "乙",
    }),
  ];
  assert.equal(groupHistoryByDate(pair, { now: NOW })[0].entities[0].kind, "batch");
  // A paused sibling keeps the lone visible page batch-shaped: allJobs
  // classifies from every row, so the batch still has two kids.
  const pausedSibling = [
    lone[0],
    job("s2p", stampAt(12, 24, 10), {
      batch_id: "batch-space-1",
      video_id: "BV2",
      title: "乙",
      status: "paused",
    }),
  ];
  assert.equal(
    groupHistoryByDate([lone[0]], { now: NOW, allJobs: pausedSibling })[0].entities[0].kind,
    "batch",
  );
});

test("a collection listing the same video twice stays a collection", () => {
  const yt = [
    job("y1", stampAt(12, 24, 9), {
      batch_id: "batch-x",
      video_id: "YT1",
      title: "重复",
      platform: "youtube",
    }),
    job("y2", stampAt(12, 24, 10), {
      batch_id: "batch-x",
      video_id: "YT1",
      title: "重复",
      platform: "youtube",
    }),
  ];
  assert.equal(historyBatchIsMultiPage(yt), false);
  assert.equal(historyBatchTitle(yt, "batch-x"), "批量下载 · 2 项");
  const fav = [
    job("f1", stampAt(12, 24, 9), {
      batch_id: "batch-favorites-1",
      video_id: "BV1",
      title: "重复",
    }),
    job("f2", stampAt(12, 24, 10), {
      batch_id: "batch-favorites-1",
      video_id: "BV1",
      title: "重复",
    }),
  ];
  assert.equal(historyBatchIsMultiPage(fav), false);
  assert.equal(historyBatchTitle(fav, "batch-favorites-1"), "收藏夹批量 · 2 项");
});

test("historyBatchTitle covers each collection source prefix", () => {
  const yt = [
    job("y1", stampAt(12, 24, 9), { batch_id: "batch-x", video_id: "YT1", platform: "youtube" }),
    job("y2", stampAt(12, 24, 10), { batch_id: "batch-x", video_id: "YT2", platform: "youtube" }),
  ];
  assert.equal(historyBatchTitle(yt, "batch-x"), "批量下载 · 2 项");
  const bili = [
    job("b1", stampAt(12, 24, 9), { batch_id: "batch-space-1", video_id: "BV1" }),
    job("b2", stampAt(12, 24, 10), { batch_id: "batch-space-1", video_id: "BV2" }),
  ];
  assert.equal(historyBatchTitle(bili, "batch-space-1"), "空间批量 · 2 项");
  const watchLater = [
    job("w1", stampAt(12, 24, 9), { batch_id: "batch-watchlater-1", video_id: "BV1" }),
    job("w2", stampAt(12, 24, 10), { batch_id: "batch-watchlater-1", video_id: "BV2" }),
  ];
  assert.equal(
    historyBatchTitle(watchLater, "batch-watchlater-1"),
    "稍后再看批量 · 2 项",
  );
  // The title rule still names a one-row collection by source and count
  // (history renders that row plain, see the one-row batch test); a single
  // item is not multi-P.
  const single = [job("s1", stampAt(12, 24, 9), { batch_id: "batch-space-1", video_id: "BV1" })];
  assert.equal(historyBatchIsMultiPage(single), false);
  assert.equal(historyBatchTitle(single, "batch-space-1"), "空间批量 · 1 项");
});

test("multi-P classification and page labels read paused rows too", () => {
  const rows = [
    job("p1", stampAt(12, 24, 9), {
      batch_id: "b",
      page_index: 1,
      video_id: "BV1",
      title: "同一视频",
    }),
    job("p2", stampAt(12, 24, 9), {
      batch_id: "b",
      page_index: 2,
      video_id: "BV1",
      title: "同一视频",
      status: "paused",
    }),
    job("c1", stampAt(12, 24, 9), {
      batch_id: "batch-space-1",
      video_id: "BV2",
      title: "甲",
    }),
    job("c2", stampAt(12, 24, 9), {
      batch_id: "batch-space-1",
      video_id: "BV3",
      title: "乙",
    }),
  ];
  const ids = multiPageBatchIds(rows);
  assert.equal(ids.has("b"), true);
  assert.equal(ids.has("batch-space-1"), false);
  assert.equal(historyJobShowsPage(rows[0], ids), true);
  assert.equal(historyJobLabel(rows[0], ids), "同一视频 · P1");
  assert.equal(historyJobShowsPage(rows[2], ids), false);
  assert.equal(historyJobLabel(rows[2], ids), "甲");
  assert.equal(historyJobShowsPage(job("solo", null), ids), false);
  // Page 2+ always shows the badge, batch or not.
  assert.equal(
    historyJobShowsPage(job("p2solo", null, { page_index: 2 }), ids),
    true,
  );

  // History sees only the done P1 row; the paused P2 still classifies it.
  const sections = groupHistoryByDate([rows[0]], { now: NOW, allJobs: rows });
  const entity = sections[0].entities[0];
  assert.equal(entity.kind, "batch");
  if (entity.kind !== "batch") {
    return;
  }
  assert.equal(entity.multiPage, true);
  assert.equal(entity.title, "同一视频");
  assert.deepEqual(
    entity.jobs.map((j) => j.id),
    ["p1"],
  );
  assert.equal(historyBatchTitle([rows[0]], "b", true), "同一视频");
});

test("latestHistoryJob picks the newest created_at and tolerates empty input", () => {
  const rows = [
    job("old", stampAt(12, 23, 9)),
    job("new", stampAt(12, 24, 9)),
    job("mid", stampAt(12, 24, 8)),
  ];
  assert.equal(latestHistoryJob(rows)?.id, "new");
  assert.equal(latestHistoryJob([]), null);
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

test("formatHistoryTime keeps the date for a batch child from another day than its section anchor", () => {
  // A batch straddling midnight renders under the newest child's section
  // (今天 · 12月24日): its 12-23 child must not read as today's 23:50.
  const anchor = job("newest", stampAt(12, 24, 0, 10));
  const child = job("older-child", stampAt(12, 23, 23, 50));
  assert.equal(formatHistoryTime(child, NOW, anchor), "12-23 23:50");
  assert.equal(formatHistoryTime(anchor, NOW, anchor), "00:10");
  assert.equal(
    formatHistoryTime(job("same-day", stampAt(12, 24, 0, 5)), NOW, anchor),
    "00:05",
  );
  assert.equal(
    formatHistoryTime(job("two-days", stampAt(12, 22, 8, 5)), NOW, anchor),
    "12-22 08:05",
  );
  assert.equal(formatHistoryTime(job("none", null), NOW, anchor), "—");
});

test("day buckets and row times use calendar days across a DST spring-forward", () => {
  // Run in a zone with a 23-hour spring-forward day (Europe/Berlin,
  // 2026-03-29) regardless of the host timezone: local-midnight millisecond
  // math floors 2026-03-29 to 0 days ago and 2026-03-23 to 6 days ago.
  const moduleUrl = new URL("./historyGroup.ts", import.meta.url).href;
  const script = `
    import assert from "node:assert/strict";
    import {
      formatHistoryTime,
      groupHistoryByDate,
    } from ${JSON.stringify(moduleUrl)};
    const NOW = new Date(2026, 2, 30, 12, 0, 0);
    const stampAt = (day, hour, minute = 0) =>
      new Date(2026, 2, day, hour, minute).toISOString().slice(0, 19).replace("T", " ");
    const job = (id, createdAt) => ({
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
    });
    const sections = groupHistoryByDate(
      [
        job("today", stampAt(30, 9)),
        job("yesterday", stampAt(29, 22)),
        job("week-ago", stampAt(23, 8)),
      ],
      { now: NOW },
    );
    assert.deepEqual(
      sections.map((s) => s.label),
      ["今天 · 3月30日", "昨天 · 3月29日", "2026年3月"],
    );
    assert.equal(formatHistoryTime(job("yesterday", stampAt(29, 22)), NOW), "22:00");
    assert.equal(
      formatHistoryTime(job("two-days-back", stampAt(28, 22)), NOW),
      "03-28 22:00",
    );
    console.log("ok");
  `;
  const output = execFileSync(
    process.execPath,
    ["--input-type=module", "-e", script],
    {
      env: { ...process.env, TZ: "Europe/Berlin" },
      encoding: "utf8",
      timeout: 30_000,
    },
  );
  assert.equal(output.trim(), "ok");
});

test("empty input yields no sections", () => {
  assert.deepEqual(groupHistoryByDate([], { now: NOW }), []);
});

test("a removal hidden inside a collapsed batch hands focus to the batch row, its plain remainder, or the neighbour", () => {
  // The batch checkbox selects children the DOM never showed (the batch
  // was collapsed), so no removed id is in rowIds and planRowFocus alone
  // leaves only the page title. The batch row stands in for them.
  const kid = (id: string, i: number, status: DownloadJob["status"] = "done") =>
    job(id, stampAt(12, 24, 10 - i), { batch_id: "B", status });
  const removed = new Set(["c1", "c2"]);
  const rowIds = ["x", "B", "y"];
  // The id the regrouped survivor list renders the batch as: the rule the
  // stand-in must agree with.
  const renderedId = (pool: DownloadJob[], windowed: DownloadJob[]) => {
    const entity = groupHistoryByDate(windowed, { allJobs: pool, now: NOW })[0]
      ?.entities[0];
    if (entity?.kind === "batch") {
      return entity.batchId;
    }
    return entity?.kind === "job" ? entity.job.id : null;
  };
  const plan = (pool: DownloadJob[], windowed: DownloadJob[], rows = rowIds) => ({
    handoff: planHiddenBatchFocus(rows, "c1", removed, "B", pool, windowed),
    rendered: renderedId(
      pool.filter((j) => !removed.has(j.id)),
      windowed.filter((j) => !removed.has(j.id)),
    ),
  });

  // Two or more rows survive: the batch row stays and takes focus.
  const stays = plan([kid("c1", 0), kid("c2", 1), kid("c3", 2), kid("c4", 3)], [
    kid("c1", 0),
    kid("c2", 1),
    kid("c3", 2),
    kid("c4", 3),
  ]);
  assert.deepEqual(stays.handoff, { anchorId: "c1", nextId: "B" });
  assert.equal(stays.rendered, "B");
  // Exactly one row survives: the batch collapses to that plain row.
  const plain = plan([kid("c1", 0), kid("c2", 1), kid("c3", 2)], [kid("c1", 0), kid("c2", 1), kid("c3", 2)]);
  assert.deepEqual(plain.handoff, { anchorId: "c1", nextId: "c3" });
  assert.equal(plain.rendered, "c3");
  // The pool decides batch-or-plain, not the window: an active sibling the
  // window never shows still keeps the batch row beside one windowed child.
  const activeSibling = plan(
    [kid("c1", 0), kid("c2", 1), kid("c3", 2), kid("a1", 3, "running")],
    [kid("c1", 0), kid("c2", 1), kid("c3", 2)],
  );
  assert.deepEqual(activeSibling.handoff, { anchorId: "c1", nextId: "B" });
  assert.equal(activeSibling.rendered, "B");

  // Nothing windowed survives: the batch is gone and its neighbour in DOM
  // order takes focus — the row after it, else the one before, else nothing
  // (the page title).
  const gone = plan([kid("c1", 0), kid("c2", 1)], [kid("c1", 0), kid("c2", 1)]);
  assert.deepEqual(gone.handoff, { anchorId: "c1", nextId: "y" });
  assert.equal(gone.rendered, null);
  assert.deepEqual(
    planHiddenBatchFocus(["x", "B"], "c1", removed, "B", [kid("c1", 0), kid("c2", 1)], [kid("c1", 0), kid("c2", 1)]),
    { anchorId: "c1", nextId: "x" },
  );
  assert.deepEqual(
    planHiddenBatchFocus(["B"], "c1", removed, "B", [kid("c1", 0), kid("c2", 1)], [kid("c1", 0), kid("c2", 1)]),
    { anchorId: "c1", nextId: null },
  );
  // An active-only remainder renders no batch row either.
  const activeOnly = plan(
    [kid("c1", 0), kid("a1", 1, "running")],
    [kid("c1", 0)],
  );
  assert.deepEqual(activeOnly.handoff, { anchorId: "c1", nextId: "y" });
  assert.equal(activeOnly.rendered, null);
  // A batch row the DOM does not hold leaves the anchor alone (the title).
  assert.deepEqual(
    planHiddenBatchFocus(["x"], "c1", removed, "B", [kid("c1", 0), kid("c2", 1)], [kid("c1", 0), kid("c2", 1)]),
    { anchorId: "c1", nextId: null },
  );
});
