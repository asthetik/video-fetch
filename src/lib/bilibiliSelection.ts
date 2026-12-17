/** Mirrors the backend `MAX_BILIBILI_BATCH_ITEMS` guard (500 jobs per call). */
export const MAX_BILIBILI_BATCH_SELECTION = 500;

export const BILIBILI_SELECTION_LIMIT_MESSAGE =
  "一次最多批量下载 500 个视频，请分批选择";

export interface BilibiliSelectable {
  bvid: string;
}

export function toggleBilibiliSelection<T extends BilibiliSelectable>(
  selected: ReadonlyMap<string, T>,
  item: T,
): { selected: Map<string, T>; limited: boolean } {
  const next = new Map(selected);
  if (next.has(item.bvid)) {
    next.delete(item.bvid);
    return { selected: next, limited: false };
  }
  if (next.size >= MAX_BILIBILI_BATCH_SELECTION) {
    return { selected: next, limited: true };
  }
  next.set(item.bvid, item);
  return { selected: next, limited: false };
}

export function toggleVisibleBilibiliSelection<T extends BilibiliSelectable>(
  selected: ReadonlyMap<string, T>,
  items: readonly T[],
): { selected: Map<string, T>; limited: boolean } {
  const next = new Map(selected);
  const allSelected =
    items.length > 0 && items.every((item) => next.has(item.bvid));
  const cappedSelection =
    next.size >= MAX_BILIBILI_BATCH_SELECTION &&
    items.some((item) => next.has(item.bvid));
  if (allSelected || cappedSelection) {
    for (const item of items) {
      next.delete(item.bvid);
    }
    return { selected: next, limited: false };
  }
  let limited = false;
  for (const item of items) {
    if (next.has(item.bvid)) continue;
    if (next.size >= MAX_BILIBILI_BATCH_SELECTION) {
      limited = true;
      break;
    }
    next.set(item.bvid, item);
  }
  return { selected: next, limited };
}
