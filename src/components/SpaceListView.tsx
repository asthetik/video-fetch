import { useCallback, useEffect, useRef, useState } from "react";
import { toErrorMessage } from "../lib/asyncAction";
import { isFocusInBatchBar, isSearchSubmitKey } from "../lib/bilibiliScroll";
import { Search } from "lucide-react";
import { formatDate, formatDuration, formatPlayCount } from "../lib/spaceFormat";
import { selectionAfterFilterChange } from "../lib/spaceSelection";
import { api } from "../lib/tauri";
import { useBilibiliSelection } from "../hooks/useBilibiliSelection";
import type { SpacePage, SpaceVideoItem } from "../types";
import { BatchFormatDialog } from "./BatchFormatDialog";
import { CoverThumb } from "./CoverThumb";

interface SpaceListViewProps {
  mid: number;
  active?: boolean;
  onEnqueued: (count: number) => void;
}

export function SpaceListView({ mid, active = true, onEnqueued }: SpaceListViewProps) {
  const [items, setItems] = useState<SpaceVideoItem[]>([]);
  const [total, setTotal] = useState(0);
  const [degraded, setDegraded] = useState(false);
  const [hasMore, setHasMore] = useState(false);
  const [uploader, setUploader] = useState("");
  const [keyword, setKeyword] = useState("");
  const [searchInput, setSearchInput] = useState("");
  const [order, setOrder] = useState<"pubdate" | "click">("pubdate");
  const [loading, setLoading] = useState(true);
  const [moreLoading, setMoreLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [moreError, setMoreError] = useState<string | null>(null);
  const [dialogOpen, setDialogOpen] = useState(false);
  // Batch enqueue failures are not list failures: the list retry button re-issues
  // the last page request, so this error renders without it and the kept
  // selection lets the user enqueue the selection again.
  const [enqueueError, setEnqueueError] = useState<string | null>(null);
  const [summary, setSummary] = useState<string | null>(null);
  const [failedItems, setFailedItems] = useState<{ bvid: string; error: string }[]>([]);
  const requestIdRef = useRef(0);
  const pageRef = useRef(1);
  // The exact request that failed, so retry re-issues it: retrying a failed
  // load-more must re-append, not replace the accumulated pages with one.
  const failedReqRef = useRef<{ pn: number; append: boolean }>({ pn: 1, append: false });
  const summaryRef = useRef<HTMLParagraphElement>(null);
  const enqueueErrorRef = useRef<HTMLParagraphElement>(null);
  const titleRef = useRef<HTMLHeadingElement>(null);
  const searchInputRef = useRef<HTMLInputElement>(null);
  // Set when clearing the selection unmounts a batch bar that holds focus;
  // the summary takes focus once it commits.
  const pendingSummaryFocusRef = useRef(false);
  const {
    selected,
    selectedRef,
    selectionNotice,
    selectAllRef,
    allVisibleSelected,
    updateSelected,
    toggleSelect,
    toggleSelectVisible,
    clearSelection,
  } = useBilibiliSelection(items);

  const loadPage = useCallback(
    async (pn: number, append: boolean, kw: string, ord: "pubdate" | "click") => {
      const requestId = requestIdRef.current + 1;
      requestIdRef.current = requestId;
      setError(null);
      setMoreError(null);
      if (append) {
        setMoreLoading(true);
      } else {
        setLoading(true);
      }
      try {
        const backendRequestId = await api.nextResolveId();
        if (requestIdRef.current !== requestId) return;
        const page: SpacePage = await api.spaceListVideos(
          mid,
          pn,
          kw,
          ord,
          backendRequestId,
        );
        if (requestIdRef.current !== requestId) return;
        pageRef.current = pn;
        setItems((prev) => (append ? [...prev, ...page.items] : page.items));
        setTotal(page.total);
        setDegraded(page.degraded);
        setHasMore(page.has_more);
      } catch (err) {
        if (requestIdRef.current !== requestId) return;
        failedReqRef.current = { pn, append };
        const message = toErrorMessage(err);
        if (append) {
          setMoreError(message);
        } else {
          setError(message);
        }
      } finally {
        if (requestIdRef.current === requestId) {
          setLoading(false);
          setMoreLoading(false);
        }
      }
    },
    [mid],
  );

  useEffect(() => {
    let cancelled = false;
    pageRef.current = 1;
    setItems([]);
    setSummary(null);
    setFailedItems([]);
    setEnqueueError(null);
    setMoreError(null);
    // A keyword/order change replaces the visible rows; drop the selection so
    // the batch bar never acts on rows the user can no longer see.
    updateSelected(selectionAfterFilterChange(selectedRef.current), false);
    void loadPage(1, false, keyword, order);
    void api
      .spaceInfo(mid)
      .then((info) => {
        if (!cancelled) setUploader(info.name);
      })
      .catch(() => {
        // Uploader name is cosmetic; the list request reports real failures.
      });
    return () => {
      cancelled = true;
    };
  }, [mid, keyword, order, loadPage, selectedRef, updateSelected]);

  useEffect(() => {
    // A tab switch hides the dialog via `open={dialogOpen && active}`; clear
    // the flag too so returning to this page does not silently re-open it.
    if (!active) {
      setDialogOpen(false);
    }
  }, [active]);

  function submitSearch(value: string) {
    setKeyword(value.trim());
  }

  /** The empty-state clear button unmounts with its message; the search box
   * it empties takes focus before the rows return. */
  function clearSearch() {
    searchInputRef.current?.focus({ preventScroll: true });
    setKeyword("");
    setSearchInput("");
  }

  async function handleBatchSubmit(formatId: string, audioFormat: string | null) {
    setDialogOpen(false);
    setSummary(null);
    setEnqueueError(null);
    setFailedItems([]);
    try {
      const result = await api.bilibiliEnqueueBatch({
        items: [...selectedRef.current.values()].map((i) => ({
          bvid: i.bvid,
          title: i.title,
          cover: i.cover,
          duration_secs: i.duration_secs,
        })),
        format_id: formatId,
        audio_format: audioFormat,
        // Space owner name; the backend expands %(uploader)s in the
        // skip-existing prediction with it, matching the single-video path's
        // caliber (the space's display name can still differ from yt-dlp's
        // %(uploader)s for joint submissions or renamed accounts).
        uploader,
      });
      const failedNote =
        result.failed.length > 0 ? `，失败 ${result.failed.length} 个` : "";
      setSummary(
        `已入队 ${result.enqueued} 个，跳过已存在 ${result.skipped_existing} 个，队列重复 ${result.skipped_active} 个${failedNote}`,
      );
      setFailedItems(result.failed);
      // The dialog restored focus to the enqueue button inside the bar the clear is
      // about to unmount; hand it to the summary instead of the page body.
      if (isFocusInBatchBar(document.activeElement)) {
        pendingSummaryFocusRef.current = true;
      }
      clearSelection();
      onEnqueued(result.enqueued);
    } catch (err) {
      setEnqueueError(toErrorMessage(err));
    }
  }

  useEffect(() => {
    // The summary renders below a potentially very long list; pull it into view.
    const pendingFocus = pendingSummaryFocusRef.current;
    pendingSummaryFocusRef.current = false;
    if (!summary) return;
    summaryRef.current?.scrollIntoView({ block: "nearest" });
    if (pendingFocus) summaryRef.current?.focus({ preventScroll: true });
  }, [summary]);

  useEffect(() => {
    enqueueErrorRef.current?.scrollIntoView({ block: "nearest" });
  }, [enqueueError]);

  /** Retry buttons unmount with their alert on activation; the heading takes
   * focus so keyboard users do not drop to the page body. */
  function retryFailedRequest() {
    titleRef.current?.focus({ preventScroll: true });
    const failed = failedReqRef.current;
    void loadPage(failed.pn, failed.append, keyword, order);
  }

  /** Clearing the selection unmounts the bar it sits in: the list head's
  * select-all takes its focus before the clear removes the focused button. */
  function clearSelectionFromBar() {
    if (isFocusInBatchBar(document.activeElement)) {
      selectAllRef.current?.focus({ preventScroll: true });
    }
    clearSelection();
  }

  return (
    <div className="space-list-block">
      <div className="space-header">
        <h2 className="page-title" tabIndex={-1} ref={titleRef}>
          {uploader ? `${uploader} · ` : ""}
          {degraded ? `已加载 ${items.length} 个视频` : `共 ${total} 个视频`}
        </h2>
      </div>

      {degraded && (
        <p className="space-degraded">降级模式：默认排序，不支持搜索</p>
      )}

      <div className="space-toolbar">
        <div className="segmented" role="group" aria-label="排序">
          {(["pubdate", "click"] as const).map((value) => (
            <button
              key={value}
              type="button"
              className={order === value ? "segment-item on" : "segment-item"}
              aria-pressed={order === value}
              disabled={degraded}
              onClick={() => setOrder(value)}
            >
              {value === "pubdate" ? "最新发布" : "最多播放"}
            </button>
          ))}
        </div>
        <div className="space-search-wrap">
          <Search size={14} strokeWidth={2} className="space-search-icon" />
          <input
            ref={searchInputRef}
            className="space-search"
            type="search"
            placeholder="空间内搜索…（回车触发）"
            value={searchInput}
            disabled={degraded}
            onChange={(e) => setSearchInput(e.target.value)}
            onKeyDown={(e) => {
              // WebKit reports the IME-confirming Enter as key "Enter"
              // (keyCode 229); submitting then searches the raw composition.
              if (isSearchSubmitKey(e.nativeEvent)) {
                submitSearch(e.currentTarget.value);
              }
            }}
          />
        </div>
      </div>

      {loading && <p className="loading-text">正在获取视频列表…</p>}
      {error && (
        <p className="url-hint error" role="alert">
          {error}
          <button
            type="button"
            className="btn btn-sm"
            style={{ marginLeft: "0.5rem" }}
            onClick={retryFailedRequest}
          >
            重试
          </button>
        </p>
      )}
      {!loading && !error && items.length === 0 && !keyword && <p className="queue-empty">暂无视频</p>}
      {!loading && !error && items.length === 0 && keyword && (
        <p className="queue-empty">
          没有匹配「{keyword}」的视频
          <button
            type="button"
            className="btn btn-sm"
            style={{ marginLeft: "0.5rem" }}
            onClick={clearSearch}
          >
            清除搜索
          </button>
        </p>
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
              className={selected.has(item.bvid) ? "space-row selected" : "space-row"}
              data-action="space-row"
              onClick={() => toggleSelect(item)}
            >
              <input
                type="checkbox"
                checked={selected.has(item.bvid)}
                onChange={() => toggleSelect(item)}
                onClick={(e) => e.stopPropagation()}
              />
              <CoverThumb src={item.cover} />
              <div className="space-row-main">
                <p className="space-title">{item.title}</p>
                <p className="space-meta">
                  <span>{formatDuration(item.duration_secs)}</span>
                  <span>{item.play === null ? "—" : formatPlayCount(item.play)}</span>
                  <span>{formatDate(item.pubdate)}</span>
                </p>
              </div>
            </li>
          ))}
        </ul>
      )}

      {!loading && !error && !moreError && hasMore && (
        <div className="space-more">
          <button
            type="button"
            className="btn"
            disabled={moreLoading}
            onClick={() => void loadPage(pageRef.current + 1, true, keyword, order)}
          >
            {moreLoading
              ? "加载中…"
              : degraded
                ? `加载更多（已加载 ${items.length}）`
                : `加载更多（已加载 ${items.length}/${total}）`}
          </button>
        </div>
      )}

      {!loading && moreError && (
        <div className="space-more">
          <p className="url-hint error" role="alert">
            {moreError}
            <button
              type="button"
              className="btn btn-sm"
              style={{ marginLeft: "0.5rem" }}
              onClick={retryFailedRequest}
            >
              重试
            </button>
          </p>
        </div>
      )}

      {selected.size > 0 && (
        <>
          <div className="space-batch-spacer" />
          <div className="space-batch-bar">
            <span>已选 {selected.size} 个</span>
            {selectionNotice && (
              <p className="url-hint error" role="alert">
                {selectionNotice}
              </p>
            )}
            <div className="space-batch-actions">
              <button type="button" className="btn btn-sm" onClick={clearSelectionFromBar}>
                清空选择
              </button>
              <button
                type="button"
                className="btn btn-primary"
                data-action="space-batch-download"
                onClick={() => setDialogOpen(true)}
              >
                下载已选
              </button>
            </div>
          </div>
        </>
      )}

      {enqueueError && (
        <p className="url-hint error" role="alert" ref={enqueueErrorRef}>
          {enqueueError}
        </p>
      )}
      {summary && (
        <p className="url-hint" role="status" tabIndex={-1} ref={summaryRef}>
          {summary}
        </p>
      )}
      {failedItems.length > 0 && (
        <details className="space-failed-details">
          <summary>失败明细（{failedItems.length}）</summary>
          <ul>
            {failedItems.map((f) => (
              <li key={f.bvid}>
                {f.bvid}：{f.error}
              </li>
            ))}
          </ul>
        </details>
      )}

      <BatchFormatDialog
        open={dialogOpen && active}
        count={selected.size}
        onCancel={() => setDialogOpen(false)}
        onSubmit={(formatId, audioFormat) => void handleBatchSubmit(formatId, audioFormat)}
      />
    </div>
  );
}
