import { useCallback, useEffect, useRef, useState } from "react";
import { useBilibiliSelection } from "../hooks/useBilibiliSelection";
import { toErrorMessage } from "../lib/asyncAction";
import { isAuthExpiredError } from "../lib/bilibiliFavorites";
import { formatDate, formatDuration, formatPlayCount } from "../lib/spaceFormat";
import { api } from "../lib/tauri";
import type { CollectionVideoItem } from "../types";
import { BatchFormatDialog } from "./BatchFormatDialog";

interface BilibiliWatchLaterViewProps {
  active?: boolean;
  onEnqueued: (count: number) => void;
  onAuthInvalid: () => void;
}

export function BilibiliWatchLaterView({
  active = true,
  onEnqueued,
  onAuthInvalid,
}: BilibiliWatchLaterViewProps) {
  const [items, setItems] = useState<CollectionVideoItem[]>([]);
  const [total, setTotal] = useState(0);
  const [skippedCount, setSkippedCount] = useState(0);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [dialogOpen, setDialogOpen] = useState(false);
  const [enqueueError, setEnqueueError] = useState<string | null>(null);
  const [summary, setSummary] = useState<string | null>(null);
  const [failedItems, setFailedItems] = useState<
    { bvid: string; error: string }[]
  >([]);
  const requestIdRef = useRef(0);
  const summaryRef = useRef<HTMLParagraphElement>(null);
  const enqueueErrorRef = useRef<HTMLParagraphElement>(null);
  const selectionNoticeRef = useRef<HTMLParagraphElement>(null);
  const {
    selected,
    selectedRef,
    selectionNotice,
    selectAllRef,
    allVisibleSelected,
    toggleSelect,
    toggleSelectVisible,
    clearSelection,
  } = useBilibiliSelection(items);

  const load = useCallback(async () => {
    const requestId = requestIdRef.current + 1;
    requestIdRef.current = requestId;
    setLoading(true);
    setError(null);
    try {
      const page = await api.bilibiliWatchlater();
      if (requestIdRef.current !== requestId) return;
      setItems(page.items);
      setTotal(page.total);
      setSkippedCount(page.skipped_count);
      clearSelection();
    } catch (err) {
      if (requestIdRef.current !== requestId) return;
      const message = toErrorMessage(err);
      if (isAuthExpiredError(err)) {
        onAuthInvalid();
        return;
      }
      setError(message);
    } finally {
      if (requestIdRef.current === requestId) {
        setLoading(false);
      }
    }
  }, [onAuthInvalid, clearSelection]);

  useEffect(() => {
    void load();
    return () => {
      requestIdRef.current += 1;
    };
  }, [load]);

  useEffect(() => {
    if (!active) {
      setDialogOpen(false);
    }
  }, [active]);

  useEffect(() => {
    if (summary) {
      summaryRef.current?.scrollIntoView({ block: "nearest" });
    }
  }, [summary]);

  useEffect(() => {
    for (const node of [enqueueErrorRef.current, selectionNoticeRef.current]) {
      node?.scrollIntoView({ block: "nearest" });
    }
  }, [enqueueError, selectionNotice]);

  async function handleBatchSubmit(
    formatId: string,
    audioFormat: string | null,
  ) {
    setDialogOpen(false);
    setSummary(null);
    setEnqueueError(null);
    setFailedItems([]);
    try {
      const result = await api.bilibiliEnqueueBatch({
        items: [...selectedRef.current.values()].map((item) => ({
          bvid: item.bvid,
          title: item.title,
          cover: item.cover,
          duration_secs: item.duration_secs,
          uploader: item.uploader,
        })),
        format_id: formatId,
        audio_format: audioFormat,
        uploader: "",
      });
      const failedNote =
        result.failed.length > 0 ? `，失败 ${result.failed.length} 个` : "";
      setSummary(
        `已入队 ${result.enqueued} 个，跳过已存在 ${result.skipped_existing} 个，队列重复 ${result.skipped_active} 个${failedNote}`,
      );
      setFailedItems(result.failed);
      clearSelection();
      onEnqueued(result.enqueued);
    } catch (err) {
      const message = toErrorMessage(err);
      if (isAuthExpiredError(err)) {
        onAuthInvalid();
        return;
      }
      setEnqueueError(message);
    }
  }

  return (
    <div className="space-list-block">
      <div className="space-header">
        <h2 className="page-title">稍后再看</h2>
      </div>
      <p className="url-hint">共 {total} 个视频</p>

      {skippedCount > 0 && (
        <p className="url-hint" role="status">
          已跳过 {skippedCount} 项失效内容
        </p>
      )}

      {loading && (
        <p className="loading-text" role="status">
          正在获取稍后再看…
        </p>
      )}
      {error && (
        <p className="url-hint error" role="alert">
          {error}
          <button
            type="button"
            className="btn btn-sm"
            style={{ marginLeft: "0.5rem" }}
            onClick={() => void load()}
          >
            重试
          </button>
        </p>
      )}
      {!loading && !error && items.length === 0 && (
        <p className="queue-empty">稍后再看暂无视频</p>
      )}

      {items.length > 0 && (
        <ul className="space-list">
          <li className="space-row space-row-head">
            <label className="space-select-all">
              <input
                ref={selectAllRef}
                type="checkbox"
                checked={allVisibleSelected}
                onChange={() => toggleSelectVisible()}
              />
              全选（已加载 {items.length} 项）
            </label>
          </li>
          {items.map((item) => (
            <li
              key={item.bvid}
              className={
                selected.has(item.bvid) ? "space-row selected" : "space-row"
              }
              data-action="watchlater-row"
              onClick={() => toggleSelect(item)}
            >
              <input
                type="checkbox"
                aria-label={
                  item.title ? `选择 ${item.title}` : `选择 ${item.bvid}`
                }
                checked={selected.has(item.bvid)}
                onChange={() => toggleSelect(item)}
                onClick={(event) => event.stopPropagation()}
              />
              {item.cover && (
                <img
                  className="space-thumb"
                  src={item.cover}
                  alt=""
                  loading="lazy"
                />
              )}
              <div className="space-row-main">
                <p className="space-title">{item.title}</p>
                <p className="space-meta">
                  <span>{formatDuration(item.duration_secs)}</span>
                  {item.uploader && <span>{item.uploader}</span>}
                  <span>
                    {item.play === null ? "—" : formatPlayCount(item.play)}
                  </span>
                  {item.timestamp !== null && (
                    <span>{formatDate(item.timestamp)}</span>
                  )}
                </p>
              </div>
            </li>
          ))}
        </ul>
      )}

      {selected.size > 0 && (
        <>
          <div className="space-batch-spacer" />
          <div className="space-batch-bar">
            <span>已选 {selected.size} 个</span>
            <div className="space-batch-actions">
              <button
                type="button"
                className="btn btn-sm"
                onClick={clearSelection}
              >
                清空选择
              </button>
              <button
                type="button"
                className="btn btn-primary"
                data-action="watchlater-batch-download"
                onClick={() => setDialogOpen(true)}
              >
                下载已选
              </button>
            </div>
          </div>
        </>
      )}

      {selectionNotice && (
        <p className="url-hint error" role="alert" ref={selectionNoticeRef}>
          {selectionNotice}
        </p>
      )}
      {enqueueError && (
        <p className="url-hint error" role="alert" ref={enqueueErrorRef}>
          {enqueueError}
        </p>
      )}
      {summary && (
        <p className="url-hint" role="status" ref={summaryRef}>
          {summary}
        </p>
      )}
      {failedItems.length > 0 && (
        <details className="space-failed-details">
          <summary>失败明细（{failedItems.length}）</summary>
          <ul>
            {failedItems.map((failed) => (
              <li key={failed.bvid}>
                {failed.bvid}：{failed.error}
              </li>
            ))}
          </ul>
        </details>
      )}

      <BatchFormatDialog
        open={dialogOpen && active}
        count={selected.size}
        onCancel={() => setDialogOpen(false)}
        onSubmit={(formatId, audioFormat) =>
          void handleBatchSubmit(formatId, audioFormat)
        }
      />
    </div>
  );
}
