import { useCallback, useEffect, useRef, useState } from "react";
import { Search } from "lucide-react";
import { useBilibiliSelection } from "../hooks/useBilibiliSelection";
import { toErrorMessage } from "../lib/asyncAction";
import {
  FAVORITE_PAGE_REQUEST_GAP_MS,
  isAuthExpiredError,
  validateFavoriteKeyword,
  type FavoriteOrder,
} from "../lib/bilibiliFavorites";
import { formatDate, formatDuration, formatPlayCount } from "../lib/spaceFormat";
import { api } from "../lib/tauri";
import type { CollectionVideoItem, FavoriteFolder } from "../types";
import { BatchFormatDialog } from "./BatchFormatDialog";

interface BilibiliFavoritesViewProps {
  active?: boolean;
  onEnqueued: (count: number) => void;
  onAuthInvalid: () => void;
}

export function BilibiliFavoritesView({
  active = true,
  onEnqueued,
  onAuthInvalid,
}: BilibiliFavoritesViewProps) {
  const [folders, setFolders] = useState<FavoriteFolder[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [selectedFolder, setSelectedFolder] = useState<FavoriteFolder | null>(
    null,
  );
  const requestIdRef = useRef(0);
  // Shared pacing clock: leaving a folder and entering another must not reset
  // the >=300ms gap between consecutive resource-list requests.
  const pacingRef = useRef({ lastRequestAt: 0 });

  const loadFolders = useCallback(async () => {
    const requestId = requestIdRef.current + 1;
    requestIdRef.current = requestId;
    setLoading(true);
    setError(null);
    try {
      const list = await api.bilibiliFavoritesFolders();
      if (requestIdRef.current !== requestId) return;
      setFolders(list);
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
  }, [onAuthInvalid]);

  useEffect(() => {
    void loadFolders();
    return () => {
      requestIdRef.current += 1;
    };
  }, [loadFolders]);

  if (selectedFolder) {
    return (
      <FavoriteFolderDetail
        key={selectedFolder.id}
        folder={selectedFolder}
        active={active}
        pacingRef={pacingRef}
        onBack={() => setSelectedFolder(null)}
        onEnqueued={onEnqueued}
        onAuthInvalid={onAuthInvalid}
      />
    );
  }

  return (
    <div className="space-list-block">
      <div className="space-header">
        <h2 className="page-title">收藏夹</h2>
      </div>

      {loading && (
        <p className="loading-text" role="status">
          正在获取收藏夹…
        </p>
      )}
      {error && (
        <p className="url-hint error" role="alert">
          {error}
          <button
            type="button"
            className="btn btn-sm"
            style={{ marginLeft: "0.5rem" }}
            onClick={() => void loadFolders()}
          >
            重试
          </button>
        </p>
      )}
      {!loading && !error && folders.length === 0 && (
        <p className="queue-empty">暂无收藏夹</p>
      )}

      {folders.length > 0 && (
        <ul className="space-list">
          {folders.map((folder) => (
            <li
              key={folder.id}
              className="space-row"
              data-action="favorite-folder-row"
              role="button"
              tabIndex={0}
              onClick={() => setSelectedFolder(folder)}
              onKeyDown={(event) => {
                if (event.key === "Enter" || event.key === " ") {
                  event.preventDefault();
                  setSelectedFolder(folder);
                }
              }}
            >
              {folder.cover && (
                <img
                  className="space-thumb"
                  src={folder.cover}
                  alt=""
                  loading="lazy"
                />
              )}
              <div className="space-row-main">
                <p className="space-title">
                  {folder.title || "未命名收藏夹"}
                </p>
                <p className="space-meta">
                  <span>{folder.media_count} 个视频</span>
                  {folder.is_private && <span>私密</span>}
                </p>
              </div>
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}

interface FavoriteFolderDetailProps {
  folder: FavoriteFolder;
  active: boolean;
  pacingRef: { current: { lastRequestAt: number } };
  onBack: () => void;
  onEnqueued: (count: number) => void;
  onAuthInvalid: () => void;
}

function FavoriteFolderDetail({
  folder,
  active,
  pacingRef,
  onBack,
  onEnqueued,
  onAuthInvalid,
}: FavoriteFolderDetailProps) {
  const [items, setItems] = useState<CollectionVideoItem[]>([]);
  const [folderTotal, setFolderTotal] = useState(folder.media_count);
  const [hasMore, setHasMore] = useState(false);
  const [limitReached, setLimitReached] = useState(false);
  const [skippedTotal, setSkippedTotal] = useState(0);
  const [order, setOrder] = useState<FavoriteOrder>("mtime");
  const [keyword, setKeyword] = useState("");
  const [searchInput, setSearchInput] = useState("");
  const [searchError, setSearchError] = useState<string | null>(null);
  const [loading, setLoading] = useState(true);
  const [moreLoading, setMoreLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [dialogOpen, setDialogOpen] = useState(false);
  const [enqueueError, setEnqueueError] = useState<string | null>(null);
  const [summary, setSummary] = useState<string | null>(null);
  const [failedItems, setFailedItems] = useState<
    { bvid: string; error: string }[]
  >([]);
  const requestIdRef = useRef(0);
  const inFlightRef = useRef(false);
  const pageRef = useRef(1);
  const failedReqRef = useRef<{ pn: number; append: boolean }>({
    pn: 1,
    append: false,
  });
  const summaryRef = useRef<HTMLParagraphElement>(null);
  const enqueueErrorRef = useRef<HTMLParagraphElement>(null);
  const selectionNoticeRef = useRef<HTMLParagraphElement>(null);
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
    async (pn: number, append: boolean, kw: string, ord: FavoriteOrder) => {
      if (inFlightRef.current) return;
      inFlightRef.current = true;
      const requestId = requestIdRef.current + 1;
      requestIdRef.current = requestId;
      setError(null);
      if (append) {
        setMoreLoading(true);
      } else {
        setLoading(true);
      }
      try {
        const wait =
          FAVORITE_PAGE_REQUEST_GAP_MS -
          (Date.now() - pacingRef.current.lastRequestAt);
        if (wait > 0) {
          await new Promise<void>((resolve) => setTimeout(resolve, wait));
        }
        if (requestIdRef.current !== requestId) return;
        pacingRef.current.lastRequestAt = Date.now();
        const page = await api.bilibiliFavoriteVideos(
          folder.id,
          pn,
          ord,
          kw,
        );
        if (requestIdRef.current !== requestId) return;
        pageRef.current = pn;
        setItems((prev) => {
          if (!append) return page.items;
          const seen = new Set(prev.map((item) => item.bvid));
          return [
            ...prev,
            ...page.items.filter((item) => !seen.has(item.bvid)),
          ];
        });
        setFolderTotal((prev) =>
          page.folder_total > 0 ? page.folder_total : prev,
        );
        setHasMore(page.has_more);
        setLimitReached(page.limit_reached);
        setSkippedTotal((prev) =>
          append ? prev + page.skipped_count : page.skipped_count,
        );
      } catch (err) {
        if (requestIdRef.current !== requestId) return;
        const message = toErrorMessage(err);
        if (isAuthExpiredError(err)) {
          onAuthInvalid();
          return;
        }
        failedReqRef.current = { pn, append };
        setError(message);
      } finally {
        if (requestIdRef.current === requestId) {
          inFlightRef.current = false;
          setLoading(false);
          setMoreLoading(false);
        }
      }
    },
    [folder.id, onAuthInvalid],
  );

  useEffect(() => {
    pageRef.current = 1;
    setItems([]);
    setFolderTotal(folder.media_count);
    setHasMore(false);
    setLimitReached(false);
    setSkippedTotal(0);
    setError(null);
    setSummary(null);
    setEnqueueError(null);
    setFailedItems([]);
    setDialogOpen(false);
    updateSelected(new Map(), false);
    void loadPage(1, false, keyword, order);
    return () => {
      requestIdRef.current += 1;
      inFlightRef.current = false;
    };
  }, [loadPage, keyword, order, updateSelected, folder.media_count]);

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

  function submitSearch(value: string) {
    const result = validateFavoriteKeyword(value);
    if (!result.ok) {
      setSearchError(result.message);
      return;
    }
    setSearchError(null);
    setKeyword(result.keyword);
  }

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

  const totalLabel = `已加载 ${items.length} 项 / 收藏夹共 ${folderTotal} 项${
    keyword ? "（当前为关键词筛选结果）" : ""
  }`;

  return (
    <div className="space-list-block">
      <div className="space-header favorites-header">
        <button
          type="button"
          className="btn btn-sm"
          data-action="favorites-back"
          onClick={onBack}
        >
          返回收藏夹
        </button>
        <h2 className="page-title">{folder.title || "未命名收藏夹"}</h2>
      </div>
      <p className="url-hint">{totalLabel}</p>

      <div className="space-toolbar">
        <div className="segmented" role="group" aria-label="排序">
          {(["mtime", "view"] as const).map((value) => (
            <button
              key={value}
              type="button"
              className={order === value ? "segment-item on" : "segment-item"}
              aria-pressed={order === value}
              onClick={() => setOrder(value)}
            >
              {value === "mtime" ? "最近收藏" : "最多播放"}
            </button>
          ))}
        </div>
        <div className="space-search-wrap">
          <Search size={14} strokeWidth={2} className="space-search-icon" />
          <input
            className="space-search"
            type="search"
            placeholder="收藏夹内搜索…（回车触发）"
            value={searchInput}
            onChange={(event) => {
              setSearchInput(event.target.value);
              setSearchError(null);
            }}
            onKeyDown={(event) => {
              if (event.key === "Enter") submitSearch(event.currentTarget.value);
            }}
          />
        </div>
      </div>
      {searchError && (
        <p className="url-hint error" role="alert">
          {searchError}
        </p>
      )}

      {skippedTotal > 0 && (
        <p className="url-hint" role="status">
          已跳过 {skippedTotal} 项非视频或已失效内容
        </p>
      )}
      {limitReached && (
        <p className="url-hint" role="status">
          已加载到 100 页上限，结果可能不完整
        </p>
      )}

      {loading && (
        <p className="loading-text" role="status">
          正在获取收藏夹视频…
        </p>
      )}
      {error && (
        <p className="url-hint error" role="alert">
          {error}
          <button
            type="button"
            className="btn btn-sm"
            style={{ marginLeft: "0.5rem" }}
            onClick={() => {
              const failed = failedReqRef.current;
              void loadPage(failed.pn, failed.append, keyword, order);
            }}
          >
            重试
          </button>
        </p>
      )}
      {!loading && !error && items.length === 0 && !keyword && (
        <p className="queue-empty">该收藏夹暂无可下载视频</p>
      )}
      {!loading && !error && items.length === 0 && keyword && (
        <p className="queue-empty">
          没有匹配「{keyword}」的视频
          <button
            type="button"
            className="btn btn-sm"
            style={{ marginLeft: "0.5rem" }}
            onClick={() => {
              setKeyword("");
              setSearchInput("");
              setSearchError(null);
            }}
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
              className={
                selected.has(item.bvid) ? "space-row selected" : "space-row"
              }
              data-action="favorite-video-row"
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

      {!loading && !error && hasMore && (
        <div className="space-more">
          <button
            type="button"
            className="btn"
            data-action="favorites-load-more"
            disabled={moreLoading}
            onClick={() =>
              void loadPage(pageRef.current + 1, true, keyword, order)
            }
          >
            {moreLoading ? "加载中…" : `加载更多（已加载 ${items.length}）`}
          </button>
        </div>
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
                data-action="favorites-batch-download"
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
