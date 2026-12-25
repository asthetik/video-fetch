import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
} from "react";
import { ChevronLeft } from "lucide-react";
import { toErrorMessage } from "../lib/asyncAction";
import { isFocusInBatchBar } from "../lib/bilibiliScroll";
import { endsPendingFocus, settledRequestTakesFocus } from "../lib/pageFocus";
import { formatDuration } from "../lib/spaceFormat";
import { api } from "../lib/tauri";
import {
  SELECTION_LIMIT_MESSAGE,
  toggleCollectionSelection,
  toggleVisibleCollectionSelection,
} from "../lib/youtubeSelection";
import type { YoutubeVideoItem } from "../types";
import { BackToTopButton } from "./BackToTopButton";
import { BatchFormatDialog } from "./BatchFormatDialog";
import { CoverThumb } from "./CoverThumb";

export type YoutubeVideoPanelHeader =
  | "playlist"
  | "channel-tab"
  | "channel-playlist";

interface YoutubeVideoPanelProps {
  /** Canonical list URL handed to `youtube_list_videos` (backend re-validates). */
  url: string;
  /**
   * - `playlist`: pasted playlist URL — `uploader · title · 共 N 个视频`.
   * - `channel-tab`: channel video tab — `共 N 个视频` / `已加载 N 个视频`.
   * - `channel-playlist`: playlist opened inside the channel's playlists tab —
   *   a back link plus `title · 共 N 个视频`.
   */
  header: YoutubeVideoPanelHeader;
  /** Title shown while a channel playlist's first page is still loading. */
  fallbackTitle?: string;
  onBackToPlaylists?: () => void;
  /** Reports the list's uploader (channel display name) on every page response. */
  onUploader?: (uploader: string) => void;
  active?: boolean;
  onEnqueued: (count: number) => void;
}

/**
 * One video collection page: loading, paging, per-row selection, the batch
 * dialog and its summary. Remounts per list identity (the parent keys it), so
 * selection and pagination reset whenever the list changes.
 */
