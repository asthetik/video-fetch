import type { DownloadJob } from "../types";
import { planRowFocus, type RowFocusHandoff } from "./pageFocus.ts";

/** Aggregate view of one batch's rows (paused rows are not part of history). */
export interface HistoryBatchSummary {
  total: number;
  done: number;
  failed: number;
  active: number;
  size: number;
  /** Lowest page-index job: its title, uploader and format represent the batch. */
  first: DownloadJob;
  /** Job with the newest created_at; drives the batch row's time text. */
  latest: DownloadJob;
}

export interface HistoryJobEntity {
  kind: "job";
  job: DownloadJob;
}

export interface HistoryBatchEntity {
  kind: "batch";
  batchId: string;
  /** True when every kid is a page of the same video (multi-P enqueue). */
  multiPage: boolean;
  /** Row title: the video title for multi-P, a source label + count for collections. */
  title: string;
  /** Every non-paused job of the batch (page order for multi-P, newest first for collections). */
  jobs: DownloadJob[];
  /** Filtered, windowed rows rendered as expandable children (same order rule). */
  visible: DownloadJob[];
  summary: HistoryBatchSummary;
}

export type HistoryEntity = HistoryJobEntity | HistoryBatchEntity;

export interface HistorySection {
  label: string;
  entities: HistoryEntity[];
  /** Windowed rows in this section (batch children count individually). */
  count: number;
  /** Sum of file_size over the windowed rows in this section. */
  size: number;
}

export interface GroupHistoryOptions {
  /** Clock override for tests; defaults to the current local time. */
  now?: Date;
  /**
   * Unfiltered, non-windowed job list, paused rows included. Computes each
   * batch's aggregate line (total / done / failed / active / size) and its
   * multi-P classification even while the window or a filter shows only some
   * of its children; passing a paused-filtered list misclassifies a batch
   * whose paused pages hide its other rows. Defaults to `jobs`.
   */
  allJobs?: DownloadJob[];
}

/** SQLite datetime('now') strings are UTC "YYYY-MM-DD HH:MM:SS". */
function parseUtc(raw: string): Date | null {
  const d = new Date(`${raw.replace(" ", "T")}Z`);
  return Number.isNaN(d.getTime()) ? null : d;
}

/**
 * Local calendar day ordinal (days since 1970-01-01) computed from the local
 * Y/M/D fields. Day arithmetic on this ordinal is DST-proof; subtracting
 * local midnight timestamps would see a spring-forward day as 23 hours and
 * floor it into the wrong day bucket.
 */
function localDayOrdinal(d: Date): number {
  return Math.floor(
    Date.UTC(d.getFullYear(), d.getMonth(), d.getDate()) / 86_400_000,
  );
}

function createdMs(job: DownloadJob): number {
  return job.created_at ? (parseUtc(job.created_at)?.getTime() ?? 0) : 0;
}

/** Row with the newest created_at; ties keep the first supplied row. */
export function latestHistoryJob(jobs: DownloadJob[]): DownloadJob | null {
  if (jobs.length === 0) {
    return null;
  }
  let latest = jobs[0];
  for (const job of jobs) {
    if (createdMs(job) > createdMs(latest)) {
      latest = job;
    }
  }
  return latest;
}

const WEEKDAYS = ["周日", "周一", "周二", "周三", "周四", "周五", "周六"];

function dayLabel(day: Date, days: number): string {
  const md = `${day.getMonth() + 1}月${day.getDate()}日`;
  // Only the viewer's own day is labelled as today: a row stamped ahead of
  // the local clock (clock skew, a database from a fast machine) keeps its
  // plain date instead of raising a second today section above the real one.
  if (days === 0) {
    return `今天 · ${md}`;
  }
  if (days === 1) {
    return `昨天 · ${md}`;
  }
  return `${md} ${WEEKDAYS[day.getDay()]}`;
}

/**
 * True for collection enqueues (space / favorites / watch-later / YouTube
 * lists), whose rows are distinct videos however a batch shrinks. Source
 * prefixes mark Bilibili collections and platform marks YouTube lists.
 */
function isCollectionBatch(
  job: Pick<DownloadJob, "batch_id" | "platform">,
): boolean {
  if (job.platform === "youtube") {
    return true;
  }
  const batchId = job.batch_id ?? "";
  return (
    batchId.startsWith("batch-favorites-") ||
    batchId.startsWith("batch-watchlater-") ||
    batchId.startsWith("batch-space-")
  );
}

