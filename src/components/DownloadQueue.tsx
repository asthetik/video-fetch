import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { Download, History as HistoryIcon } from "lucide-react";
import { toast } from "sonner";
import { logUi } from "../lib/activityLog";
import { toErrorMessage, withToast } from "../lib/asyncAction";
import { ConfirmDialog } from "./ConfirmDialog";
import {
  DeleteConfirmDialog,
  type DeleteChoice,
} from "./DeleteConfirmDialog";
import { EmptyState } from "./EmptyState";
import { IconButton } from "./IconButton";
import { QueuePanel } from "./queue/QueuePanel";
import type { QueueGroupActions } from "./queue/QueueGroupRow";
import type { QueueRowActions } from "./queue/QueueItemRow";
import { jobLabel } from "./queue/queueFormat";
import { useJobFeed } from "../hooks/useJobFeed";
import { cancelConfirmFor } from "../lib/cancelConfirm";
import { pendingCancelStillCancelable } from "../lib/pendingCancel";
import { api } from "../lib/tauri";
import { filterJobsByPlatform, isActiveStatus } from "../lib/queueJobs";
import { sourceLabelForPlatform } from "../lib/sources";
import {
  groupQueueTasks,
  partitionQueueTasks,
  type QueueGroupTask,
} from "../lib/queueGroups";
import type { DownloadJob } from "../types";

function parentDir(filePath: string): string {
  const normalized = filePath.replace(/\\/g, "/");
  const idx = normalized.lastIndexOf("/");
  return idx > 0 ? filePath.slice(0, idx) : filePath;
}

type GroupOp = "pause" | "resume" | "cancel" | "delete";

/** Children a group operation acts on; anything else would error per child. */
function groupTargets(group: QueueGroupTask, op: GroupOp): DownloadJob[] {
  switch (op) {
    case "pause":
      return group.jobs.filter(
        (job) => job.status === "pending" || job.status === "running",
      );
    case "resume":
      return group.jobs.filter((job) => job.status === "paused");
    case "cancel":
      return group.jobs.filter((job) => isActiveStatus(job.status));
    case "delete":
      return group.jobs;
  }
}

interface DownloadQueueProps {
  refreshToken: number;
  onOpenHistory: () => void;
  active: boolean;
  /** Changes when the displayed source changes; clears portaled dialogs. */
  sourceKey?: string;
  /** Limit the visible queue and bulk actions to this source platform. */
  platform?: string;
}

