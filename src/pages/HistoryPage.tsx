import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { toErrorMessage } from "../lib/asyncAction";
import { createListenerBag } from "../lib/listenerBag";
import { loadJobsFromStore } from "../lib/jobListLoader";
import { toast } from "sonner";
import {
  ArrowDown,
  Check,
  Clock,
  FolderOpen,
  History as HistoryIcon,
  Play,
  RefreshCw,
  Search,
  Trash2,
  X,
} from "lucide-react";
import { ConfirmDialog } from "../components/ConfirmDialog";
import {
  DeleteConfirmDialog,
  type DeleteChoice,
} from "../components/DeleteConfirmDialog";
import { EmptyState } from "../components/EmptyState";
import { IconButton } from "../components/IconButton";
import { Segmented } from "../components/Segmented";
import { ThumbTile } from "../components/ThumbTile";
import { withToast } from "../lib/asyncAction";
import { cancelConfirmFor } from "../lib/cancelConfirm";
import {
  type DownloadProgressPayload,
  mergeJob,
} from "../lib/downloadProgress";
import { formatBytes } from "../lib/format";
import {
  historyVisibleJobs,
  filterHistoryJobs,
  type HistoryStatusFilter,
} from "../lib/historyFilter";
import { groupHistoryByDate } from "../lib/historyGroup";
import { pendingCancelStillCancelable } from "../lib/pendingCancel";
import { isActiveStatus } from "../lib/queueJobs";
import { api } from "../lib/tauri";
import type { DownloadJob, JobStatus } from "../types";

const STATUS_LABEL: Record<JobStatus, string> = {
  pending: "等待中",
  running: "下载中",
  done: "完成",
  failed: "失败",
  paused: "已暂停",
};

function parentDir(filePath: string): string {
  const normalized = filePath.replace(/\\/g, "/");
  const idx = normalized.lastIndexOf("/");
  return idx > 0 ? filePath.slice(0, idx) : filePath;
}

function jobLabel(job: DownloadJob): string {
  return job.page_index > 1 ? `${job.title} · P${job.page_index}` : job.title;
}

/// Rows per render batch for the finished list; 显示更多 widens by 200.
const HISTORY_RENDER_BATCH = 100;

interface HistoryPageProps {
  onJobsChanged?: () => void;
  onGoHome?: () => void;
}