/**
 * True when every kid is a page of the same video (multi-P enqueue). Batch ids
 * are also minted for collection enqueues (space / favorites / watch-later /
 * YouTube lists), where every kid is a different video with page_index 1;
 * those stay collections even when one video repeats in the list and even
 * when only one row of a multi-P batch survives.
 */
export function historyBatchIsMultiPage(kids: DownloadJob[]): boolean {
  if (kids.length === 0) {
    return false;
  }
  const first = kids[0];
  if (first.batch_id === null || isCollectionBatch(first)) {
    return false;
  }
  if (!kids.every((job) => job.video_id === first.video_id)) {
    return false;
  }
  // Pages of one video are distinct; repeated rows of one video are a
  // collection that happens to list it twice.
  return new Set(kids.map((job) => job.page_index)).size === kids.length;
}

function collectionBatchLabel(platform: string, batchId: string): string {
  if (platform === "youtube") {
    return "批量下载";
  }
  if (batchId.startsWith("batch-favorites-")) {
    return "收藏夹批量";
  }
  if (batchId.startsWith("batch-watchlater-")) {
    return "稍后再看批量";
  }
  return "空间批量";
}

/**
 * Display title for a batch row: the first page's video title for a multi-P
 * batch, or "<source>批量 · N 项" for a collection batch. Mirrors the queue's
 * group title vocabulary (src/lib/queueGroups.ts). Callers that classify from
 * a wider row set (paused rows included) pass `multiPage` explicitly.
 */
export function historyBatchTitle(
  kids: DownloadJob[],
  batchId: string,
  multiPage: boolean = historyBatchIsMultiPage(kids),
): string {
  if (kids.length === 0) {
    return "";
  }
  if (multiPage) {
    const firstPage = kids.reduce(
      (lowest, job) => (job.page_index < lowest.page_index ? job : lowest),
      kids[0],
    );
    return firstPage.title;
  }
  return `${collectionBatchLabel(kids[0].platform, batchId)} · ${kids.length} 项`;
}

/**
 * Batch ids whose rows are pages of one video (multi-P enqueue). Pass every
 * row of the batch, paused included, so a mostly-paused batch still
 * classifies as multi-P when history shows only one of its pages.
 */
export function multiPageBatchIds(jobs: DownloadJob[]): Set<string> {
  const byBatch = new Map<string, DownloadJob[]>();
  for (const job of jobs) {
    if (!job.batch_id) {
      continue;
    }
    const list = byBatch.get(job.batch_id);
    if (list) {
      list.push(job);
    } else {
      byBatch.set(job.batch_id, [job]);
    }
  }
  const ids = new Set<string>();
  for (const [batchId, kids] of byBatch) {
    if (historyBatchIsMultiPage(kids)) {
      ids.add(batchId);
    }
  }
  return ids;
}

/** True when a history row shows a P badge: page 2+, or any page of a multi-P batch. */
export function historyJobShowsPage(
  job: Pick<DownloadJob, "page_index" | "batch_id">,
  multiPageIds: ReadonlySet<string>,
): boolean {
  return (
    job.page_index > 1 ||
    (job.batch_id !== null && multiPageIds.has(job.batch_id))
  );
}

/** Row label: the video title plus " · Pn" for rows that show a page badge. */
export function historyJobLabel(
  job: Pick<DownloadJob, "title" | "page_index" | "batch_id">,
  multiPageIds: ReadonlySet<string>,
): string {
  return historyJobShowsPage(job, multiPageIds)
    ? `${job.title} · P${job.page_index}`
    : job.title;
}

/**
 * Row time text: "HH:MM" for today/yesterday (the section label carries the
 * date), "MM-DD HH:MM" for older rows, and "—" for rows without created_at.
 * `sectionAnchor` is the row whose day labels the surrounding section (a
 * batch's newest row): a child from another local day keeps its MM-DD so it
 * cannot read as a time inside the anchor's day.
 */
