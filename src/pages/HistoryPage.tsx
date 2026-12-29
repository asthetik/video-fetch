import {
  Fragment,
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type KeyboardEvent as ReactKeyboardEvent,
} from "react";
import { listen } from "@tauri-apps/api/event";
import { toErrorMessage } from "../lib/asyncAction";
import { createListenerBag } from "../lib/listenerBag";
import {
  invalidateJobListLoader,
  loadJobsFromStore,
} from "../lib/jobListLoader";
import { toast } from "sonner";
import {
  ArrowDown,
  Check,
  ChevronDown,
  ChevronRight,
  Clock,
  FilePlay,
  FolderOpen,
  History as HistoryIcon,
  PackagePlus,
  Pause,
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
import { HistoryDeleteDialog } from "../components/HistoryDeleteDialog";
import { IconButton } from "../components/IconButton";
import { usePageContentReady } from "../components/PageTransition";
import { Segmented } from "../components/Segmented";
import { SourceGlyph } from "../components/SourceGlyph";
import { ThumbTile } from "../components/ThumbTile";
import { withToast } from "../lib/asyncAction";
import { cancelConfirmFor } from "../lib/cancelConfirm";
import {
  type DownloadProgressPayload,
  mergeJob,
} from "../lib/downloadProgress";
import { formatBytes } from "../lib/format";
import { formatEta, formatSpeed, roundPct } from "../components/queue/queueFormat";
import {
  filterHistoryJobs,
  historyMatchesQuery,
  historyVisibleJobs,
  type HistoryStatusFilter,
} from "../lib/historyFilter";
import { historyFormatTag } from "../lib/historyFormat";
import { offlinePackageSummary } from "../lib/offlinePackageUi";
import {
  formatHistoryTime,
  groupHistoryByDate,
  historyBatchTitle,
  historyJobLabel,
  historyJobShowsPage,
  latestHistoryJob,
  multiPageBatchIds,
  planHiddenBatchFocus,
  type HistoryBatchEntity,
} from "../lib/historyGroup";
import { pendingCancelStillCancelable } from "../lib/pendingCancel";
import {
  focusDroppedByListChange,
  focusLeftMenu,
  menuPressKeepsFocus,
  planRowFocus,
  type RowFocusHandoff,
} from "../lib/pageFocus";
import { pauseParked } from "../lib/queueJobs";
import { HISTORY_UNDO_CAP } from "../lib/historyUndo";
import { api } from "../lib/tauri";
import type { DownloadJob, JobStatus } from "../types";

const STATUS_LABEL: Record<JobStatus, string> = {
  pending: "等待中",
  running: "下载中",
  done: "完成",
  failed: "失败",
  paused: "已暂停",
};

type ClearScope = "failed" | "done" | "all";

function parentDir(filePath: string): string {
  const normalized = filePath.replace(/\\/g, "/");
  const idx = normalized.lastIndexOf("/");
  return idx > 0 ? filePath.slice(0, idx) : filePath;
}

/// Rows per render batch for the finished list; 显示更多 widens by 200.
const HISTORY_RENDER_BATCH = 100;
/// Trailing wait before a burst of terminal events or mutations runs its
/// forced list reload.
const FORCED_RELOAD_DELAY_MS = 200;
/// Upper bound on how long a continuous burst may postpone that reload.
const FORCED_RELOAD_MAX_WAIT_MS = 1000;

// Render window the user last widened to. The page remounts on every page
// switch; keeping the window here lets a saved scroll offset past the first
// window land on rendered rows instead of being clamped to the window end.
let lastRenderLimit = HISTORY_RENDER_BATCH;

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
  const [selected, setSelected] = useState<Set<string>>(() => new Set());
  const [expanded, setExpanded] = useState<Set<string>>(() => new Set());
  // Ids whose offline-package backfill is in flight (the row button spins).
  const [backfilling, setBackfilling] = useState<Set<string>>(() => new Set());
  const [menuOpen, setMenuOpen] = useState(false);
  const menuRef = useRef<HTMLDivElement>(null);
  // The menu item that opens the clear confirmation unmounts with the menu;
  // the confirm dialog restores focus to the toolbar trigger instead.
  const clearButtonRef = useRef<HTMLButtonElement>(null);
  const [pendingDelete, setPendingDelete] = useState<DownloadJob | null>(null);
  const [pendingDeleteBatch, setPendingDeleteBatch] = useState<string | null>(
    null,
  );
  const [pendingDeleteSelected, setPendingDeleteSelected] = useState(false);
  const [pendingCancel, setPendingCancel] = useState<DownloadJob | null>(null);
  const [confirmClear, setConfirmClear] = useState<ClearScope | null>(null);
  const [bulkBusy, setBulkBusy] = useState(false);
  const bulkBusyRef = useRef(false);
  // Focus hand-off for the list commit that removes a dialog's opener (the
  // deleted row, a cancelled row's swapped controls, a batch that lost its
  // last rows, the sel-bar emptied by a delete): the dialog restores focus
  // to that button when it closes, and the commit then drops it to <body>.
  // The commit's layout effect moves focus to the anchor row's first action
  // button, else the neighbour row's, else the page title.
  const [rowFocus, setRowFocus] = useState<RowFocusHandoff | null>(null);
  const rootRef = useRef<HTMLDivElement>(null);
  const titleRef = useRef<HTMLHeadingElement>(null);
  // Row ids in DOM order must be read before the removal commit: groups and
  // the render window decide that order, not the job list.
  function armRowFocus(anchorId: string, removedIds: ReadonlySet<string>) {
    const rowIds = Array.from(
      rootRef.current?.querySelectorAll<HTMLElement>(".h-row[data-id]") ?? [],
    )
      .map((row) => row.dataset.id)
      .filter((id): id is string => id !== undefined);
    // A collapsed batch's children are selected through its checkbox without
    // ever entering the DOM order: the batch row stands in for them.
    const hiddenBatchId = rowIds.some((id) => removedIds.has(id))
      ? null
      : (allJobs.find((j) => j.id === anchorId)?.batch_id ?? null);
    if (hiddenBatchId !== null) {
      setRowFocus(
        planHiddenBatchFocus(
          rowIds,
          anchorId,
          removedIds,
          hiddenBatchId,
          allJobs.filter((j) => j.batch_id === hiddenBatchId),
          shownFinished,
        ),
      );
      return;
    }
    setRowFocus(planRowFocus(rowIds, anchorId, removedIds));
  }
  function rowActionButton(id: string | null): HTMLElement | null {
    if (id === null || !rootRef.current) {
      return null;
    }
    const row = Array.from(
      rootRef.current.querySelectorAll<HTMLElement>(".h-row[data-id]"),
    ).find((el) => el.dataset.id === id);
    const button = row?.querySelector<HTMLElement>(
      ".h-actions button:not([disabled])",
    );
    return button && button.offsetParent !== null ? button : null;
  }
  useLayoutEffect(() => {
    if (!rowFocus) {
      return;
    }
    setRowFocus(null);
    if (!focusDroppedByListChange(document.activeElement, document.body)) {
      return;
    }
    const target =
      rowActionButton(rowFocus.anchorId) ??
      rowActionButton(rowFocus.nextId) ??
      titleRef.current;
    target?.focus();
  }, [rowFocus]);
  // Request sequence for loadJobs: a list response started before a newer
  // reload (e.g. a progress-triggered load from before a mutation) must not
  // overwrite the post-mutation state when it settles late.
  const loadSeqRef = useRef(0);
  // Restores this page's own undo calls issued. The backend emits one
  // download://restored per restore, and whenever that event arrives it
  // must not arm a reload beside the one the undo path arms itself: the
  // listener consumes the recorded id. A failed restore emits nothing and
  // drops its own id.
  const ownRestoresRef = useRef(new Set<string>());
  // Trailing timer that coalesces forced reloads (terminal bursts, mutations)
  // behind one fresh list_jobs call, and when the current window started so
  // a continuous stream cannot postpone the reload forever.
  const forcedReloadTimerRef = useRef<ReturnType<typeof setTimeout> | null>(
    null,
  );
  const forcedReloadFirstAtRef = useRef<number | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);

  const loadJobs = useCallback(
    async (options: { force?: boolean } = {}) => {
      const seq = ++loadSeqRef.current;
      try {
        // The shared loader merges concurrent reloads (terminal-event
        // storms) into one list_jobs call; history keeps backend order.
        // Mutations pass force: true — a coalesced snapshot taken before
        // the mutation would hide restored rows.
        const list = await loadJobsFromStore(
          async () => api.listJobs(),
          options,
        );
        if (seq !== loadSeqRef.current) {
          return;
        }
        // Keep backend order (created_at DESC); no done/failed filtering here.
        setAllJobs(list);
        setLoadError(null);
      } catch (err) {
        if (seq !== loadSeqRef.current) {
          return;
        }
        // The persistent error state below replaces the old transient toast:
        // a failed load must not masquerade as an empty history.
        setLoadError(toErrorMessage(err));
      } finally {
        if (seq === loadSeqRef.current) {
          setLoading(false);
        }
      }
    },
    [],
  );

  useEffect(() => {
    void loadJobs();
  }, [loadJobs]);

  // Drop an in-flight list snapshot and the loader's coalescing slot, so a
  // response started before a mutation or terminal event cannot land after
  // the local patch and resurrect deleted rows or revert a settled status.
  const dropInFlightLoad = useCallback(() => {
    loadSeqRef.current += 1;
    invalidateJobListLoader();
  }, []);

  // Debounce a burst of drops into one trailing forced reload (the queue
  // feed's useJobFeed does the same): a batch settling or being cancelled
  // emits one terminal event per row, and a forced full-table list_jobs per
  // event froze the window. The trailing timer may be reset only until the
  // max wait, so a continuous burst still reloads.
  const scheduleForcedReload = useCallback(() => {
    const now = Date.now();
    if (forcedReloadTimerRef.current !== null) {
      const firstAt = forcedReloadFirstAtRef.current ?? now;
      if (now - firstAt < FORCED_RELOAD_MAX_WAIT_MS) {
        clearTimeout(forcedReloadTimerRef.current);
      } else {
        return;
      }
    } else {
      forcedReloadFirstAtRef.current = now;
    }
    forcedReloadTimerRef.current = setTimeout(() => {
      forcedReloadTimerRef.current = null;
      forcedReloadFirstAtRef.current = null;
      void loadJobs({ force: true });
    }, FORCED_RELOAD_DELAY_MS);
  }, [loadJobs]);

  // The forced reload a mutation needs now (a partial bulk failure keeps the
  // page busy until the list is honest again) replaces any trailing reload
  // already armed — its own invalidation's or a terminal event's — instead
  // of stacking a second full-table request beside it. Every immediate
  // forced reload on this page goes through here.
  const flushForcedReload = useCallback(() => {
    if (forcedReloadTimerRef.current !== null) {
      clearTimeout(forcedReloadTimerRef.current);
      forcedReloadTimerRef.current = null;
      forcedReloadFirstAtRef.current = null;
    }
    return loadJobs({ force: true });
  }, [loadJobs]);

  // A mutation drops its pre-mutation snapshot and always re-issues the
  // load: a terminal reload dropped here would otherwise leave the finished
  // row without its persisted size until an unrelated reload. The discarded
  // load's finally will not clear the spinner (its seq is stale), so settle
  // loading here: a retry interrupted by a row action must not leave the
  // page showing the loading placeholder.
  const invalidateInFlightLoad = useCallback(() => {
    dropInFlightLoad();
    setLoading(false);
    scheduleForcedReload();
  }, [dropInFlightLoad, scheduleForcedReload]);

  // A reload armed right before unmounting must not fire list_jobs for a
  // page that is gone.
  useEffect(
    () => () => {
      if (forcedReloadTimerRef.current !== null) {
        clearTimeout(forcedReloadTimerRef.current);
        forcedReloadTimerRef.current = null;
      }
    },
    [],
  );

  // The first history frame is only the loading line; the container's scroll
  // restore clamps there, so report readiness once the list commit exists.
  const markPageContentReady = usePageContentReady();
  useLayoutEffect(() => {
    if (!loading) {
      markPageContentReady();
    }
  }, [loading, markPageContentReady]);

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
        // The trailing reload is forced: one started before this terminal
        // write would hold a pre-terminal snapshot and overwrite the settled
        // row. The in-flight load is dropped now because the timer defers
        // the seq bump — an older response could otherwise land mid-window
        // and revert the patch.
        dropInFlightLoad();
        scheduleForcedReload();
      }
    }).then(listeners.track);

    // An undo on one surface must refresh the other: restore emits this
    // event instead of relying on the deleting page still being mounted.
    void listen<string>("download://restored", (event) => {
      if (ownRestoresRef.current.delete(event.payload)) {
        return;
      }
      // A restore is a mutation (a row came back): drop any pre-restore
      // snapshot; the trailing forced fetch lands the row.
      dropInFlightLoad();
      scheduleForcedReload();
    }).then(listeners.track);

    return () => {
      listeners.dispose();
    };
  }, [loadJobs, dropInFlightLoad, scheduleForcedReload]);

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

  // The clear menu closes on outside clicks and Escape. It unmounts with its
  // focused item, so Escape returns focus to the trigger — the same opener
  // the confirm dialog restores — instead of dropping it to <body>.
  useEffect(() => {
    if (!menuOpen) {
      return;
    }
    const onPointerDown = (event: PointerEvent) => {
      if (!menuRef.current?.contains(event.target as Node)) {
        setMenuOpen(false);
      }
    };
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        setMenuOpen(false);
        clearButtonRef.current?.focus();
      }
    };
    document.addEventListener("pointerdown", onPointerDown);
    document.addEventListener("keydown", onKeyDown);
    return () => {
      document.removeEventListener("pointerdown", onPointerDown);
      document.removeEventListener("keydown", onKeyDown);
    };
  }, [menuOpen]);

  // role=menu is operated with arrow keys, not Tab: opening moves focus onto
  // the first item so Enter on the trigger lands inside the menu.
  useEffect(() => {
    if (!menuOpen) {
      return;
    }
    menuRef.current
      ?.querySelector<HTMLElement>('[role="menuitem"]')
      ?.focus();
  }, [menuOpen]);

  // Arrow/Home/End move focus among the menu items (the role=menu keyboard
  // contract). Tab and Shift+Tab leave the menu: its items are out of the
  // tab sequence, so the browser moves focus to the next control in the page
  // or back onto the trigger, and the close follows that move — closing in
  // the handler would unmount the focused item before the browser could
  // leave it.
  function moveMenuFocus(event: ReactKeyboardEvent<HTMLDivElement>) {
    if (menuOpen && event.key === "Tab") {
      setTimeout(() => setMenuOpen(false), 0);
      return;
    }
    const items = Array.from(
      event.currentTarget.querySelectorAll<HTMLElement>('[role="menuitem"]'),
    );
    if (items.length === 0) {
      // Arrows on the closed trigger open the menu; focus follows in the
      // open effect. The default would also scroll the page under it.
      if (event.key === "ArrowDown" || event.key === "ArrowUp") {
        event.preventDefault();
        setMenuOpen(true);
      }
      return;
    }
    const current = items.findIndex((item) => item === document.activeElement);
    let next: number;
    switch (event.key) {
      case "ArrowDown":
        next = current < 0 ? 0 : (current + 1) % items.length;
        break;
      case "ArrowUp":
        next =
          current < 0
            ? items.length - 1
            : (current - 1 + items.length) % items.length;
        break;
      case "Home":
        next = 0;
        break;
      case "End":
        next = items.length - 1;
        break;
      default:
        return;
    }
    event.preventDefault();
    items[next].focus();
  }

  // Counts, segmented totals and empty states exclude paused: paused jobs are
  // visible and operable only in the download queue.
  const visibleJobs = useMemo(() => historyVisibleJobs(allJobs), [allJobs]);

  // Multi-P classification reads every row of the batch (paused included):
  // rows, dialogs and toasts share one label rule, and a mostly-paused batch
  // keeps its P badges even when history shows a single page.
  const multiPageIds = useMemo(() => multiPageBatchIds(allJobs), [allJobs]);

  function jobLabel(job: DownloadJob): string {
    return historyJobLabel(job, multiPageIds);
  }

  const doneCount = useMemo(
    () => visibleJobs.filter((j) => j.status === "done").length,
    [visibleJobs],
  );
  const failedCount = useMemo(
    () => visibleJobs.filter((j) => j.status === "failed").length,
    [visibleJobs],
  );
  const finishedTotal = doneCount + failedCount;

  // Global disk footprint of finished downloads: the header's right-side
  // "占用 X" summary, independent of search and status filters.
  const totalSize = useMemo(
    () =>
      visibleJobs
        .filter((j) => j.status === "done")
        .reduce((sum, j) => sum + (j.file_size ?? 0), 0),
    [visibleJobs],
  );

  const terminalJobs = useMemo(
    () => visibleJobs.filter((j) => j.status === "done" || j.status === "failed"),
    [visibleJobs],
  );

  // Toolbar counts follow the search query so the segmented totals always
  // match the rows the query leaves on screen.
  const matchedJobs = useMemo(
    () => visibleJobs.filter((j) => historyMatchesQuery(j, query)),
    [visibleJobs, query],
  );
  const counts = {
    all: matchedJobs.length,
    done: matchedJobs.filter((j) => j.status === "done").length,
    failed: matchedJobs.filter((j) => j.status === "failed").length,
  };

  const activeJobs = useMemo(
    () =>
      matchedJobs.filter(
        (j) => j.status === "pending" || j.status === "running",
      ),
    [matchedJobs],
  );
  const finished = useMemo(
    () => filterHistoryJobs(terminalJobs, { query, status: statusFilter }),
    [terminalJobs, query, statusFilter],
  );

  // The finished list can hold thousands of rows; render it in bounded
  // batches and let 显示更多 widen the window. Counts and segmented totals
  // above still read the full filtered list. The window starts at the last
  // width the user chose so a restored scroll offset past the first batch
  // has rows to land on (see lastRenderLimit).
  const [renderLimit, setRenderLimit] = useState(lastRenderLimit);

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
  // Pass the raw list (paused rows included): batch classification reads
  // every row of a batch, while summaries and children filter paused out.
  const groups = useMemo(
    () => groupHistoryByDate(shownFinished, { allJobs }),
    [shownFinished, allJobs],
  );
  const showActive = activeJobs.length > 0 && statusFilter === "all";
  // History never lists paused rows (see historyVisibleJobs), so a cancellable
  // row here is always pending or running and both share one confirm copy.
  // Take it at one fixed status instead: the cancel entry point only ever
  // renders for those rows, and the paused-only copy stays in the lib for the
  // download queue.
  const cancelCopy = pendingCancel ? cancelConfirmFor("pending") : null;

  // Selection is kept over existing terminal rows only: stale ids left behind
  // by a reload or a clear stop counting the moment their row disappears.
  const selectedJobs = useMemo(
    () => terminalJobs.filter((j) => selected.has(j.id)),
    [terminalJobs, selected],
  );
  const selectedIds = useMemo(
    () => new Set(selectedJobs.map((j) => j.id)),
    [selectedJobs],
  );
  const selectedCount = selectedJobs.length;

  const pendingBatch = useMemo(() => {
    if (pendingDeleteBatch === null) {
      return null;
    }
    // Batch delete targets the batch's finished history rows only: active
    // children are still downloading and history offers no per-row delete
    // for them, so they keep running in the pinned in-progress group.
    const allKids = visibleJobs.filter((j) => j.batch_id === pendingDeleteBatch);
    const kids = allKids.filter(
      (j) => j.status === "done" || j.status === "failed",
    );
    if (kids.length === 0) {
      return null;
    }
    const dirs = [
      ...new Set(
        kids
          .filter((j) => j.output_path)
          .map((j) => parentDir(j.output_path as string)),
      ),
    ];
    // Same pure title rule the clicked batch row uses, so collection batches
    // (space / favorites / watch-later / YouTube lists) and mixed-title
    // batches name the entity the user clicked even when its newest row is
    // still active.
    const title =
      allKids.length > 0
        ? historyBatchTitle(
            allKids,
            pendingDeleteBatch,
            multiPageIds.has(pendingDeleteBatch),
          )
        : kids[0].title;
    return { title, count: kids.length, dirs };
  }, [pendingDeleteBatch, visibleJobs, multiPageIds]);

  useEffect(() => {
    if (finishedTotal === 0 && menuOpen) {
      setMenuOpen(false);
    }
  }, [finishedTotal, menuOpen]);

  // A delete-selected dialog whose selection emptied (reload/filter/clear)
  // must not latch open and fire again on the next selection.
  useEffect(() => {
    if (pendingDeleteSelected && selectedCount === 0) {
      setPendingDeleteSelected(false);
    }
  }, [pendingDeleteSelected, selectedCount]);

  function toggleSelected(id: string, checked: boolean) {
    setSelected((prev) => {
      const next = new Set(prev);
      if (checked) {
        next.add(id);
      } else {
        next.delete(id);
      }
      return next;
    });
  }

  function toggleSelectedJobs(ids: string[], checked: boolean) {
    setSelected((prev) => {
      const next = new Set(prev);
      for (const id of ids) {
        if (checked) {
          next.add(id);
        } else {
          next.delete(id);
        }
      }
      return next;
    });
  }

  function toggleExpanded(batchId: string) {
    setExpanded((prev) => {
      const next = new Set(prev);
      if (next.has(batchId)) {
        next.delete(batchId);
      } else {
        next.add(batchId);
      }
      return next;
    });
  }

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

  async function handleOpenBatchFolder(batch: HistoryBatchEntity) {
    const withPath = batch.jobs.find((j) => j.output_path);
    if (withPath) {
      await handleOpenFolder(withPath);
    }
  }

  async function handlePause(job: DownloadJob) {
    try {
      const updated = await api.pauseJob(job.id);
      invalidateInFlightLoad();
      setAllJobs((prev) =>
        prev.map((j) => (j.id === updated.id ? updated : j)),
      );
      // A row that finished or failed before the pause landed comes back in
      // that terminal status unchanged; only a parked row gets the success
      // toast.
      if (pauseParked(updated)) {
        toast.success(`已暂停：${jobLabel(job)}（可在下载队列中继续）`);
      } else {
        toast.info("任务已结束，未执行暂停");
      }
      onJobsChanged?.();
    } catch (err) {
      toast.error(toErrorMessage(err));
    }
  }

  async function handleCancel(id: string) {
    try {
      const updated = await api.cancelJob(id);
      invalidateInFlightLoad();
      // A settled cancel swaps the row's 取消 button — the dialog's restore
      // target — for its terminal controls.
      armRowFocus(id, new Set([id]));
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
      invalidateInFlightLoad();
      // Map-replace only: the retried job turns pending and moves to the
      // pinned in-progress group instead of being filtered out.
      setAllJobs((prev) =>
        prev.map((j) => (j.id === updated.id ? updated : j)),
      );
      // The row left the terminal set, so its checkbox goes with it: kept,
      // the finished row would come back pre-selected under the sel-bar.
      setSelected((prev) => {
        if (!prev.has(job.id)) {
          return prev;
        }
        const next = new Set(prev);
        next.delete(job.id);
        return next;
      });
      toast.success(`已重新入队：${jobLabel(job)}`);
      onJobsChanged?.();
    } catch (err) {
      toast.error(toErrorMessage(err));
    }
  }

  async function handleBackfillPackage(job: DownloadJob) {
    if (backfilling.has(job.id)) {
      return;
    }
    setBackfilling((prev) => {
      const next = new Set(prev);
      next.add(job.id);
      return next;
    });
    try {
      const updated = await api.backfillOfflinePackage(job.id);
      invalidateInFlightLoad();
      setAllJobs((prev) =>
        prev.map((j) => (j.id === updated.id ? updated : j)),
      );
      const summary = offlinePackageSummary(updated);
      if (summary?.complete) {
        toast.success("离线包已补全");
      } else {
        toast.info(summary?.label ?? "离线包已更新");
      }
      onJobsChanged?.();
    } catch (err) {
      toast.error(toErrorMessage(err));
    } finally {
      setBackfilling((prev) => {
        const next = new Set(prev);
        next.delete(job.id);
        return next;
      });
    }
  }

  function clearConfirmMessage(scope: ClearScope): string {
    if (scope === "failed") {
      return `将清除 ${failedCount} 条失败记录。只移除任务记录，本地文件不受影响。`;
    }
    if (scope === "done") {
      return `将清除 ${doneCount} 条已完成记录。已下载的本地文件不会被删除。`;
    }
    return `将清除 ${finishedTotal} 条历史记录（已完成 ${doneCount}、失败 ${failedCount}）。已下载的本地文件不会被删除。`;
  }

  async function handleClearFinished(scope: ClearScope) {
    if (bulkBusyRef.current) {
      return;
    }
    bulkBusyRef.current = true;
    setBulkBusy(true);
    const inScope = (status: JobStatus) =>
      scope === "all"
        ? status === "done" || status === "failed"
        : status === scope;
    const clearedJobs = visibleJobs.filter((j) => inScope(j.status));
    try {
      const result = await api.clearFinishedJobs(
        null,
        scope === "all" ? null : scope,
      );
      setConfirmClear(null);
      // The backend only clears done/failed (or the scoped half of them);
      // keep every other job in state.
      setAllJobs((prev) => prev.filter((j) => !inScope(j.status)));
      setSelected((prev) => {
        const next = new Set(prev);
        for (const job of clearedJobs) {
          next.delete(job.id);
        }
        return next;
      });
      const remainingStatuses = allJobs.filter((j) => !inScope(j.status));
      if (
        statusFilter !== "all" &&
        !remainingStatuses.some((j) => j.status === statusFilter)
      ) {
        setStatusFilter("all");
      }
      toast.success(`已清空 ${result.cleared} 条记录`);
      // A progress-triggered load started before the DELETE could still
      // settle with rows that are now gone; one fresh snapshot replaces it
      // and any terminal-event reload armed meanwhile.
      await flushForcedReload();
      onJobsChanged?.();
    } catch (err) {
      setConfirmClear(null);
      toast.error(toErrorMessage(err));
    } finally {
      bulkBusyRef.current = false;
      setBulkBusy(false);
    }
  }

  function askClear(scope: ClearScope) {
    setMenuOpen(false);
    setConfirmClear(scope);
  }

  async function applyDelete(job: DownloadJob, choice: DeleteChoice) {
    setPendingDelete(null);
    if (choice === "cancel") {
      return;
    }

    try {
      await api.deleteJob(job.id, choice === "record_and_file");
      invalidateInFlightLoad();
      armRowFocus(job.id, new Set([job.id]));
      setAllJobs((prev) => prev.filter((j) => j.id !== job.id));
      setSelected((prev) => {
        if (!prev.has(job.id)) {
          return prev;
        }
        const next = new Set(prev);
        next.delete(job.id);
        return next;
      });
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
      await flushForcedReload();
    }
  }

  async function undoDelete(id: string) {
    ownRestoresRef.current.add(id);
    try {
      await api.restoreDeletedJob(id);
      toast.success("已恢复任务记录");
    } catch (err) {
      ownRestoresRef.current.delete(id);
      toast.error(toErrorMessage(err));
    } finally {
      // The restore's own event is consumed against the recorded id, so
      // this is the one reload that lands the row, after a failed call too
      // (a lost response must not leave the list without its restored row).
      dropInFlightLoad();
      scheduleForcedReload();
    }
  }

  // Group/multi deletes are explicitly non-atomic: walk the rows in order
  // through delete_job, keep the first failure, and let the caller decide
  // between an optimistic removal and a forced reload.
  async function deleteJobList(
    jobs: DownloadJob[],
    deleteFile: boolean,
  ): Promise<{ succeeded: DownloadJob[]; firstError: unknown | null }> {
    const succeeded: DownloadJob[] = [];
    let firstError: unknown | null = null;
    for (const job of jobs) {
      try {
        await api.deleteJob(job.id, deleteFile);
        succeeded.push(job);
      } catch (err) {
        firstError ??= err;
      }
    }
    return { succeeded, firstError };
  }

  async function undoDeletedJobs(ids: string[]) {
    let restored = 0;
    let failed = 0;
    for (const id of ids) {
      ownRestoresRef.current.add(id);
      try {
        await api.restoreDeletedJob(id);
        restored += 1;
      } catch {
        ownRestoresRef.current.delete(id);
        failed += 1;
      }
    }
    if (failed === 0) {
      toast.success(`已恢复 ${restored} 条任务记录`);
    } else if (restored > 0) {
      toast.error(`已恢复 ${restored} 条，${failed} 条未能恢复`);
    } else {
      toast.error(`撤销失败：${failed} 条记录未能恢复`);
    }
    // Every per-row restored event is consumed against its recorded id,
    // whenever it arrives; one trailing forced reload lands them all.
    dropInFlightLoad();
    scheduleForcedReload();
    onJobsChanged?.();
  }

  function undoToast(ids: string[]) {
    if (ids.length === 0 || ids.length > HISTORY_UNDO_CAP) {
      return undefined;
    }
    return {
      action: {
        label: "撤销",
        onClick: () => void undoDeletedJobs(ids),
      },
      duration: 8000,
    };
  }

  async function applyDeleteBatch(batchId: string, choice: DeleteChoice) {
    setPendingDeleteBatch(null);
    if (choice === "cancel" || bulkBusyRef.current) {
      return;
    }
    // Only terminal rows are removed; active children keep downloading and
    // stay in the pinned in-progress group.
    const kids = visibleJobs.filter(
      (j) =>
        j.batch_id === batchId &&
        (j.status === "done" || j.status === "failed"),
    );
    if (kids.length === 0) {
      return;
    }
    bulkBusyRef.current = true;
    setBulkBusy(true);
    const deleteFile = choice === "record_and_file";
    try {
      const { succeeded, firstError } = await deleteJobList(kids, deleteFile);
      const ids = new Set(succeeded.map((j) => j.id));
      if (succeeded.length > 0) {
        // A deleted row must not be resurrected by a snapshot started before
        // the delete loop; the optimistic filter below drops it locally.
        invalidateInFlightLoad();
        setExpanded((prev) => {
          if (!prev.has(batchId)) {
            return prev;
          }
          const next = new Set(prev);
          next.delete(batchId);
          return next;
        });
        setSelected((prev) => {
          const next = new Set(prev);
          for (const id of ids) {
            next.delete(id);
          }
          return next;
        });
        // The batch header (the dialog's opener) goes with its last rows.
        armRowFocus(batchId, new Set([...ids, batchId]));
        setAllJobs((prev) => prev.filter((j) => !ids.has(j.id)));
      }
      onJobsChanged?.();
      const undoOpts = deleteFile
        ? undefined
        : undoToast(succeeded.map((j) => j.id));
      if (firstError === null) {
        toast.success(
          deleteFile
            ? `已删除 ${succeeded.length} 条批次记录和本地文件`
            : `已删除 ${succeeded.length} 条批次记录 · 本地文件不受影响`,
          undoOpts,
        );
      } else if (succeeded.length === 0) {
        toast.error(toErrorMessage(firstError));
        await flushForcedReload();
      } else {
        const failed = kids.length - succeeded.length;
        toast.error(
          `已删除 ${succeeded.length} 条，${failed} 条删除失败：${toErrorMessage(firstError)}`,
          undoOpts,
        );
        await flushForcedReload();
      }
    } finally {
      bulkBusyRef.current = false;
      setBulkBusy(false);
    }
  }

  async function applyDeleteSelected(choice: DeleteChoice) {
    setPendingDeleteSelected(false);
    if (choice === "cancel" || bulkBusyRef.current) {
      return;
    }
    const jobs = selectedJobs;
    if (jobs.length === 0) {
      return;
    }
    bulkBusyRef.current = true;
    setBulkBusy(true);
    try {
      const { succeeded, firstError } = await deleteJobList(jobs, false);
      const ids = new Set(succeeded.map((j) => j.id));
      if (succeeded.length > 0) {
        // A deleted row must not be resurrected by a snapshot started before
        // the delete loop; the optimistic filter below drops it locally.
        invalidateInFlightLoad();
        setSelected((prev) => {
          const next = new Set(prev);
          for (const id of ids) {
            next.delete(id);
          }
          return next;
        });
        // Deleting the whole selection unmounts the sel-bar whose delete button
        // opened the dialog.
        armRowFocus(jobs[0].id, ids);
        setAllJobs((prev) => prev.filter((j) => !ids.has(j.id)));
      }
      onJobsChanged?.();
      // Checkboxes exist only on terminal rows, so every deleted id is in
      // the backend's session graveyard and can be restored.
      const undoOpts = undoToast(succeeded.map((j) => j.id));
      if (firstError === null) {
        toast.success(
          `已删除 ${succeeded.length} 条任务记录 · 本地文件不受影响`,
          undoOpts,
        );
      } else if (succeeded.length === 0) {
        toast.error(toErrorMessage(firstError));
        await flushForcedReload();
      } else {
        const failed = jobs.length - succeeded.length;
        toast.error(
          `已删除 ${succeeded.length} 条，${failed} 条删除失败：${toErrorMessage(firstError)}`,
          undoOpts,
        );
        await flushForcedReload();
      }
    } finally {
      bulkBusyRef.current = false;
      setBulkBusy(false);
    }
  }

  function renderByLine(job: DownloadJob, uploaderOverride?: string) {
    return (
      <span className="h-by">
        <span className="src-glyph">
          <SourceGlyph
            icon={job.platform === "youtube" ? "youtube" : "bilibili"}
          />
        </span>
        <span className="h-uploader">
          {uploaderOverride ?? (job.uploader || "上传者未知")}
        </span>
      </span>
    );
  }

  function renderFormatTag(job: DownloadJob) {
    const tag = historyFormatTag(job);
    if (!tag) {
      return null;
    }
    return (
      <>
        <span className="sep" aria-hidden="true">·</span>
        <span className="tag fmt">{tag.label}</span>
        {tag.hires && <span className="tag hires">Hi-Res</span>}
      </>
    );
  }

  function renderStatusBadge(job: DownloadJob) {
    const pct = roundPct(job.progress);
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
      <span
        className={`h-status ${statusClass}`}
        role="img"
        aria-label={statusLabel}
        title={statusLabel}
      >
        {statusIcon}
      </span>
    );
  }

  function renderMeta(
    job: DownloadJob,
    active: boolean,
    sectionAnchor: DownloadJob | null = null,
  ) {
    if (active) {
      const pct = roundPct(job.progress);
      const speed = job.status === "running" ? formatSpeed(job.speed) : null;
      const eta = job.status === "running" ? formatEta(job.eta) : null;
      const bytes =
        job.status === "running" &&
        job.downloaded_bytes != null &&
        job.total_bytes != null
          ? `${formatBytes(job.downloaded_bytes)} / ${formatBytes(job.total_bytes)}`
          : null;
      return (
        <p className="h-meta">
          {renderByLine(job)}
          <span className="sep" aria-hidden="true">·</span>
          <span className={`q-chip ${job.status}`} aria-hidden="true">
            {STATUS_LABEL[job.status]}
            {job.status === "running" && ` ${pct}%`}
          </span>
          {speed && <span className="h-num">{speed}</span>}
          {eta && <span className="h-num">剩余 {eta}</span>}
          {bytes && <span className="h-num">{bytes}</span>}
        </p>
      );
    }
    return (
      <p className="h-meta">
        {renderByLine(job)}
        <span className="sep" aria-hidden="true">·</span>
        <span>{formatHistoryTime(job, undefined, sectionAnchor)}</span>
        {renderFormatTag(job)}
        {job.file_size ? (
          <>
            <span className="sep" aria-hidden="true">·</span>
            <span className="h-size">{formatBytes(job.file_size)}</span>
          </>
        ) : null}
        {renderOfflinePackage(job)}
      </p>
    );
  }

  function renderOfflinePackage(job: DownloadJob) {
    const summary = offlinePackageSummary(job);
    if (!summary) {
      return null;
    }
    return (
      <>
        <span className="sep" aria-hidden="true">·</span>
        <span className="h-pkg" title={summary.detail}>
          {summary.label}
        </span>
      </>
    );
  }

  function renderRow(
    job: DownloadJob,
    active: boolean,
    sectionAnchor: DownloadJob | null = null,
  ) {
    const checked = selectedIds.has(job.id);
    const pct = roundPct(job.progress);
    // P1 of a multi-P batch carries a page badge too; collection batch
    // children are distinct videos and never do.
    const showPage = historyJobShowsPage(job, multiPageIds);
    const label = jobLabel(job);
    const pkgSummary = offlinePackageSummary(job);
    const actions = active ? (
      <>
        <IconButton
          icon={Pause}
          label="暂停"
          action="pause-job"
          onClick={() => void handlePause(job)}
        />
        <IconButton
          icon={X}
          label="取消"
          action="cancel-job"
          onClick={() => setPendingCancel(job)}
        />
      </>
    ) : job.status === "failed" ? (
      <>
        <button
          type="button"
          className="btn btn-sm q-retry"
          data-action="retry-job"
          onClick={() => void handleRetry(job)}
        >
          <RefreshCw size={14} strokeWidth={2} />
          重试
        </button>
        <IconButton
          icon={Trash2}
          label="删除"
          danger
          action="delete-job"
          onClick={() => setPendingDelete(job)}
        />
      </>
    ) : (
      <>
        {job.output_path && (
          <>
            <IconButton
              icon={FilePlay}
              label="打开文件"
              action="open-file"
              onClick={() => void handleOpenFile(job)}
            />
            <IconButton
              icon={FolderOpen}
              label="打开文件夹"
              action="open-folder"
              onClick={() => void handleOpenFolder(job)}
            />
          </>
        )}
        {pkgSummary && !pkgSummary.complete && (
          <IconButton
            icon={PackagePlus}
            label={backfilling.has(job.id) ? "正在补全离线包…" : "补全离线包"}
            action="backfill-package"
            busy={backfilling.has(job.id)}
            disabled={backfilling.has(job.id)}
            onClick={() => void handleBackfillPackage(job)}
          />
        )}
        <IconButton
          icon={Trash2}
          label="删除"
          danger
          action="delete-job"
          onClick={() => setPendingDelete(job)}
        />
      </>
    );
    return (
      <div
        className={`h-row${job.status === "failed" ? " failed" : ""}${checked ? " selected" : ""}`}
        key={job.id}
        data-id={job.id}
      >
        {active ? (
          <span className="h-check-slot" aria-hidden="true" />
        ) : (
          <input
            type="checkbox"
            className="h-check"
            data-check="job"
            data-id={job.id}
            checked={checked}
            onChange={(e) => toggleSelected(job.id, e.target.checked)}
            aria-label={`选择 ${label}`}
          />
        )}
        {renderStatusBadge(job)}
        <ThumbTile job={job} />
        <div className="h-main">
          <p className="h-title" title={label}>
            {showPage && <span className="p-badge">P{job.page_index}</span>}
            <span className="h-title-text">{job.title}</span>
          </p>
          {renderMeta(job, active, sectionAnchor)}
          {job.status === "failed" && job.error && (
            <p className="h-err" title={job.error}>
              <span className="h-err-t">{job.error}</span>
            </p>
          )}
          {job.status === "running" && (
            <div className="progress">
              <span style={{ width: `${pct}%` }} />
            </div>
          )}
        </div>
        <div className={`h-actions${active ? " always" : ""}`}>{actions}</div>
      </div>
    );
  }

  function renderBatchBadge(entity: HistoryBatchEntity) {
    const { summary } = entity;
    const cls =
      summary.failed > 0
        ? "failed"
        : summary.active > 0
          ? "active"
          : "done";
    const label =
      summary.failed > 0
        ? "批次有失败"
        : summary.active > 0
          ? "批次进行中"
          : "批次完成";
    const icon =
      summary.failed > 0 ? (
        <X size={14} strokeWidth={2} />
      ) : summary.active > 0 ? (
        <Clock size={14} strokeWidth={2} />
      ) : (
        <Check size={14} strokeWidth={2} />
      );
    return (
      <span
        className={`h-status ${cls}`}
        role="img"
        aria-label={label}
        title={label}
      >
        {icon}
      </span>
    );
  }

  function renderBatch(entity: HistoryBatchEntity) {
    const { summary } = entity;
    const first = summary.first;
    const isExpanded = expanded.has(entity.batchId);
    // Selection covers the whole batch's finished rows, not just the rows the
    // current filter or render window shows, matching the batch-delete scope.
    const selectionIds = entity.jobs
      .filter((j) => j.status === "done" || j.status === "failed")
      .map((j) => j.id);
    const allSel =
      selectionIds.length > 0 &&
      selectionIds.every((id) => selectedIds.has(id));
    const someSel = selectionIds.some((id) => selectedIds.has(id));
    const hasFolder = entity.jobs.some((j) => j.output_path);
    const formatTag = historyFormatTag(first);
    // Under a filter the visible rows may be older than summary.latest; the
    // row sits in the section of its newest visible child, so show that time.
    const timeJob = latestHistoryJob(entity.visible) ?? summary.latest;
    const countBadge = entity.multiPage
      ? `${summary.total} P`
      : `${summary.total} 项`;
    const uploaders = [
      ...new Set(entity.jobs.map((j) => j.uploader.trim()).filter(Boolean)),
    ];
    // Collections show one shared uploader over every row, "多位 UP 主" when
    // rows disagree, and fall back to the first row when none is recorded.
    const uploaderOverride = entity.multiPage
      ? undefined
      : uploaders.length > 1
        ? "多位 UP 主"
        : uploaders[0];
    return (
      <Fragment key={`batch-${entity.batchId}`}>
        <div
          className={`h-row h-group-row${summary.failed > 0 ? " failed" : ""}${someSel ? " selected" : ""}`}
          data-id={entity.batchId}
        >
          <input
            type="checkbox"
            className="h-check"
            data-check="batch"
            data-batch={entity.batchId}
            data-partial={someSel && !allSel ? "1" : undefined}
            checked={allSel}
            ref={(el) => {
              if (el) {
                el.indeterminate = someSel && !allSel;
              }
            }}
            onChange={() => toggleSelectedJobs(selectionIds, !allSel)}
            aria-label="选择批次全部记录"
          />
          {renderBatchBadge(entity)}
          <ThumbTile job={first} badge={countBadge} />
          <div
            className="h-main h-click"
            data-action="toggle-expand"
            onClick={() => toggleExpanded(entity.batchId)}
          >
            <p className="h-title" title={entity.title}>
              <span className="h-title-text">{entity.title}</span>
              {entity.multiPage && (
                <span className="p-badge">{countBadge}</span>
              )}
            </p>
            <p className="h-meta">
              {renderByLine(first, uploaderOverride)}
              <span className="sep" aria-hidden="true">·</span>
              <span>{formatHistoryTime(timeJob)}</span>
              <span className="sep" aria-hidden="true">·</span>
              <span>
                完成 {summary.done} / {summary.total}
              </span>
              {summary.failed > 0 && (
                <>
                  <span className="sep" aria-hidden="true">·</span>
                  <span className="h-fail-n">失败 {summary.failed}</span>
                </>
              )}
              {summary.active > 0 && (
                <>
                  <span className="sep" aria-hidden="true">·</span>
                  <span className="h-act-n">{summary.active} 项进行中</span>
                </>
              )}
              {formatTag && (
                <>
                  <span className="sep" aria-hidden="true">·</span>
                  <span className="tag fmt">{formatTag.label}</span>
                  {formatTag.hires && <span className="tag hires">Hi-Res</span>}
                </>
              )}
              {summary.size > 0 && (
                <>
                  <span className="sep" aria-hidden="true">·</span>
                  <span>共 {formatBytes(summary.size)}</span>
                </>
              )}
            </p>
          </div>
          <div className="h-actions">
            {hasFolder && (
              <IconButton
                icon={FolderOpen}
                label="打开文件夹"
                action="open-folder-batch"
                onClick={() => void handleOpenBatchFolder(entity)}
              />
            )}
            <IconButton
              icon={Trash2}
              label="删除批次记录"
              danger
              action="delete-batch"
              onClick={() => setPendingDeleteBatch(entity.batchId)}
            />
            <button
              type="button"
              className="icon-btn h-expand"
              data-action="toggle-expand"
              aria-expanded={isExpanded}
              aria-label={isExpanded ? "收起批次" : "展开批次"}
              title={isExpanded ? "收起批次" : "展开批次"}
              onClick={() => toggleExpanded(entity.batchId)}
            >
              <ChevronRight size={15} strokeWidth={2} />
            </button>
          </div>
        </div>
        {isExpanded && (
          <div className="h-children">
            {entity.visible.map((job) => renderRow(job, false, timeJob))}
          </div>
        )}
      </Fragment>
    );
  }

  const pendingBatchFolder = pendingBatch
    ? pendingBatch.dirs.length === 0
      ? null
      : pendingBatch.dirs.length === 1
        ? `${pendingBatch.dirs[0]}/`
        : `${pendingBatch.dirs[0]}/ 等 ${pendingBatch.dirs.length} 个目录`
    : null;

  return (
    <div className="history-page" ref={rootRef}>
      <div className="history-head">
        <h2 className="history-title" ref={titleRef} tabIndex={-1}>
          下载历史
        </h2>
        {finishedTotal > 0 && (
          <div
            className="menu-wrap"
            ref={menuRef}
            onKeyDown={moveMenuFocus}
            onBlur={(event) => {
              // Focus leaving the wrapper (Tab past the trigger or the last
              // item) closes the menu; the browser has already moved focus.
              if (focusLeftMenu(event.currentTarget, event.relatedTarget)) {
                setMenuOpen(false);
              }
            }}
          >
            <button
              type="button"
              className="btn btn-ghost danger history-clear"
              data-action="clear-finished"
              ref={clearButtonRef}
              aria-haspopup="menu"
              aria-expanded={menuOpen}
              disabled={bulkBusy}
              onClick={() => setMenuOpen((open) => !open)}
            >
              清空记录
              <ChevronDown size={13} strokeWidth={2} />
            </button>
            {menuOpen && (
              <div
                className="menu"
                role="menu"
                onMouseDown={(event) => {
                  // A press on the padding or the separator must not move
                  // focus off the focused item: that blur reads as focus
                  // leaving and would close the menu before the click lands.
                  if (menuPressKeepsFocus(event.target as Element)) {
                    event.preventDefault();
                  }
                }}
              >
                {/* Items take focus by arrow key only; tabIndex -1 keeps Tab
                    moving past the menu (see moveMenuFocus). */}
                <button
                  type="button"
                  className="menu-item"
                  role="menuitem"
                  tabIndex={-1}
                  data-action="clear-scope"
                  data-scope="failed"
                  onClick={() => askClear("failed")}
                >
                  清空失败记录<span className="count">{failedCount}</span>
                </button>
                <button
                  type="button"
                  className="menu-item"
                  role="menuitem"
                  tabIndex={-1}
                  data-action="clear-scope"
                  data-scope="done"
                  onClick={() => askClear("done")}
                >
                  清空已完成记录<span className="count">{doneCount}</span>
                </button>
                <div className="menu-sep" role="separator" />
                <button
                  type="button"
                  className="menu-item danger"
                  role="menuitem"
                  tabIndex={-1}
                  data-action="clear-scope"
                  data-scope="all"
                  onClick={() => askClear("all")}
                >
                  清空全部记录
                  <span className="count">{finishedTotal}</span>
                </button>
              </div>
            )}
          </div>
        )}
      </div>

      <div className="history-toolbar">
        <div className="h-toolbar-left">
          <div className="history-search">
            <Search size={15} strokeWidth={2} />
            <input
              type="search"
              aria-label="搜索历史"
              placeholder="搜索标题、UP 主或文件名…"
              value={query}
              onChange={(e) => setQuery(e.target.value)}
            />
          </div>
          <Segmented
            options={[
              { value: "all", label: `全部 ${counts.all}` },
              { value: "done", label: `完成 ${counts.done}` },
              { value: "failed", label: `失败 ${counts.failed}` },
            ]}
            value={statusFilter}
            ariaLabel="状态筛选"
            onChange={(v) => setStatusFilter(v)}
          />
        </div>
        {totalSize > 0 && (
          <span className="h-total">占用 {formatBytes(totalSize)}</span>
        )}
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
          desc="去主页粘贴一个视频链接试试"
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
        <section className="h-group">
          <p className="h-day">
            <span className="h-day-label">进行中</span>
            <span className="h-day-sum">{activeJobs.length} 项</span>
          </p>
          <div className={`h-card${selectedCount > 0 ? " selecting" : ""}`}>
            {activeJobs.map((job) => renderRow(job, true))}
          </div>
        </section>
      )}

      {groups.map((group) => (
        <section className="h-group" key={group.label}>
          <p className="h-day">
            <span className="h-day-label">{group.label}</span>
            <span className="h-day-sum">
              {group.count} 项
              {group.size > 0 ? ` · ${formatBytes(group.size)}` : ""}
            </span>
          </p>
          <div className={`h-card${selectedCount > 0 ? " selecting" : ""}`}>
            {group.entities.map((entity) =>
              entity.kind === "batch"
                ? renderBatch(entity)
                : renderRow(entity.job, false),
            )}
          </div>
        </section>
      ))}

      {!loading && hiddenCount > 0 && (
        <div className="history-more">
          <button
            type="button"
            className="btn btn-outline history-load-more"
            data-action="history-load-more"
            onClick={() => {
              const next = renderLimit + 200;
              lastRenderLimit = next;
              setRenderLimit(next);
            }}
          >
            显示更多（还有 {hiddenCount} 条）
          </button>
        </div>
      )}

      {selectedCount > 0 && (
        <div className="sel-bar" role="region" aria-label="批量操作">
          <span className="sel-count">已选 {selectedCount} 项</span>
          <span className="sel-div" aria-hidden="true" />
          <button
            type="button"
            className="btn-text btn-danger"
            data-action="delete-selected"
            onClick={() => setPendingDeleteSelected(true)}
          >
            删除记录
          </button>
          <button
            type="button"
            className="btn-text"
            data-action="clear-selection"
            onClick={() => setSelected(new Set())}
          >
            取消选择
          </button>
        </div>
      )}

      <ConfirmDialog
        open={confirmClear !== null}
        opener={clearButtonRef.current}
        title="清空下载历史"
        message={confirmClear ? clearConfirmMessage(confirmClear) : ""}
        confirmLabel="清空"
        cancelLabel="关闭"
        danger
        busy={bulkBusy}
        onCancel={() => {
          if (!bulkBusy) setConfirmClear(null);
        }}
        onConfirm={() => {
          if (confirmClear) {
            void handleClearFinished(confirmClear);
          }
        }}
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
          pendingDelete &&
          (pendingDelete.status === "pending" ||
            pendingDelete.status === "running")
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

      <HistoryDeleteDialog
        open={pendingBatch !== null}
        heading="删除批次记录"
        desc={
          pendingBatch
            ? `「${pendingBatch.title}」共 ${pendingBatch.count} 条记录。`
            : ""
        }
        folderPath={pendingBatchFolder}
        recordLabel="只删除记录"
        fileLabel={pendingBatchFolder ? "删除记录和本地文件" : null}
        busy={bulkBusy}
        onChoose={(choice) => {
          if (pendingDeleteBatch !== null) {
            void applyDeleteBatch(pendingDeleteBatch, choice);
          } else {
            setPendingDeleteBatch(null);
          }
        }}
      />

      <HistoryDeleteDialog
        open={pendingDeleteSelected && selectedCount > 0}
        heading="删除所选记录"
        desc={`将删除所选的 ${selectedCount} 条任务记录。只移除任务记录，本地文件不受影响。`}
        recordLabel={`删除 ${selectedCount} 条记录`}
        busy={bulkBusy}
        onChoose={(choice) => void applyDeleteSelected(choice)}
      />
    </div>
  );
}