export function YoutubeVideoPanel({
  url,
  header,
  fallbackTitle,
  onBackToPlaylists,
  onUploader,
  active = true,
  onEnqueued,
}: YoutubeVideoPanelProps) {
  const [title, setTitle] = useState("");
  const [uploader, setUploader] = useState("");
  const [items, setItems] = useState<YoutubeVideoItem[]>([]);
  const [total, setTotal] = useState<number | null>(null);
  const [hasMore, setHasMore] = useState(false);
  const [loading, setLoading] = useState(true);
  const [moreLoading, setMoreLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [moreError, setMoreError] = useState<string | null>(null);
  const [selected, setSelected] = useState<Map<string, YoutubeVideoItem>>(
    new Map(),
  );
  const selectedRef = useRef(selected);
  selectedRef.current = selected;
  const [dialogOpen, setDialogOpen] = useState(false);
  const [enqueueError, setEnqueueError] = useState<string | null>(null);
  const [selectionNotice, setSelectionNotice] = useState<string | null>(null);
  const [summary, setSummary] = useState<string | null>(null);
  const [failedItems, setFailedItems] = useState<
    { video_id: string; error: string }[]
  >([]);
  const requestIdRef = useRef(0);
  const inFlightRef = useRef(false);
  const pageRef = useRef(1);
  const failedReqRef = useRef<{ page: number; append: boolean }>({
    page: 1,
    append: false,
  });
  const selectAllRef = useRef<HTMLInputElement>(null);
  const summaryRef = useRef<HTMLParagraphElement>(null);
  const enqueueErrorRef = useRef<HTMLParagraphElement>(null);
  const titleRef = useRef<HTMLHeadingElement>(null);
  const errorRef = useRef<HTMLParagraphElement>(null);
  // A retry unmounts its button with the alert. The heading takes focus
  // where it is rendered; a first-page failure hides it, so the settled
  // request's alert or heading takes focus instead, unless focus moved on.
  const pendingRetryFocusRef = useRef(false);
  // Set when clearing the selection unmounts a batch bar that holds focus;
  // the summary takes focus once it commits.
  const pendingSummaryFocusRef = useRef(false);
  const onUploaderRef = useRef(onUploader);
  onUploaderRef.current = onUploader;

  const loadPage = useCallback(
    async (page: number, append: boolean) => {
      if (inFlightRef.current) return;
      inFlightRef.current = true;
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
        const result = await api.youtubeListVideos(url, page, backendRequestId);
        if (requestIdRef.current !== requestId) return;
        pageRef.current = page;
        setError(null);
        setTitle(result.title);
        // An appended page may omit the channel header; keep the name the
        // first page resolved so the header and batch uploader stay usable.
        if (result.uploader) {
          setUploader(result.uploader);
          onUploaderRef.current?.(result.uploader);
        }
        setTotal(result.total);
        setHasMore(result.has_more);
        setItems((prev) => {
          if (!append) return result.items;
          const seen = new Set(prev.map((item) => item.video_id));
          return [
            ...prev,
            ...result.items.filter((item) => !seen.has(item.video_id)),
          ];
        });
      } catch (err) {
        if (requestIdRef.current !== requestId) return;
        failedReqRef.current = { page, append };
        const message = toErrorMessage(err);
        if (append) {
          setMoreError(message);
        } else {
          setError(message);
        }
      } finally {
        if (requestIdRef.current === requestId) {
          inFlightRef.current = false;
          setLoading(false);
          setMoreLoading(false);
        }
      }
    },
    [url],
  );

  function updateSelected(
    next: Map<string, YoutubeVideoItem>,
    limited: boolean,
  ) {
    selectedRef.current = next;
    setSelected(next);
    setSelectionNotice(limited ? SELECTION_LIMIT_MESSAGE : null);
  }

  useEffect(() => {
    pageRef.current = 1;
    setTitle("");
    setUploader("");
    setItems([]);
    setTotal(null);
    setHasMore(false);
    setError(null);
    setMoreError(null);
    setEnqueueError(null);
    setSelectionNotice(null);
    selectedRef.current = new Map();
    setSelected(new Map());
    setSummary(null);
    setFailedItems([]);
    setDialogOpen(false);
    inFlightRef.current = false;
    void loadPage(1, false);
    return () => {
      // Invalidate any in-flight page response when the list changes.
      requestIdRef.current += 1;
      inFlightRef.current = false;
    };
  }, [url, loadPage]);

  useEffect(() => {
    if (!active) {
      setDialogOpen(false);
    }
  }, [active]);

  function toggleSelect(item: YoutubeVideoItem) {
    const result = toggleCollectionSelection(selectedRef.current, item);
    updateSelected(result.selected, result.limited);
  }

  function toggleSelectVisible() {
    const result = toggleVisibleCollectionSelection(
      selectedRef.current,
      items,
    );
    updateSelected(result.selected, result.limited);
  }

  async function handleBatchSubmit(formatId: string, audioFormat: string | null) {
    setDialogOpen(false);
    setSummary(null);
    setEnqueueError(null);
    setSelectionNotice(null);
    setFailedItems([]);
    try {
      const result = await api.youtubeEnqueueBatch({
        items: [...selectedRef.current.values()].map((item) => ({
          video_id: item.video_id,
          title: item.title,
          cover: item.cover,
          duration_secs: item.duration_secs,
          uploader: item.uploader,
        })),
        format_id: formatId,
        audio_format: audioFormat,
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
      updateSelected(new Map(), false);
      onEnqueued(result.enqueued);
    } catch (err) {
      setEnqueueError(toErrorMessage(err));
    }
  }

  const allVisibleSelected =
    items.length > 0 && items.every((item) => selected.has(item.video_id));

  useEffect(() => {
    const pendingFocus = pendingSummaryFocusRef.current;
    pendingSummaryFocusRef.current = false;
    if (!summary) return;
    summaryRef.current?.scrollIntoView({ block: "nearest" });
    if (pendingFocus) summaryRef.current?.focus({ preventScroll: true });
  }, [summary]);

  useEffect(() => {
    enqueueErrorRef.current?.scrollIntoView({ block: "nearest" });
  }, [enqueueError]);

  useEffect(() => {
    if (selectAllRef.current) {
      selectAllRef.current.indeterminate =
        selected.size > 0 && !allVisibleSelected;
    }
  }, [selected, allVisibleSelected]);

  const countLabel =
    total !== null ? `共 ${total} 个视频` : `已加载 ${items.length} 个视频`;
  const headerTitle = [uploader, title].filter(Boolean).join(" · ");
  // Every header waits for a first successful page: while the first request
  // is in flight or has failed, "已加载 0 个视频" would misread as an empty list.
  const showCount =
    items.length > 0 || total !== null || (!loading && !error);
  const playlistHeading = [
    title || fallbackTitle,
    showCount ? countLabel : "",
  ]
    .filter(Boolean)
    .join(" · ");

  function retryFailedRequest() {
    if (titleRef.current === null) {
      pendingRetryFocusRef.current = true;
    } else {
      titleRef.current.focus({ preventScroll: true });
    }
    const failed = failedReqRef.current;
    void loadPage(failed.page, failed.append);
  }

  useLayoutEffect(() => {
    if (loading) return;
    const takeFocus = settledRequestTakesFocus(
      pendingRetryFocusRef.current,
      document.hasFocus(),
      document.activeElement,
      document.body,
      document.documentElement,
    );
    pendingRetryFocusRef.current = false;
    if (takeFocus) {
      (error ? errorRef.current : titleRef.current)?.focus({
        preventScroll: true,
      });
    }
  }, [loading, error]);

  // The hand-off waits for a request that may take long: a pointer or key
  // press anywhere, or the document losing focus, is the user moving on and
  // ends it, so the settled request never pulls focus back. The listeners
  // live only while the armed request is in flight.
  useEffect(() => {
    if (!pendingRetryFocusRef.current || !loading) return;
    const onInteract = (event: Event) => {
      if (endsPendingFocus(event.type)) {
        pendingRetryFocusRef.current = false;
      }
    };
    document.addEventListener("pointerdown", onInteract, true);
    document.addEventListener("keydown", onInteract, true);
    window.addEventListener("blur", onInteract);
    return () => {
      document.removeEventListener("pointerdown", onInteract, true);
      document.removeEventListener("keydown", onInteract, true);
      window.removeEventListener("blur", onInteract);
    };
  }, [loading, error]);

  /** Clearing the selection unmounts the bar it sits in: the list head's
  * select-all takes its focus before the clear removes the focused button. */
  function clearSelectionFromBar() {
    if (isFocusInBatchBar(document.activeElement)) {
      selectAllRef.current?.focus({ preventScroll: true });
    }
    updateSelected(new Map(), false);
  }

  return (
    <>
      {header === "channel-tab" ? (
        showCount ? (
          <div className="space-header">
            <h2 className="page-title" tabIndex={-1} ref={titleRef}>{countLabel}</h2>
          </div>
        ) : null
      ) : header === "channel-playlist" ? (
        <div className="space-header pl-title-row">
          <button
            type="button"
            className="pl-back"
            data-action="youtube-back-to-playlists"
            onClick={onBackToPlaylists}
          >
            <ChevronLeft size={15} strokeWidth={1.8} aria-hidden="true" />
            返回播放列表
          </button>
          <h2 className="page-title" tabIndex={-1} ref={titleRef}>{playlistHeading}</h2>
        </div>
      ) : headerTitle || showCount ? (
        <div className="space-header">
          <h2 className="page-title" tabIndex={-1} ref={titleRef}>
            {[headerTitle, showCount ? countLabel : ""]
              .filter(Boolean)
              .join(" · ")}
          </h2>
        </div>
      ) : null}

      {loading && (
        <p className="loading-text" role="status">
          正在获取视频列表…
        </p>
      )}
      {error && (
        <p className="url-hint error" role="alert" tabIndex={-1} ref={errorRef}>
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
      {!loading && !error && items.length === 0 && (
        <p className="queue-empty">该播放列表/频道暂无可下载视频</p>
      )}

      {items.length > 0 && (
        <ul className="space-list">
          <li className="space-row space-row-head">
            <label className="space-select-all">
              <input
                ref={selectAllRef}
                type="checkbox"
                checked={allVisibleSelected}
                onChange={toggleSelectVisible}
              />
              全选（已加载 {items.length} 项）
            </label>
          </li>
          {items.map((item) => (
            <li
              key={item.video_id}
              className={
                selected.has(item.video_id) ? "space-row selected" : "space-row"
              }
              data-action="youtube-collection-row"
              onClick={() => toggleSelect(item)}
            >
              <input
                type="checkbox"
                aria-label={
                  item.title ? `选择 ${item.title}` : `选择 ${item.video_id}`
                }
                checked={selected.has(item.video_id)}
                onChange={() => toggleSelect(item)}
                onClick={(e) => e.stopPropagation()}
              />
              <CoverThumb src={item.cover} />
              <div className="space-row-main">
                <p className="space-title">{item.title}</p>
                <p className="space-meta">
                  <span>{formatDuration(item.duration_secs ?? 0)}</span>
                  {item.uploader && item.uploader !== uploader && (
                    <span>{item.uploader}</span>
                  )}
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
            onClick={() => void loadPage(pageRef.current + 1, true)}
          >
            {moreLoading
              ? "加载中…"
              : `加载更多（已加载 ${items.length}${
                  total !== null ? `/${total}` : ""
                }）`}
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
              <button
                type="button"
                className="btn btn-sm"
                onClick={clearSelectionFromBar}
              >
                清空选择
              </button>
              <button
                type="button"
                className="btn btn-primary"
                data-action="youtube-batch-download"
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
            {failedItems.map((failed) => (
              <li key={failed.video_id}>
                {failed.video_id}：{failed.error}
              </li>
            ))}
          </ul>
        </details>
      )}

      <BatchFormatDialog
        open={dialogOpen && active}
        count={selected.size}
        allowFlac={false}
        onCancel={() => setDialogOpen(false)}
        onSubmit={(formatId, audioFormat) =>
          void handleBatchSubmit(formatId, audioFormat)
        }
      />

      <BackToTopButton active={active} lifted={selected.size > 0} />
    </>
  );
}