export function HistoryPage({ onJobsChanged, onGoHome }: HistoryPageProps) {
  // History shows every status except paused (paused lives only in the
  // download queue); active jobs form their own pinned group.
  const [allJobs, setAllJobs] = useState<DownloadJob[]>([]);
  const [loading, setLoading] = useState(true);
  const [query, setQuery] = useState("");
  const [statusFilter, setStatusFilter] = useState<HistoryStatusFilter>("all");
  const [pendingDelete, setPendingDelete] = useState<DownloadJob | null>(null);
  const [pendingCancel, setPendingCancel] = useState<DownloadJob | null>(null);
  const [confirmClear, setConfirmClear] = useState(false);
  const [bulkBusy, setBulkBusy] = useState(false);
  const bulkBusyRef = useRef(false);
  const [loadError, setLoadError] = useState<string | null>(null);

  const loadJobs = useCallback(
    async (options: { force?: boolean } = {}) => {
      try {
        // The shared loader merges concurrent reloads (terminal-event
        // storms) into one list_jobs call; history keeps backend order.
        // Mutations pass force: true — a coalesced snapshot taken before
        // the mutation would hide restored rows.
        const list = await loadJobsFromStore(
          async () => api.listJobs(),
          options,
        );
        // Keep backend order (created_at DESC); no done/failed filtering here.
        setAllJobs(list);
        setLoadError(null);
      } catch (err) {
        // The persistent error state below replaces the old transient toast:
        // a failed load must not masquerade as an empty history.
        setLoadError(toErrorMessage(err));
      } finally {
        setLoading(false);
      }
    },
    [],
  );

  useEffect(() => {
    void loadJobs();
  }, [loadJobs]);

  // Retry resets the loading spinner first: clicks cannot stack concurrent
  // listJobs calls, and the error block hides while the retry is in flight.
  const retryLoadJobs = useCallback(() => {
    setLoading(true);
    void loadJobs();
  }, [loadJobs]);

  // Live progress keeps the pinned in-progress group current while the page is
  // open; terminal events also trigger a reload so completed rows pick up
  // persisted metadata (file size) that the event payload doesn't carry.
  useEffect(() => {
    const listeners = createListenerBag();

    void listen<DownloadProgressPayload>("download://progress", (event) => {
      const patch = event.payload;
      setAllJobs((prev) => {
        if (!prev.some((j) => j.id === patch.id)) {
          void loadJobs();
          return prev;
        }
        return prev.map((j) => (j.id === patch.id ? mergeJob(j, patch) : j));
      });
      if (patch.status === "done" || patch.status === "failed") {
        void loadJobs();
      }
    }).then(listeners.track);

    // An undo on one surface must refresh the other: restore emits this
    // event instead of relying on the deleting page still being mounted.
    void listen<string>("download://restored", () => {
      // A restore is a mutation (a row came back): force a fresh fetch.
      void loadJobs({ force: true });
    }).then(listeners.track);

    return () => {
      listeners.dispose();
    };
  }, [loadJobs]);

  // Live progress patches merge into `allJobs` while the cancel-confirm
  // dialog is open. Once the tracked job reaches a terminal state (or leaves
  // the list) its cancel is a no-op, so drop it instead of keeping stale copy.
  useEffect(() => {
    if (!pendingCancel) {
      return;
    }
    const live = allJobs.find((j) => j.id === pendingCancel.id);
    if (!pendingCancelStillCancelable(live)) {
      setPendingCancel(null);
    }
  }, [allJobs, pendingCancel]);

  const doneCount = allJobs.filter((j) => j.status === "done").length;
  const failedCount = allJobs.filter((j) => j.status === "failed").length;
  const finishedTotal = doneCount + failedCount;

  // Counts, segmented totals and empty states exclude paused: paused jobs are
  // visible and operable only in the download queue.
  const visibleJobs = useMemo(() => historyVisibleJobs(allJobs), [allJobs]);

  const activeJobs = allJobs.filter(
    (j) => j.status === "pending" || j.status === "running",
  );
  const finished = useMemo(
    () =>
      filterHistoryJobs(
        allJobs.filter((j) => j.status === "done" || j.status === "failed"),
        { query, status: statusFilter },
      ),
    [allJobs, query, statusFilter],
  );

  // The finished list can hold thousands of rows; render it in bounded
  // batches and let 显示更多 widen the window. Counts and segmented totals
  // above still read the full filtered list.
  const [renderLimit, setRenderLimit] = useState(HISTORY_RENDER_BATCH);

  // A filter change re-scopes the list from scratch; the window resets
  // during render — not in a late effect — so a keystroke after widening
  // never paints the full list again.
  const filterScope = `${query}\u0000${statusFilter}`;
  const prevScopeRef = useRef(filterScope);
  if (prevScopeRef.current !== filterScope) {
    prevScopeRef.current = filterScope;
    setRenderLimit(HISTORY_RENDER_BATCH);
  }

  const shownFinished = useMemo(
    () => finished.slice(0, renderLimit),
    [finished, renderLimit],
  );
  const hiddenCount = finished.length - shownFinished.length;
  const groups = useMemo(() => groupHistoryByDate(shownFinished), [shownFinished]);
  const showActive = activeJobs.length > 0 && statusFilter === "all";
  // History never lists paused rows (see historyVisibleJobs), so a cancellable
  // row here is always pending or running and both share one confirm copy.
  // Take it at one fixed status instead: the cancel entry point only ever
  // renders for those rows, and the paused-only copy stays in the lib for the
  // download queue.
  const cancelCopy = pendingCancel ? cancelConfirmFor("pending") : null;

  async function handleOpenFile(job: DownloadJob) {
    const path = job.output_path;
    if (!path) {
      return;
    }
    await withToast(
      () => api.openPath(path),
      (message) => toast.error(message),
    );
  }

  async function handleOpenFolder(job: DownloadJob) {
    const path = job.output_path;
    if (!path) {
      return;
    }
    await withToast(
      () => api.openPath(parentDir(path)),
      (message) => toast.error(message),
    );
  }

  async function handleCancel(id: string) {
    try {
      const updated = await api.cancelJob(id);
      setAllJobs((prev) =>
        prev.map((j) => (j.id === updated.id ? updated : j)),
      );
    } catch (err) {
      toast.error(toErrorMessage(err));
    }
  }

  async function handleRetry(job: DownloadJob) {
    try {
      const updated = await api.retryJob(job.id);
      // Map-replace only: the retried job turns pending and moves to the
      // pinned in-progress group instead of being filtered out.
      setAllJobs((prev) =>
        prev.map((j) => (j.id === updated.id ? updated : j)),
      );
      toast.success(`已重新入队：${jobLabel(job)}`);
      onJobsChanged?.();
    } catch (err) {
      toast.error(toErrorMessage(err));
    }
  }

  async function handleClearFinished() {
    if (bulkBusyRef.current) {
      return;
    }
    bulkBusyRef.current = true;
    setBulkBusy(true);
    try {
      await api.clearFinishedJobs();
      setConfirmClear(false);
      // The backend only clears done/failed; keep any active jobs in state.
      setAllJobs((prev) =>
        prev.filter((j) => isActiveStatus(j.status)),
      );
      toast.success("已清空历史记录");
      onJobsChanged?.();
    } catch (err) {
      setConfirmClear(false);
      toast.error(toErrorMessage(err));
    } finally {
      bulkBusyRef.current = false;
      setBulkBusy(false);
    }
  }

  async function applyDelete(job: DownloadJob, choice: DeleteChoice) {
    setPendingDelete(null);
    if (choice === "cancel") {
      return;
    }

    try {
      await api.deleteJob(job.id, choice === "record_and_file");
      setAllJobs((prev) => prev.filter((j) => j.id !== job.id));
      if (
        choice === "record" &&
        (job.status === "done" || job.status === "failed")
      ) {
        // Only a record-only delete of a terminal row is undoable; the
        // backend keeps the row for the undo window (RecentDeletedJobs,
        // TTL 60s, session-only).
        toast.success("已删除任务记录", {
          description: "本地文件不受影响",
          action: { label: "撤销", onClick: () => void undoDelete(job.id) },
          duration: 8000,
        });
      }
      onJobsChanged?.();
    } catch (err) {
      toast.error(toErrorMessage(err));
      await loadJobs({ force: true });
    }
  }

  async function undoDelete(id: string) {
    try {
      await api.restoreDeletedJob(id);
      toast.success("已恢复任务记录");
    } catch (err) {
      toast.error(toErrorMessage(err));
    } finally {
      await loadJobs({ force: true });
    }
  }

  function renderRow(job: DownloadJob, active: boolean) {
    const pct = Math.round(job.progress * 100);
    // The visible active chip is aria-hidden to avoid repeating the status,
    // so its percentage rides on the status badge's label instead.
    const statusLabel =
      job.status === "running"
        ? `${STATUS_LABEL[job.status]} ${pct}%`
        : STATUS_LABEL[job.status];
    const statusClass =
      job.status === "done"
        ? "done"
        : job.status === "failed"
          ? "failed"
          : "active";
    const statusIcon =
      job.status === "done" ? (
        <Check size={14} strokeWidth={2} />
      ) : job.status === "failed" ? (
        <X size={14} strokeWidth={2} />
      ) : job.status === "running" ? (
        <ArrowDown size={14} strokeWidth={2} />
      ) : (
        <Clock size={14} strokeWidth={2} />
      );
    return (
      <div className="history-row" key={job.id}>
        <span
          className={`h-status ${statusClass}`}
          role="img"
          aria-label={statusLabel}
          title={statusLabel}
        >
          {statusIcon}
        </span>
        <ThumbTile job={job} />
        <div className="history-row-main">
          <p className="history-row-title" title={jobLabel(job)}>{jobLabel(job)}</p>
          <p className="history-row-sub">
            {active && (
              <span className={`q-chip ${job.status}`} aria-hidden="true">
                {STATUS_LABEL[job.status]}
                {job.status === "running" && ` ${pct}%`}
              </span>
            )}
            {job.audio_format && (
              <span className="tag fmt">{job.audio_format.toUpperCase()}</span>
            )}
            {job.audio_format === "flac" && <span className="tag hires">Hi-Res</span>}
            {job.file_size && <span>{formatBytes(job.file_size)}</span>}
            {job.error && (
              <span className="history-row-err" title={job.error}>
                {job.error}
              </span>
            )}
          </p>
          {active && (
            <div className="progress">
              <span style={{ width: `${pct}%` }} />
            </div>
          )}
        </div>
        <div className="history-row-actions">
          {/* Cancel is wired for pending/running only: history never lists
              paused rows, and finished rows have nothing to cancel. */}
          {(job.status === "pending" || job.status === "running") && (
            <IconButton
              icon={X}
              label="取消"
              action="cancel-job"
              onClick={() => setPendingCancel(job)}
            />
          )}
          {job.status === "failed" && (
            <button
              type="button"
              className="btn btn-sm q-retry"
              data-action="retry-job"
              onClick={() => void handleRetry(job)}
            >
              <RefreshCw size={14} strokeWidth={2} />
              重试
            </button>
          )}
          {job.status === "done" && job.output_path && (
            <>
              <IconButton icon={Play} label="打开文件" action="open-file" onClick={() => void handleOpenFile(job)} />
              <IconButton icon={FolderOpen} label="打开文件夹" action="open-folder" onClick={() => void handleOpenFolder(job)} />
            </>
          )}
          <IconButton
            icon={Trash2}
            label="删除"
            danger
            action="delete-job"
            onClick={() => setPendingDelete(job)}
          />
        </div>
      </div>
    );
  }

  return (
    <div className="history-page">
      <div className="history-head">
        <div className="history-head-main">
          <h2 className="history-title">下载历史</h2>
          {visibleJobs.length > 0 && (
            <p className="history-count">{visibleJobs.length} 条记录</p>
          )}
        </div>
        {finishedTotal > 0 && (
          <button
            type="button"
            className="btn btn-ghost danger history-clear"
            data-action="clear-finished"
            disabled={bulkBusy}
            onClick={() => setConfirmClear(true)}
          >
            清空已完成
          </button>
        )}
      </div>

      <div className="history-toolbar">
        <div className="history-search">
          <Search size={15} strokeWidth={2} />
          <input
            type="search"
            aria-label="搜索历史"
            placeholder="搜索标题或文件名…"
            value={query}
            onChange={(e) => setQuery(e.target.value)}
          />
        </div>
        <Segmented
          options={[
            { value: "all", label: `全部 ${visibleJobs.length}` },
            { value: "done", label: `完成 ${doneCount}` },
            { value: "failed", label: `失败 ${failedCount}` },
          ]}
          value={statusFilter}
          ariaLabel="状态筛选"
          onChange={(v) => setStatusFilter(v)}
        />
      </div>

      {loading && <p className="queue-empty">加载中…</p>}

      {!loading && loadError &&
        (visibleJobs.length === 0 ? (
          <EmptyState
            icon={HistoryIcon}
            title="历史加载失败"
            desc={loadError}
            actionLabel="重试"
            onAction={retryLoadJobs}
          />
        ) : (
          <div className="queue-refresh-error">
            <p className="queue-error">列表刷新失败：{loadError}</p>
            <button
              type="button"
              className="btn-text queue-section-link"
              data-action="retry-load"
              onClick={retryLoadJobs}
            >
              重试
            </button>
          </div>
        ))}

      {!loading && visibleJobs.length === 0 && !loadError && (
        <EmptyState
          icon={HistoryIcon}
          title="还没有下载记录"
          desc="去主页粘贴一个 B 站链接试试"
          actionLabel="去主页"
          onAction={onGoHome}
        />
      )}

      {!loading &&
        visibleJobs.length > 0 &&
        !loadError &&
        !showActive &&
        groups.length === 0 && (
        <EmptyState icon={Search} title="没有匹配的记录" desc="换个关键词或清除筛选" />
      )}

      {showActive && (
        <section className="history-group">
          <p className="history-group-label">进行中</p>
          <div className="history-card">
            {activeJobs.map((job) => renderRow(job, true))}
          </div>
        </section>
      )}

      {groups.map((group) => (
        <section className="history-group" key={group.label}>
          <p className="history-group-label">{group.label}</p>
          <div className="history-card">
            {group.jobs.map((job) => renderRow(job, false))}
          </div>
        </section>
      ))}

      {!loading && hiddenCount > 0 && (
        <div className="history-more">
          <button
            type="button"
            className="btn btn-outline history-load-more"
            data-action="history-load-more"
            onClick={() => setRenderLimit((limit) => limit + 200)}
          >
            显示更多（还有 {hiddenCount} 条）
          </button>
        </div>
      )}

      <ConfirmDialog
        open={confirmClear}
        title="清空下载历史"
        message={`将清除 ${finishedTotal} 条历史记录。本地已下载的文件不会被删除。`}
        confirmLabel="清空"
        cancelLabel="关闭"
        danger
        busy={bulkBusy}
        onCancel={() => {
          if (!bulkBusy) setConfirmClear(false);
        }}
        onConfirm={() => void handleClearFinished()}
      />

      <ConfirmDialog
        open={pendingCancel !== null && cancelCopy !== null}
        title={cancelCopy?.title ?? ""}
        message={cancelCopy?.message ?? ""}
        confirmLabel={cancelCopy?.confirmLabel ?? "取消任务"}
        cancelLabel="关闭"
        danger
        onCancel={() => setPendingCancel(null)}
        onConfirm={() => {
          const job = pendingCancel;
          setPendingCancel(null);
          if (job) {
            void handleCancel(job.id);
          }
        }}
      />

      <DeleteConfirmDialog
        open={pendingDelete !== null}
        jobTitle={pendingDelete ? jobLabel(pendingDelete) : ""}
        filePath={pendingDelete?.output_path}
        note={
          pendingDelete && isActiveStatus(pendingDelete.status)
            ? "已下载的部分会被删除。"
            : null
        }
        onChoose={(choice) => {
          if (pendingDelete) {
            void applyDelete(pendingDelete, choice);
          } else {
            setPendingDelete(null);
          }
        }}
      />
    </div>
  );
}
