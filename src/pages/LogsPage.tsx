import { useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import { ArrowDownToLine, ChevronDown, FolderOpen, RefreshCw } from "lucide-react";
import { toast } from "sonner";
import { api } from "../lib/tauri";
import { withToast, toErrorMessage } from "../lib/asyncAction";
import { formatBytes } from "../lib/format";
import { logTimeLabel, parseLogLine } from "../lib/activityLog";
import { ConfirmDialog } from "../components/ConfirmDialog";
import { IconButton } from "../components/IconButton";
import { usePageContentReady } from "../components/PageTransition";
import type { LogFileInfo } from "../types";

interface LoadedLogTail {
  /** File the lines were read from; a response for another file never renders. */
  file: string;
  lines: string[];
}

const NO_LINES: string[] = [];

export function LogsPage() {
  const [dir, setDir] = useState("");
  const [files, setFiles] = useState<LogFileInfo[]>([]);
  const [selected, setSelected] = useState("");
  const [tail, setTail] = useState<LoadedLogTail | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [confirmOpen, setConfirmOpen] = useState(false);
  const [clearing, setClearing] = useState(false);
  const [refreshTick, setRefreshTick] = useState(0);
  const logViewRef = useRef<HTMLDivElement>(null);
  const clearButtonRef = useRef<HTMLButtonElement>(null);
  const [showJumpToBottom, setShowJumpToBottom] = useState(false);

  // A switch drops the previous file's lines in the same render; the tail
  // request for `selected` fills them once it lands.
  const lines =
    tail !== null && tail.file === selected ? tail.lines : NO_LINES;
  const loadingTail =
    selected !== "" && (tail === null || tail.file !== selected);

  // The page mounts with an empty toolbar; signal the scroll-restore owner
  // only once the file list and the selected tail have actually committed.
  const markPageContentReady = usePageContentReady();
  useLayoutEffect(() => {
    if (!loadingTail && (selected !== "" || dir !== "")) {
      markPageContentReady();
    }
  }, [dir, loadingTail, markPageContentReady, selected]);

  const refresh = useCallback(async () => {
    try {
      const [logDir, list] = await api.listLogFiles();
      setDir(logDir);
      setFiles(list);
      setSelected((prev) =>
        list.some((f) => f.name === prev) ? prev : (list[0]?.name ?? ""),
      );
      setRefreshTick((t) => t + 1);
      setError(null);
    } catch (err) {
      setError(toErrorMessage(err));
    }
  }, []);

  useEffect(() => {
    void refresh();
  }, [refresh]);

  // The jump button floats over the log tail; recompute on scroll and again
  // whenever the line list changes, or a refresh would leave a stale button.
  const SCROLL_BOTTOM_THRESHOLD_PX = 96;
  const updateJumpVisibility = useCallback(() => {
    const el = logViewRef.current;
    if (!el) {
      return;
    }
    setShowJumpToBottom(
      el.scrollHeight - el.scrollTop - el.clientHeight > SCROLL_BOTTOM_THRESHOLD_PX,
    );
  }, []);

  useEffect(() => {
    updateJumpVisibility();
  }, [lines, updateJumpVisibility]);

  // A resize changes clientHeight without firing scroll; recompute or the
  // button goes stale until the next scroll or line change.
  useEffect(() => {
    const el = logViewRef.current;
    if (!el || typeof ResizeObserver === "undefined") {
      return;
    }
    const observer = new ResizeObserver(() => updateJumpVisibility());
    observer.observe(el);
    return () => observer.disconnect();
  }, [updateJumpVisibility]);

  function scrollToBottom() {
    const el = logViewRef.current;
    if (!el) {
      return;
    }
    el.scrollTop = el.scrollHeight;
    setShowJumpToBottom(false);
  }

  useEffect(() => {
    if (!selected) {
      setTail(null);
      return;
    }
    let cancelled = false;
    api
      .readLogTail(selected)
      .then((next) => {
        if (!cancelled) setTail({ file: selected, lines: next });
      })
      .catch((err) => {
        if (!cancelled) {
          setError(toErrorMessage(err));
          setTail({ file: selected, lines: NO_LINES });
        }
      });
    return () => {
      cancelled = true;
    };
  }, [selected, refreshTick]);

  async function handleClear() {
    setClearing(true);
    try {
      await api.clearLogs();
      setConfirmOpen(false);
      await refresh();
    } catch (err) {
      setError(toErrorMessage(err));
    } finally {
      setClearing(false);
    }
  }

  return (
    <div className="logs-page">
      <div className="logs-head">
        <div className="logs-head-main">
          <h2 className="logs-title">日志</h2>
          <p className="logs-sub">本地操作日志 · 只保存在本机</p>
        </div>
        <div className="logs-actions">
          <button
            type="button"
            className="btn btn-outline"
            data-action="open-log-dir"
            disabled={!dir}
            onClick={() =>
              void withToast(
                () => api.openPath(dir),
                (message) => toast.error(message),
              )
            }
          >
            <FolderOpen size={14} strokeWidth={2} />
            打开日志目录
          </button>
          <button
            type="button"
            className="btn btn-ghost danger"
            data-action="clear-logs"
            ref={clearButtonRef}
            disabled={files.length === 0}
            onClick={() => setConfirmOpen(true)}
          >
            清空日志
          </button>
        </div>
      </div>
      {error && <p className="url-hint error">无法读取日志：{error}</p>}
      <div className="logs-toolbar">
        <label className="logs-file-picker">
          <select
            id="log-file-select"
            className="log-file-select"
            aria-label="日志文件"
            value={selected}
            disabled={files.length === 0}
            onChange={(e) => setSelected(e.target.value)}
          >
            {files.length === 0 ? (
              <option value="">暂无日志文件</option>
            ) : (
              files.map((f) => (
                <option key={f.name} value={f.name}>
                  {f.name}（{formatBytes(f.size)}）
                </option>
              ))
            )}
          </select>
          <ChevronDown size={14} strokeWidth={2} aria-hidden="true" />
        </label>
        <div className="logs-toolbar-meta">
          {selected && !loadingTail && (
            <span
              className="logs-line-count"
              title="仅显示日志末尾，较早的行可能已被截断"
            >
              最近 {lines.length} 行
            </span>
          )}
          <IconButton
            icon={RefreshCw}
            label="刷新"
            action="refresh-logs"
            onClick={() => void refresh()}
          />
        </div>
      </div>
      <section className="logs-viewer">
        <div className="log-view" ref={logViewRef} onScroll={updateJumpVisibility}>
          {loadingTail ? (
            <p className="logs-viewer-empty">加载中…</p>
          ) : lines.length === 0 ? (
            <p className="logs-viewer-empty">
              {selected ? "该文件暂无内容" : "暂无日志"}
            </p>
          ) : (
            lines.map((line, i) => {
              const parts = parseLogLine(line);
              if (!parts) {
                return (
                  <div key={i} className="log-line log-line-raw">
                    {line}
                  </div>
                );
              }
              const level = parts.level.toLowerCase();
              return (
                <div key={i} className={`log-line ${level}`}>
                  <span className="log-time" title={parts.timestamp}>
                    {logTimeLabel(parts.timestamp)}
                  </span>
                  <span className={`log-badge log-badge-${level}`}>
                    {parts.level}
                  </span>
                  <span className="log-msg" title={parts.message}>
                    {parts.message}
                  </span>
                </div>
              );
            })
          )}
        </div>
        {showJumpToBottom && (
          <button
            type="button"
            className="btn btn-sm logs-jump-bottom"
            data-action="logs-jump-bottom"
            onClick={scrollToBottom}
          >
            <ArrowDownToLine size={14} strokeWidth={2} />
            回到底部
          </button>
        )}
      </section>
      <ConfirmDialog
        open={confirmOpen}
        opener={clearButtonRef.current}
        title="清空全部日志？"
        message="将清空所有本地日志文件（包括今天），此操作不可撤销。"
        confirmLabel="清空"
        danger
        busy={clearing}
        onCancel={() => setConfirmOpen(false)}
        onConfirm={() => void handleClear()}
      />
    </div>
  );
}