export function DownloadQueue({
  refreshToken,
  onOpenHistory,
  active,
  sourceKey = "default",
  platform,
}: DownloadQueueProps) {
  const {
    jobs,
    loading,
    error: loadError,
    reload,
    applyPatch,
    removeJob,
    retry,
  } = useJobFeed();
  const [pendingDelete, setPendingDelete] = useState<DownloadJob | null>(null);
  const [pendingCancel, setPendingCancel] = useState<DownloadJob | null>(null);
  const [pendingCancelGroup, setPendingCancelGroup] =
    useState<QueueGroupTask | null>(null);
  const [pendingDeleteGroup, setPendingDeleteGroup] =
    useState<QueueGroupTask | null>(null);
  const [confirmCancelAll, setConfirmCancelAll] = useState(false);
  const [confirmClearDone, setConfirmClearDone] = useState(false);
  const [bulkBusy, setBulkBusy] = useState(false);
  const bulkBusyRef = useRef(false);

  const platformScope = platform?.trim();
  const scopeLabel = platformScope
    ? (sourceLabelForPlatform(platformScope) ?? platformScope)
    : null;
  const scopedJobs = useMemo(
    () => filterJobsByPlatform(jobs, platformScope),
    [jobs, platformScope],
  );
  const otherActiveJobs = platformScope
    ? jobs.filter(
        (job) => job.platform !== platformScope && isActiveStatus(job.status),
      )
    : [];
  const otherActiveCount = otherActiveJobs.length;
  const otherActivePlatforms = [
    ...new Set(otherActiveJobs.map((job) => job.platform)),
  ];
  const otherActiveLabel =
    otherActivePlatforms.length === 1
      ? (sourceLabelForPlatform(otherActivePlatforms[0]) ??
        otherActivePlatforms[0])
      : null;
  const tasks = groupQueueTasks(scopedJobs);
  // Group dialogs track the live group, not the snapshot captured when the
  // dialog opened: children settle or disappear while it is open.
  const pendingCancelGroupLive =
    pendingCancelGroup === null
      ? null
      : (tasks.find(
          (task): task is QueueGroupTask =>
            task.kind === "group" && task.id === pendingCancelGroup.id,
        ) ?? null);
  const pendingDeleteGroupLive =
    pendingDeleteGroup === null
      ? null
      : (tasks.find(
          (task): task is QueueGroupTask =>
            task.kind === "group" && task.id === pendingDeleteGroup.id,
        ) ?? null);

  const [dialogSourceKey, setDialogSourceKey] = useState(sourceKey);
  if (dialogSourceKey !== sourceKey) {
    // Reset during render, not in a passive effect: the dialogs portal to
    // document.body outside the source page's inert wrapper, so a source
    // switch must retire them before paint to avoid one stale interactive frame.
    setDialogSourceKey(sourceKey);
    setPendingDelete(null);
    setPendingCancel(null);
    setPendingDeleteGroup(null);
    setPendingCancelGroup(null);
    setConfirmCancelAll(false);
    setConfirmClearDone(false);
  }

  // The refresh token bumps only after a mutation elsewhere (history
  // deletes, restores): the reload must not attach to a stale snapshot.
  // The initial value is skipped — the feed's mount effect already loaded.
  const lastRefreshRef = useRef(refreshToken);
  useEffect(() => {
    if (lastRefreshRef.current === refreshToken) {
      return;
    }
    lastRefreshRef.current = refreshToken;
    void reload({ force: true });
  }, [reload, refreshToken]);

  // Retry resets the loading spinner first: clicks cannot stack concurrent
  // listJobs calls, and the error block hides while the retry is in flight.
  const retryLoadJobs = useCallback(() => {
    retry();
  }, [retry]);

  // Live progress patches merge into the feed snapshot while the
  // cancel-confirm dialog is open. Once the tracked job reaches a terminal
  // state (or leaves the list) its cancel is a no-op, so drop it instead of
  // keeping stale copy.
  useEffect(() => {
    if (!pendingCancel) {
      return;
    }
    const live = scopedJobs.find((j) => j.id === pendingCancel.id);
    if (!pendingCancelStillCancelable(live)) {
      setPendingCancel(null);
    }
  }, [scopedJobs, pendingCancel]);

  // Once every child of a pending group cancel settled (or the group left
  // the list) the confirm is a no-op: close it instead of keeping stale copy.
  useEffect(() => {
    if (!pendingCancelGroup) {
      return;
    }
    if (!pendingCancelGroupLive || groupTargets(pendingCancelGroupLive, "cancel").length === 0) {
      setPendingCancelGroup(null);
    }
  }, [pendingCancelGroup, pendingCancelGroupLive]);

  // A pending group delete closes when the group no longer exists.
  useEffect(() => {
    if (pendingDeleteGroup && !pendingDeleteGroupLive) {
      setPendingDeleteGroup(null);
    }
  }, [pendingDeleteGroup, pendingDeleteGroupLive]);

  // A tab switch hides the dialogs via their `open={... && active}` gates.
  // Clear the flags too so returning to the page does not silently re-open a
  // dialog the user left behind (same pattern as SpaceListView).
  useEffect(() => {
    if (!active) {
      setPendingDelete(null);
      setPendingCancel(null);
      setPendingDeleteGroup(null);
      setPendingCancelGroup(null);
      setConfirmCancelAll(false);
      setConfirmClearDone(false);
    }
  }, [active]);

  async function handleCancel(id: string) {
    if (bulkBusyRef.current) {
      return;
    }
    try {
      const updated = await api.cancelJob(id);
      applyPatch(updated);
    } catch (err) {
      toast.error(toErrorMessage(err));
    }
  }

  async function handleRetry(id: string) {
    if (bulkBusyRef.current) {
      return;
    }
    try {
      const updated = await api.retryJob(id);
      applyPatch(updated);
    } catch (err) {
      toast.error(toErrorMessage(err));
    }
  }

  async function handlePause(id: string) {
    if (bulkBusyRef.current) {
      return;
    }
    try {
      const updated = await api.pauseJob(id);
      applyPatch(updated);
      if (updated.status !== "paused") {
        toast.info("任务已结束，未执行暂停");
      }
    } catch (err) {
      toast.error(toErrorMessage(err));
    }
  }

  async function handleResume(id: string) {
    if (bulkBusyRef.current) {
      return;
    }
    try {
      const updated = await api.resumeJob(id);
      applyPatch(updated);
    } catch (err) {
      toast.error(toErrorMessage(err));
    }
  }

  // Shared skeleton for the three bulk actions: busy guard, partial-failure
  // warning, error toast, refresh. Callers keep only their api call and text.
  async function runBulk<T extends { errors?: string[] }>(
    run: () => Promise<T>,
    warning: (result: T) => string,
  ) {
    if (bulkBusyRef.current) {
      return;
    }
    bulkBusyRef.current = true;
    setBulkBusy(true);
    try {
      const result = await run();
      if (result.errors && result.errors.length > 0) {
        toast.warning(warning(result));
      }
      // A bulk op is a mutation: the reload must not attach to a snapshot
      // taken before it ran.
      await reload({ force: true });
    } catch (err) {
      toast.error(toErrorMessage(err));
    } finally {
      bulkBusyRef.current = false;
      setBulkBusy(false);
    }
  }

  async function handlePauseAll() {
    await runBulk(
      () => api.pauseAllJobs(platform),
      (r) => `已暂停 ${r.paused} 个任务，部分失败：${r.errors?.[0]}`,
    );
  }

  async function handleResumeAll() {
    await runBulk(
      () => api.resumeAllJobs(platform),
      (r) => `已继续 ${r.resumed} 个任务，部分失败：${r.errors?.[0]}`,
    );
  }

  // Group actions are explicitly non-atomic: they walk the group's children
  // in order through the single-job APIs, count every outcome, report the
  // split in one toast, and force a reload so the list reflects what stuck.
  async function runGroupOp(group: QueueGroupTask, op: GroupOp) {
    if (bulkBusyRef.current) {
      return;
    }
    bulkBusyRef.current = true;
    setBulkBusy(true);
    let ok = 0;
    let failed = 0;
    let ended = 0;
    try {
      for (const job of groupTargets(group, op)) {
        try {
          let outcome: "ok" | "failed" | "ended" = "ok";
          switch (op) {
            case "pause": {
              const updated = await api.pauseJob(job.id);
              applyPatch(updated);
              // A job that finished before the pause landed comes back
              // unchanged: there is nothing to pause, and nothing failed.
              // A failed row is a real failure and stays in the failure bucket.
              if (updated.status === "done") {
                outcome = "ended";
              } else if (updated.status !== "paused") {
                outcome = "failed";
              }
              break;
            }
            case "resume": {
              const updated = await api.resumeJob(job.id);
              applyPatch(updated);
              outcome =
                updated.status === "pending" || updated.status === "running"
                  ? "ok"
                  : "failed";
              break;
            }
            case "cancel": {
              const updated = await api.cancelJob(job.id);
              applyPatch(updated);
              // cancel_job returns the row unchanged once it already reached
              // Done; that is not a cancel failure either.
              if (updated.status === "failed") {
                outcome = "ok";
              } else if (updated.status === "done") {
                outcome = "ended";
              } else {
                outcome = "failed";
              }
              break;
            }
            case "delete":
              await api.deleteJob(job.id, false);
              // Drop the row at once so the list never keeps actionable
              // controls for a record the backend already removed.
              removeJob(job.id);
              break;
          }
          if (outcome === "ok") {
            ok += 1;
          } else if (outcome === "ended") {
            ended += 1;
          } else {
            failed += 1;
          }
        } catch (err) {
          failed += 1;
          logUi(
            "queue",
            `分组操作失败（${op}）：${job.title}：${toErrorMessage(err)}`,
            "warn",
          );
        }
      }
      const parts = [`成功 ${ok} 项`];
      if (ended > 0) {
        parts.push(`已结束 ${ended} 项`);
      }
      parts.push(`失败 ${failed} 项`);
      const summary = parts.join("，");
      if (failed > 0) {
        toast.warning(summary);
      } else {
        toast.success(summary);
      }
      await reload({ force: true });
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
      // Remove the row locally right away: a failed or slow follow-up reload
      // must not leave a phantom, still-actionable row for a deleted record.
      removeJob(job.id);
      if (choice === "record" && !isActiveStatus(job.status)) {
        // Only a record-only delete of a terminal row is undoable; the
        // backend keeps the row for the undo window (RecentDeletedJobs,
        // TTL 60s, session-only).
        toast.success("已删除任务记录", {
          description: "本地文件不受影响",
          action: { label: "撤销", onClick: () => void undoDelete(job.id) },
          duration: 8000,
        });
      }
      // A delete is a mutation: force a fresh fetch instead of attaching to
      // a snapshot that may predate the delete.
      await reload({ force: true });
    } catch (err) {
      toast.error(toErrorMessage(err));
      await reload({ force: true });
    }
  }

  async function undoDelete(id: string) {
    try {
      await api.restoreDeletedJob(id);
      toast.success("已恢复任务记录");
    } catch (err) {
      toast.error(toErrorMessage(err));
    } finally {
      await reload({ force: true });
    }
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

  async function handleCancelAll() {
    await runBulk(
      () => api.cancelAllJobs(platform),
      (r) => `已取消 ${r.cancelled} 个任务，部分失败：${r.errors?.[0]}`,
    );
    setConfirmCancelAll(false);
  }

  // clear_finished_jobs deletes done AND failed rows for the current source,
  // so the queue's "清空记录" also empties that source's finished entries in
  // history; the confirm copy says so before running.
  async function handleClearFinished() {
    if (bulkBusyRef.current) {
      return;
    }
    bulkBusyRef.current = true;
    setBulkBusy(true);
    try {
      await api.clearFinishedJobs(platform);
      setConfirmClearDone(false);
      toast.success("已清空记录");
      await reload({ force: true });
    } catch (err) {
      setConfirmClearDone(false);
      toast.error(toErrorMessage(err));
    } finally {
      bulkBusyRef.current = false;
      setBulkBusy(false);
    }
  }

  const {
    active: activeTasks,
    failed,
    failedTotal,
    doneJobs,
    recentDone,
    recentDoneFirst,
  } = partitionQueueTasks(tasks);
  const finishedRecordCount = doneJobs.length + failedTotal;
  const hasRows =
    activeTasks.length > 0 || failed.length > 0 || doneJobs.length > 0;
  const cancellableCount = scopedJobs.filter((j) =>
    isActiveStatus(j.status),
  ).length;
  const pausableCount = scopedJobs.filter(
    (j) => j.status === "pending" || j.status === "running",
  ).length;
  const resumableCount = scopedJobs.filter(
    (j) => j.status === "paused",
  ).length;
  const cancelCopy = pendingCancel
    ? cancelConfirmFor(pendingCancel.status)
    : null;

  const rowActions: QueueRowActions = {
    onPause: (job) => void handlePause(job.id),
    onResume: (job) => void handleResume(job.id),
    onCancel: (job) => setPendingCancel(job),
    onRetry: (job) => void handleRetry(job.id),
    onDelete: (job) => setPendingDelete(job),
    onOpenFolder: (job) => void handleOpenFolder(job),
  };
  const groupActions: QueueGroupActions = {
    onPause: (group) => void runGroupOp(group, "pause"),
    onResume: (group) => void runGroupOp(group, "resume"),
    onCancel: (group) => setPendingCancelGroup(group),
    onDelete: (group) => setPendingDeleteGroup(group),
  };

  return (
    <section className="queue">
      <div className="queue-head">
        <h3>
          下载队列
          {cancellableCount > 0 && (
            <span className="count">{cancellableCount}</span>
          )}
        </h3>
        <div className="queue-actions">
          {pausableCount > 0 && (
            <button
              type="button"
              className="btn btn-ghost"
              data-action="pause-all"
              disabled={bulkBusy}
              onClick={() => void handlePauseAll()}
            >
              全部暂停
            </button>
          )}
          {resumableCount > 0 && (
            <button
              type="button"
              className="btn btn-ghost"
              data-action="resume-all"
              disabled={bulkBusy}
              onClick={() => void handleResumeAll()}
            >
              全部继续
            </button>
          )}
          {cancellableCount > 0 && (
            <button
              type="button"
              className="btn btn-ghost"
              data-action="cancel-all"
              disabled={bulkBusy}
              onClick={() => {
                setConfirmCancelAll(true);
              }}
            >
              全部取消
            </button>
          )}
          {finishedRecordCount > 0 && (
            <button
              type="button"
              className="btn btn-ghost danger"
              data-action="clear-finished"
              disabled={bulkBusy}
              onClick={() => setConfirmClearDone(true)}
            >
              清空记录
            </button>
          )}
          <IconButton
            icon={HistoryIcon}
            label="查看历史"
            onClick={onOpenHistory}
          />
        </div>
      </div>
      {otherActiveCount > 0 && (
        <p className="queue-other-active">
          {otherActiveLabel === null
            ? `其他页面还有 ${otherActiveCount} 个未完成任务，切换到对应页面查看`
            : `「${otherActiveLabel}」页面还有 ${otherActiveCount} 个未完成任务，切换到该页面查看`}
        </p>
      )}
      {loading && <p className="queue-empty">加载中…</p>}
      {!loading && loadError &&
        (!hasRows ? (
          <EmptyState
            icon={Download}
            title="队列加载失败"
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
      {!loading && !hasRows && !loadError && otherActiveCount === 0 && (
        <p className="queue-empty">暂无下载任务</p>
      )}
      {hasRows && (
        <QueuePanel
          active={activeTasks}
          failed={failed}
          failedTotal={failedTotal}
          doneJobs={doneJobs}
          recentDone={recentDone}
          recentDoneFirst={recentDoneFirst}
          actions={rowActions}
          groupActions={groupActions}
          onOpenHistory={onOpenHistory}
          busy={bulkBusy}
        />
      )}

      <ConfirmDialog
        open={confirmCancelAll && active}
        title={
          scopeLabel ? `取消「${scopeLabel}」的全部下载` : "取消全部下载"
        }
        message={`将取消 ${cancellableCount} 个未完成的任务（含暂停中的）；未完成任务的已下载部分会被删除，已保存到本地的成品不受影响。`}
        confirmLabel="全部取消"
        cancelLabel="关闭"
        busy={bulkBusy}
        onCancel={() => {
          if (!bulkBusy) setConfirmCancelAll(false);
        }}
        onConfirm={() => void handleCancelAll()}
      />

      <ConfirmDialog
        open={pendingCancel !== null && cancelCopy !== null && active}
        title={cancelCopy?.title ?? ""}
        message={cancelCopy?.message ?? ""}
        confirmLabel={cancelCopy?.confirmLabel ?? "取消任务"}
        cancelLabel="关闭"
        danger
        busy={bulkBusy}
        onCancel={() => {
          if (!bulkBusy) setPendingCancel(null);
        }}
        onConfirm={() => {
          const job = pendingCancel;
          setPendingCancel(null);
          if (job) {
            void handleCancel(job.id);
          }
        }}
      />

      <ConfirmDialog
        open={pendingCancelGroupLive !== null && active}
        title="取消分组下载"
        message={
          pendingCancelGroupLive
            ? `将取消该分组的 ${groupTargets(pendingCancelGroupLive, "cancel").length} 个未完成任务（含暂停中的）；未完成任务的已下载部分会被删除，已保存到本地的成品不受影响。`
            : ""
        }
        confirmLabel="全部取消"
        cancelLabel="关闭"
        danger
        busy={bulkBusy}
        onCancel={() => {
          if (!bulkBusy) setPendingCancelGroup(null);
        }}
        onConfirm={() => {
          const group = pendingCancelGroupLive;
          setPendingCancelGroup(null);
          if (group) {
            void runGroupOp(group, "cancel");
          }
        }}
      />

      <ConfirmDialog
        open={pendingDeleteGroupLive !== null && active}
        title="删除分组"
        message={
          pendingDeleteGroupLive
            ? `将删除该分组的 ${pendingDeleteGroupLive.total} 个任务记录，本地已下载的文件不受影响；未完成任务的已下载部分会被删除。`
            : ""
        }
        confirmLabel="删除"
        cancelLabel="关闭"
        danger
        busy={bulkBusy}
        onCancel={() => {
          if (!bulkBusy) setPendingDeleteGroup(null);
        }}
        onConfirm={() => {
          const group = pendingDeleteGroupLive;
          setPendingDeleteGroup(null);
          if (group) {
            void runGroupOp(group, "delete");
          }
        }}
      />

      <ConfirmDialog
        open={confirmClearDone && active}
        title="清空记录"
        message={`将清除${scopeLabel ? `「${scopeLabel}」的` : ""} ${finishedRecordCount} 条已完成/失败记录，并同时从下载历史中移除。本地已下载的文件不会被删除。`}
        confirmLabel="清空"
        cancelLabel="关闭"
        danger
        busy={bulkBusy}
        onCancel={() => {
          if (!bulkBusy) setConfirmClearDone(false);
        }}
        onConfirm={() => void handleClearFinished()}
      />

      <DeleteConfirmDialog
        open={pendingDelete !== null && active}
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
    </section>
  );
}