export function formatHistoryTime(
  job: Pick<DownloadJob, "created_at">,
  now: Date = new Date(),
  sectionAnchor: Pick<DownloadJob, "created_at"> | null = null,
): string {
  const d = job.created_at ? parseUtc(job.created_at) : null;
  if (!d) {
    return "—";
  }
  const hh = String(d.getHours()).padStart(2, "0");
  const mm = String(d.getMinutes()).padStart(2, "0");
  const days = localDayOrdinal(now) - localDayOrdinal(d);
  const anchor = sectionAnchor?.created_at
    ? parseUtc(sectionAnchor.created_at)
    : null;
  const offAnchorDay =
    anchor !== null && localDayOrdinal(anchor) !== localDayOrdinal(d);
  if (days <= 1 && !offAnchorDay) {
    return `${hh}:${mm}`;
  }
  const month = String(d.getMonth() + 1).padStart(2, "0");
  const date = String(d.getDate()).padStart(2, "0");
  return `${month}-${date} ${hh}:${mm}`;
}

/**
 * Aggregate line inputs for one batch (paused rows excluded). Returns null
 * when every supplied row is paused, i.e. the batch has no history rows.
 */
export function summarizeHistoryBatch(
  kids: DownloadJob[],
): HistoryBatchSummary | null {
  const active = kids.filter((k) => k.status !== "paused");
  if (active.length === 0) {
    return null;
  }
  const done = active.filter((k) => k.status === "done").length;
  const failed = active.filter((k) => k.status === "failed").length;
  const inFlight = active.filter(
    (k) => k.status === "pending" || k.status === "running",
  ).length;
  const size = active.reduce((sum, k) => sum + (k.file_size ?? 0), 0);
  let first = active[0];
  let latest = active[0];
  for (const job of active) {
    if (job.page_index < first.page_index) {
      first = job;
    }
    if (createdMs(job) > createdMs(latest)) {
      latest = job;
    }
  }
  return {
    total: active.length,
    done,
    failed,
    active: inFlight,
    size,
    first,
    latest,
  };
}

interface BucketMeta {
  key: string;
  category: 0 | 1 | 2;
  /** Higher sorts first within a category (day start / year-month index). */
  order: number;
  label: string;
}

function bucketMetaFor(job: DownloadJob, nowOrdinal: number): BucketMeta {
  const d = job.created_at ? parseUtc(job.created_at) : null;
  if (!d) {
    return { key: "unknown", category: 2, order: 0, label: "时间未知" };
  }
  const ordinal = localDayOrdinal(d);
  const days = nowOrdinal - ordinal;
  if (days <= 6) {
    return {
      key: `day:${ordinal}`,
      category: 0,
      order: ordinal,
      label: dayLabel(d, days),
    };
  }
  const monthIndex = d.getFullYear() * 12 + d.getMonth();
  return {
    key: `month:${monthIndex}`,
    category: 1,
    order: monthIndex,
    label: `${d.getFullYear()}年${d.getMonth() + 1}月`,
  };
}

interface BucketEntry {
  meta: BucketMeta;
  jobs: DownloadJob[];
  entities: { entity: HistoryEntity; time: number }[];
}

/**
 * Group the windowed finished rows into date sections and collapse rows that
 * share a batch_id into one expandable batch entity.
 *
 * Section labels: "today" with the month and day / "yesterday" with the month
 * and day / the month, day and weekday (2–6 days ago and any day ahead of the
 * clock) / the year and month (older months) / "unknown time" (no
 * created_at). Sections and entities sort newest first regardless of input
 * order. A batch renders once, under the section of its newest row, with
 * every windowed child listed there; a batch left with a single row renders
 * as that plain row.
 */
