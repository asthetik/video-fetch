import type { DownloadJob } from "../types";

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
  /** Every non-paused job of the batch, in page order. */
  jobs: DownloadJob[];
  /** Filtered, windowed rows rendered as expandable children, in page order. */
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
   * Unfiltered, non-windowed job list used to compute a batch's aggregate
   * line (total / done / failed / active / size) even while the window or a
   * filter shows only some of its children. Defaults to `jobs`.
   */
  allJobs?: DownloadJob[];
}

/** SQLite datetime('now') strings are UTC "YYYY-MM-DD HH:MM:SS". */
function parseUtc(raw: string): Date | null {
  const d = new Date(`${raw.replace(" ", "T")}Z`);
  return Number.isNaN(d.getTime()) ? null : d;
}

function startOfDay(d: Date): number {
  return new Date(d.getFullYear(), d.getMonth(), d.getDate()).getTime();
}

function createdMs(job: DownloadJob): number {
  return job.created_at ? (parseUtc(job.created_at)?.getTime() ?? 0) : 0;
}

const WEEKDAYS = ["周日", "周一", "周二", "周三", "周四", "周五", "周六"];

function dayLabel(day: Date, days: number): string {
  const md = `${day.getMonth() + 1}月${day.getDate()}日`;
  if (days <= 0) {
    return `今天 · ${md}`;
  }
  if (days === 1) {
    return `昨天 · ${md}`;
  }
  return `${md} ${WEEKDAYS[day.getDay()]}`;
}

/**
 * Row time text: "HH:MM" for today/yesterday (the section label carries the
 * date), "MM-DD HH:MM" for older rows, and "—" for rows without created_at.
 */
export function formatHistoryTime(
  job: Pick<DownloadJob, "created_at">,
  now: Date = new Date(),
): string {
  const d = job.created_at ? parseUtc(job.created_at) : null;
  if (!d) {
    return "—";
  }
  const hh = String(d.getHours()).padStart(2, "0");
  const mm = String(d.getMinutes()).padStart(2, "0");
  const days = Math.floor((startOfDay(now) - startOfDay(d)) / 86_400_000);
  if (days <= 1) {
    return `${hh}:${mm}`;
  }
  const month = String(d.getMonth() + 1).padStart(2, "0");
  const date = String(d.getDate()).padStart(2, "0");
  return `${month}-${date} ${hh}:${mm}`;
}

/** Aggregate line inputs for one batch (paused rows excluded). */
export function summarizeHistoryBatch(kids: DownloadJob[]): HistoryBatchSummary {
  const active = kids.filter((k) => k.status !== "paused");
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

interface Bucket {
  category: 0 | 1 | 2;
  /** Higher sorts first within a category (day start / year-month index). */
  order: number;
  label: string;
  jobs: DownloadJob[];
}

/**
 * Group the windowed finished rows into date sections and collapse rows that
 * share a batch_id into one expandable batch entity.
 *
 * Section labels: 今天 · M月D日 / 昨天 · M月D日 / M月D日 周X (2–6 days ago) /
 * YYYY年M月 (older months) / 时间未知 (no created_at). Sections and entities
 * sort newest first regardless of input order.
 */
export function groupHistoryByDate(
  jobs: DownloadJob[],
  options: GroupHistoryOptions = {},
): HistorySection[] {
  const now = options.now ?? new Date();
  const nowDay = startOfDay(now);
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

  const buckets = new Map<string, Bucket>();
  const bucketFor = (key: string, make: () => Bucket): Bucket => {
    const existing = buckets.get(key);
    if (existing) {
      return existing;
    }
    const created = make();
    buckets.set(key, created);
    return created;
  };

  for (const job of jobs) {
    const d = job.created_at ? parseUtc(job.created_at) : null;
    if (!d) {
      bucketFor("unknown", () => ({
        category: 2,
        order: 0,
        label: "时间未知",
        jobs: [],
      })).jobs.push(job);
      continue;
    }
    const dayStart = startOfDay(d);
    const days = Math.floor((nowDay - dayStart) / 86_400_000);
    if (days <= 6) {
      bucketFor(`day:${dayStart}`, () => ({
        category: 0,
        order: dayStart,
        label: dayLabel(d, days),
        jobs: [],
      })).jobs.push(job);
    } else {
      const monthIndex = d.getFullYear() * 12 + d.getMonth();
      bucketFor(`month:${monthIndex}`, () => ({
        category: 1,
        order: monthIndex,
        label: `${d.getFullYear()}年${d.getMonth() + 1}月`,
        jobs: [],
      })).jobs.push(job);
    }
  }

  const sections: { bucket: Bucket; section: HistorySection }[] = [];
  for (const bucket of buckets.values()) {
    const entities: HistoryEntity[] = [];
    const batches = new Map<string, HistoryBatchEntity>();
    const entityKey = new Map<HistoryEntity, number>();
    for (const job of bucket.jobs) {
      if (job.batch_id) {
        let entity = batches.get(job.batch_id);
        if (!entity) {
          const allKids = byBatch.get(job.batch_id) ?? [job];
          entity = {
            kind: "batch",
            batchId: job.batch_id,
            jobs: [...allKids].sort((a, b) => a.page_index - b.page_index),
            visible: [],
            summary: summarizeHistoryBatch(allKids),
          };
          batches.set(job.batch_id, entity);
          entities.push(entity);
          entityKey.set(entity, createdMs(job));
        } else {
          const current = entityKey.get(entity) ?? 0;
          entityKey.set(entity, Math.max(current, createdMs(job)));
        }
        entity.visible.push(job);
      } else {
        const entity: HistoryJobEntity = { kind: "job", job };
        entities.push(entity);
        entityKey.set(entity, createdMs(job));
      }
    }
    for (const entity of entities) {
      if (entity.kind === "batch") {
        entity.visible.sort((a, b) => a.page_index - b.page_index);
      }
    }
    entities.sort(
      (a, b) => (entityKey.get(b) ?? 0) - (entityKey.get(a) ?? 0),
    );
    sections.push({
      bucket,
      section: {
        label: bucket.label,
        entities,
        count: bucket.jobs.length,
        size: bucket.jobs.reduce((sum, j) => sum + (j.file_size ?? 0), 0),
      },
    });
  }

  sections.sort((a, b) => {
    const byCategory = a.bucket.category - b.bucket.category;
    return byCategory !== 0 ? byCategory : b.bucket.order - a.bucket.order;
  });
  return sections.map(({ section }) => section);
}
