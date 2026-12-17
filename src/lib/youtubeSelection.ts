/** Mirrors the backend `MAX_YOUTUBE_BATCH_ITEMS` guard (500 jobs per call). */
export const MAX_YOUTUBE_BATCH_SELECTION = 500;

export interface CollectionSelectable {
  video_id: string;
}

export const SELECTION_LIMIT_MESSAGE =
  "一次最多批量下载 500 个视频，请分批选择";

export function toggleCollectionSelection<T extends CollectionSelectable>(
  selected: ReadonlyMap<string, T>,
  item: T,
): { selected: Map<string, T>; limited: boolean } {
  const next = new Map(selected);
  if (next.has(item.video_id)) {
    next.delete(item.video_id);
    return { selected: next, limited: false };
  }
  if (next.size >= MAX_YOUTUBE_BATCH_SELECTION) {
    return { selected: next, limited: true };
  }
  next.set(item.video_id, item);
  return { selected: next, limited: false };
}

export function toggleVisibleCollectionSelection<T extends CollectionSelectable>(
  selected: ReadonlyMap<string, T>,
  items: readonly T[],
): { selected: Map<string, T>; limited: boolean } {
  const next = new Map(selected);
  const allSelected =
    items.length > 0 && items.every((item) => next.has(item.video_id));
  if (allSelected) {
    for (const item of items) {
      next.delete(item.video_id);
    }
    return { selected: next, limited: false };
  }
  let limited = false;
  for (const item of items) {
    if (next.has(item.video_id)) continue;
    if (next.size >= MAX_YOUTUBE_BATCH_SELECTION) {
      limited = true;
      break;
    }
    next.set(item.video_id, item);
  }
  return { selected: next, limited };
}