export function groupHistoryByDate(
  jobs: DownloadJob[],
  options: GroupHistoryOptions = {},
): HistorySection[] {
  const now = options.now ?? new Date();
  const nowOrdinal = localDayOrdinal(now);
  const pool = options.allJobs ?? jobs;
  const byBatch = new Map<string, DownloadJob[]>();
  for (const job of pool) {
    if (job.batch_id) {
      const list = byBatch.get(job.batch_id);
      if (list) {
        list.push(job);
      } else {
        byBatch.set(job.batch_id, [job]);
      }
    }
  }

  const buckets = new Map<string, BucketEntry>();
  const bucketFor = (meta: BucketMeta): BucketEntry => {
    const existing = buckets.get(meta.key);
    if (existing) {
      return existing;
    }
    const created: BucketEntry = { meta, jobs: [], entities: [] };
    buckets.set(meta.key, created);
    return created;
  };

  // Newest first so the first row seen for a batch anchors its section.
  const ordered = [...jobs].sort((a, b) => createdMs(b) - createdMs(a));
  const batches = new Map<
    string,
    { entry: BucketEntry; row: { entity: HistoryEntity; time: number } }
  >();

  for (const job of ordered) {
    const meta = bucketMetaFor(job, nowOrdinal);
    if (job.batch_id) {
      const existing = batches.get(job.batch_id);
      if (existing) {
        // Older rows of the batch join the anchored entity's section so the
        // batch renders once with all its visible children.
        const entity = existing.row.entity;
        if (entity.kind === "batch") {
          entity.visible.push(job);
        }
        existing.row.time = Math.max(existing.row.time, createdMs(job));
        existing.entry.jobs.push(job);
        continue;
      }
      const allKids = byBatch.get(job.batch_id) ?? [job];
      // A one-row batch stays a plain row, as queueGroups.groupQueueTasks
      // keeps a one-item batch: a batch header for a single job hides its
      // only actions behind an expand click.
      const summary =
        allKids.length > 1 ? summarizeHistoryBatch(allKids) : null;
      if (summary) {
        const historyKids = allKids.filter((k) => k.status !== "paused");
        // Classify from every row of the batch: a multi-P enqueue keeps its
        // video title and page order even when paused rows hide all pages
        // but one from history.
        const multiPage = historyBatchIsMultiPage(allKids);
        const entity: HistoryBatchEntity = {
          kind: "batch",
          batchId: job.batch_id,
          multiPage,
          title: historyBatchTitle(historyKids, job.batch_id, multiPage),
          jobs: multiPage
            ? [...historyKids].sort((a, b) => a.page_index - b.page_index)
            : [...historyKids].sort((a, b) => createdMs(b) - createdMs(a)),
          visible: [job],
          summary,
        };
        const bucket = bucketFor(meta);
        const row = { entity, time: createdMs(job) };
        bucket.entities.push(row);
        bucket.jobs.push(job);
        batches.set(job.batch_id, { entry: bucket, row });
        continue;
      }
    }
    const bucket = bucketFor(meta);
    const entity: HistoryJobEntity = { kind: "job", job };
    bucket.entities.push({ entity, time: createdMs(job) });
    bucket.jobs.push(job);
  }

  const sections: { meta: BucketMeta; section: HistorySection }[] = [];
  for (const bucket of buckets.values()) {
    for (const { entity } of bucket.entities) {
      if (entity.kind === "batch" && entity.multiPage) {
        entity.visible.sort((a, b) => a.page_index - b.page_index);
      }
    }
    bucket.entities.sort((a, b) => b.time - a.time);
    sections.push({
      meta: bucket.meta,
      section: {
        label: bucket.meta.label,
        entities: bucket.entities.map(({ entity }) => entity),
        count: bucket.jobs.length,
        size: bucket.jobs.reduce((sum, j) => sum + (j.file_size ?? 0), 0),
      },
    });
  }

  sections.sort((a, b) => {
    const byCategory = a.meta.category - b.meta.category;
    return byCategory !== 0 ? byCategory : b.meta.order - a.meta.order;
  });
  return sections.map(({ section }) => section);
}

/**
 * Focus hand-off for rows the DOM order never showed: the children of a
 * collapsed batch, selected through the batch checkbox. `planRowFocus` finds
 * none of them in `rowIds`, so the batch row stands in for them. After the
 * commit the batch renders as its own row while two or more of its rows
 * survive in `batchJobs` (the batch's whole pool, every status) and one of
 * them is windowed; as that single plain row when exactly one survives; and
 * not at all without a windowed survivor — then its neighbour in DOM order
 * takes focus, found by planning as if the batch row left too. `anchorId`
 * is kept so the caller's anchor-first lookup still applies.
 */
export function planHiddenBatchFocus(
  rowIds: readonly string[],
  anchorId: string,
  removedIds: ReadonlySet<string>,
  batchId: string,
  batchJobs: readonly DownloadJob[],
  windowedJobs: readonly DownloadJob[],
): RowFocusHandoff {
  const survivors = batchJobs.filter((j) => !removedIds.has(j.id));
  const windowed = windowedJobs.filter(
    (j) => j.batch_id === batchId && !removedIds.has(j.id),
  );
  if (windowed.length > 0) {
    return {
      anchorId,
      nextId: survivors.length > 1 ? batchId : windowed[0].id,
    };
  }
  return planRowFocus(rowIds, anchorId, new Set([...removedIds, batchId]));
}
