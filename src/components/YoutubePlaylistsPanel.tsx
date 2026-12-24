import { useCallback, useEffect, useRef, useState } from "react";
import { ChevronRight } from "lucide-react";
import { toErrorMessage } from "../lib/asyncAction";
import { api } from "../lib/tauri";
import { channelTabUrl } from "../lib/youtubeChannel";
import type { YoutubePlaylistItem } from "../types";
import { BackToTopButton } from "./BackToTopButton";
import { CoverThumb } from "./CoverThumb";

interface YoutubePlaylistsPanelProps {
  /** Backend-normalized channel identifier (`@handle`, `UC…`, `c/…`, `user/…`). */
  channel: string;
  active?: boolean;
  onOpen: (playlist: YoutubePlaylistItem) => void;
  /** Reports the channel's display name from each page response. */
  onUploader?: (uploader: string) => void;
}

/**
 * One page-at-a-time listing of a channel's `/playlists` tab: playlist
 * references (cover, title, list id) that drill into the existing video list.
 * Paging mirrors the video panel (50 per page, manual load-more, stale
 * responses dropped by request id).
 */
export function YoutubePlaylistsPanel({
  channel,
  active = true,
  onOpen,
  onUploader,
}: YoutubePlaylistsPanelProps) {
  const [items, setItems] = useState<YoutubePlaylistItem[]>([]);
  const [total, setTotal] = useState<number | null>(null);
  const [hasMore, setHasMore] = useState(false);
  const [loading, setLoading] = useState(true);
  const [moreLoading, setMoreLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [moreError, setMoreError] = useState<string | null>(null);
  const requestIdRef = useRef(0);
  const inFlightRef = useRef(false);
  const pageRef = useRef(1);
  const failedReqRef = useRef<{ page: number; append: boolean }>({
    page: 1,
    append: false,
  });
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
        const result = await api.youtubeListPlaylists(
          channelTabUrl(channel, "playlists"),
          page,
          backendRequestId,
        );
        if (requestIdRef.current !== requestId) return;
        pageRef.current = page;
        setError(null);
        if (result.uploader) {
          onUploaderRef.current?.(result.uploader);
        }
        setTotal(result.total);
        setHasMore(result.has_more);
        setItems((prev) => {
          if (!append) return result.items;
          const seen = new Set(prev.map((item) => item.list_id));
          return [
            ...prev,
            ...result.items.filter((item) => !seen.has(item.list_id)),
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
    [channel],
  );

  useEffect(() => {
    pageRef.current = 1;
    setItems([]);
    setTotal(null);
    setHasMore(false);
    setError(null);
    setMoreError(null);
    inFlightRef.current = false;
    void loadPage(1, false);
    return () => {
      // Invalidate any in-flight page response when the panel unmounts.
      requestIdRef.current += 1;
      inFlightRef.current = false;
    };
  }, [loadPage]);

  // First load must settle before showing a count: while the request is in
  // flight or has failed, "已加载 0 个播放列表" would misread as an empty tab.
  const showCount =
    items.length > 0 || total !== null || (!loading && !error);

  function retryFailedRequest() {
    const failed = failedReqRef.current;
    void loadPage(failed.page, failed.append);
  }

  return (
    <>
      {showCount && (
        <div className="space-header">
          <h2 className="page-title" tabIndex={-1}>
            {total !== null
              ? `共 ${total} 个播放列表`
              : `已加载 ${items.length} 个播放列表`}
          </h2>
        </div>
      )}

      {loading && (
        <p className="loading-text" role="status">
          正在获取播放列表…
        </p>
      )}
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
      {!loading && !error && items.length === 0 && !hasMore && (
        <p className="queue-empty">该频道暂无播放列表</p>
      )}

      {items.length > 0 && (
        <ul className="space-list">
          {items.map((item) => (
            <li key={item.list_id}>
              <button
                type="button"
                className="space-row space-row-button"
                data-action="youtube-playlist-row"
                onClick={() => onOpen(item)}
              >
                <CoverThumb src={item.cover} />
                <span className="space-row-main">
                  <span className="space-title">{item.title}</span>
                  <span className="space-meta">
                    <span>播放列表</span>
                  </span>
                </span>
                <span className="pl-chev" aria-hidden="true">
                  <ChevronRight size={16} strokeWidth={1.8} />
                </span>
              </button>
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

      <BackToTopButton active={active} />
    </>
  );
}
