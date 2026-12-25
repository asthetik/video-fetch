import { useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import { Clock, Lock, PanelRightClose, Search } from "lucide-react";
import { useBilibiliSelection } from "../hooks/useBilibiliSelection";
import { toErrorMessage } from "../lib/asyncAction";
import {
  computeWorkbenchGeometry,
  isEscapeBlockedTarget,
  isFocusInBatchBar,
  isImeComposing,
  isWorkbenchHeadStuck,
  pageShellTransformOffset,
  revealAboveBatchBar,
  shouldCloseWorkbenchOnEscape,
  workbenchOffsetTop,
} from "../lib/bilibiliScroll";
import {
  FAVORITE_PAGE_REQUEST_GAP_MS,
  isAuthExpiredError,
  validateFavoriteKeyword,
  type FavoriteOrder,
} from "../lib/bilibiliFavorites";
import {
  folderListErrorText,
  railFolderErrorRole,
  railFolderLoadingRole,
  workbenchSubtitle,
} from "../lib/bilibiliWorkbenchStatus";
import { formatDate, formatDuration, formatPlayCount } from "../lib/spaceFormat";
import { api } from "../lib/tauri";
import type { CollectionVideoItem, FavoriteFolder } from "../types";
import { BatchFormatDialog } from "./BatchFormatDialog";
import { BackToTopButton } from "./BackToTopButton";
import { CoverThumb } from "./CoverThumb";

export type CollectionViewKind = "favorites" | "watchlater";

interface BilibiliCollectionsViewProps {
  view: CollectionViewKind;
  /** Bumped only by explicit top-entry clicks so rail switches do not remount. */
  viewRequest: number;
  active?: boolean;
  onEnqueued: (count: number) => void;
  onAuthInvalid: () => void;
  onHide: () => void;
  onEntryChange: (view: CollectionViewKind) => void;
}

type ActiveTarget = "watchlater" | number | null;

function folderInitial(title: string): string {
  const first = Array.from(title.trim())[0];
  return first || "收";
}

function folderTint(id: number): number {
  return Math.abs(id) % 6;
}

export function BilibiliCollectionsView({
  view,
  viewRequest,
  active = true,
  onEnqueued,
  onAuthInvalid,
  onHide,
  onEntryChange,
}: BilibiliCollectionsViewProps) {
  const [folders, setFolders] = useState<FavoriteFolder[]>([]);
  const [foldersLoading, setFoldersLoading] = useState(true);
  const [foldersError, setFoldersError] = useState<string | null>(null);
  const foldersRef = useRef(folders);
  foldersRef.current = folders;
  const foldersRequestRef = useRef(0);

  const [activeTarget, setActiveTarget] = useState<ActiveTarget>(
    view === "watchlater" ? "watchlater" : null,
  );
  const [items, setItems] = useState<CollectionVideoItem[]>([]);
  const [folderTotal, setFolderTotal] = useState(0);
  const [watchTotal, setWatchTotal] = useState<number | null>(null);
  const [hasMore, setHasMore] = useState(false);
  const [limitReached, setLimitReached] = useState(false);
  const [skippedTotal, setSkippedTotal] = useState(0);
  const [order, setOrder] = useState<FavoriteOrder>("mtime");
  const [keyword, setKeyword] = useState("");
  const [searchInput, setSearchInput] = useState("");
  const [searchError, setSearchError] = useState<string | null>(null);
  const [loading, setLoading] = useState(view === "watchlater");
  const [moreLoading, setMoreLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [moreError, setMoreError] = useState<string | null>(null);
  const [dialogOpen, setDialogOpen] = useState(false);
  const [enqueueError, setEnqueueError] = useState<string | null>(null);
  const [summary, setSummary] = useState<string | null>(null);
  const [failedItems, setFailedItems] = useState<
    { bvid: string; error: string }[]
  >([]);
  const [headStuck, setHeadStuck] = useState(false);
  const [scrollRestoreSignal, setScrollRestoreSignal] = useState(0);
  const [restoreMinHeight, setRestoreMinHeight] = useState<number | null>(null);
  const requestIdRef = useRef(0);
  const inFlightRef = useRef(false);
  const pacingRef = useRef({ lastRequestAt: 0 });
  const pageRef = useRef(1);
  const failedReqRef = useRef<{ pn: number; append: boolean }>({
    pn: 1,
    append: false,
  });
  const lastFolderRef = useRef<number | null>(null);
  const summaryRef = useRef<HTMLParagraphElement>(null);
  const enqueueErrorRef = useRef<HTMLParagraphElement>(null);
  // Set when clearing the submitted rows unmounts a batch bar that holds
  // focus; the summary takes focus once it commits.
  const pendingSummaryFocusRef = useRef(false);
  const rootRef = useRef<HTMLElement>(null);
  const headRef = useRef<HTMLDivElement>(null);
  const titleRef = useRef<HTMLHeadingElement>(null);
  const pendingTitleFocusRef = useRef(false);
  const searchInputRef = useRef<HTMLInputElement>(null);
  // Live panel identity for async enqueue replies: a reply applies its
  // summary/failure detail only while the submitted target, filter and order
  // are still the displayed panel.
  const activeTargetRef = useRef(activeTarget);
  activeTargetRef.current = activeTarget;
  const keywordRef = useRef(keyword);
  keywordRef.current = keyword;
  const orderRef = useRef(order);
  orderRef.current = order;
  const activeRef = useRef(active);
  const dialogOpenRef = useRef(dialogOpen);
  const onHideRef = useRef(onHide);
  const pageScrollRef = useRef(0);
  const pendingScrollTopRef = useRef<number | null>(null);
  const pendingRestoreRef = useRef<{
    requestId: number;
    top: number;
    settled: boolean;
  } | null>(null);
  const failedRestoreTopRef = useRef<number | null>(null);
  const wasActiveRef = useRef(active);
  const mountedRef = useRef(false);
  const scrollRafRef = useRef<number | null>(null);
  activeRef.current = active;
  dialogOpenRef.current = dialogOpen;
  onHideRef.current = onHide;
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

  const updateScrollUi = useCallback(() => {
    const root = rootRef.current;
    const main = root?.closest<HTMLElement>(".main") ?? null;
    const head = headRef.current;
    if (!root || !main || !head || !activeRef.current) {
      setHeadStuck((prev) => (prev ? false : prev));
      return;
    }
    const mainRect = main.getBoundingClientRect();
    const rootRect = root.getBoundingClientRect();
    const headRect = head.getBoundingClientRect();
    const shellRect =
      root.closest<HTMLElement>(".page-shell")?.getBoundingClientRect() ?? null;
    const next = isWorkbenchHeadStuck(
      computeWorkbenchGeometry({
        scrollTop: main.scrollTop,
        mainTop: mainRect.top,
        mainClientTop: main.clientTop,
        workbenchTop: rootRect.top,
        workbenchBottom: rootRect.bottom,
        headTop: headRect.top,
        pageShellTop: shellRect?.top ?? null,
      }),
    );
    setHeadStuck((prev) => (prev === next ? prev : next));
  }, []);

  const scheduleScrollUi = useCallback(() => {
    if (scrollRafRef.current !== null) return;
    scrollRafRef.current = window.requestAnimationFrame(() => {
      scrollRafRef.current = null;
      updateScrollUi();
    });
  }, [updateScrollUi]);

  const scrollToWorkbench = useCallback(
    ({
      focusTitle = true,
      armPending = false,
    }: { focusTitle?: boolean; armPending?: boolean } = {}) => {
      const root = rootRef.current;
      const main = root?.closest<HTMLElement>(".main") ?? null;
      if (!root || !main) return;
      const mainRect = main.getBoundingClientRect();
      const rootRect = root.getBoundingClientRect();
      const shellRect =
        root
          .closest<HTMLElement>(".page-shell")
          ?.getBoundingClientRect() ?? null;
      const transformOffset = pageShellTransformOffset(
        mainRect.top,
        main.clientTop,
        main.scrollTop,
        shellRect?.top ?? null,
      );
      const top = workbenchOffsetTop(
        mainRect.top + main.clientTop,
        rootRect.top - transformOffset,
        main.scrollTop,
      );
      const targetTop = Math.max(0, top);
      main.scrollTop = targetTop;
      pageScrollRef.current = targetTop;
      if (armPending) {
        pendingScrollTopRef.current = targetTop;
        pendingRestoreRef.current = null;
        failedRestoreTopRef.current = null;
      } else if (
        pendingRestoreRef.current &&
        !pendingRestoreRef.current.settled
      ) {
        // A newer scroll command arrived while a reload-bound restore is still
        // pending: keep the binding so the reload settles at the new target.
        pendingRestoreRef.current.top = targetTop;
        pendingScrollTopRef.current = null;
      } else {
        pendingScrollTopRef.current = null;
        pendingRestoreRef.current = null;
        failedRestoreTopRef.current = null;
      }
      if (focusTitle) {
        titleRef.current?.focus({ preventScroll: true });
      }
      scheduleScrollUi();
    },
    [scheduleScrollUi],
  );

  const loadFolders = useCallback(async () => {
    const requestId = foldersRequestRef.current + 1;
    foldersRequestRef.current = requestId;
    setFoldersLoading(true);
    setFoldersError(null);
    try {
      const list = await api.bilibiliFavoritesFolders();
      if (foldersRequestRef.current !== requestId) return;
      setFolders(list);
    } catch (err) {
      if (foldersRequestRef.current !== requestId) return;
      const message = toErrorMessage(err);
      // Keep a retryable error when a stale -101 is reconciled against a newer
      // logged-in session and the workbench stays open.
      setFoldersError(message);
      if (isAuthExpiredError(err)) {
        onAuthInvalid();
      }
    } finally {
      if (foldersRequestRef.current === requestId) {
        setFoldersLoading(false);
      }
    }
  }, [onAuthInvalid]);

  useEffect(() => {
    void loadFolders();
    return () => {
      foldersRequestRef.current += 1;
    };
  }, [loadFolders]);

  const loadWatchLater = useCallback(async () => {
    if (inFlightRef.current) return;
    inFlightRef.current = true;
    const requestId = requestIdRef.current + 1;
    requestIdRef.current = requestId;
    setLoading(true);
    setError(null);
    let failed = false;
    try {
      const elapsed = Math.max(
        0,
        Date.now() - pacingRef.current.lastRequestAt,
      );
      const wait = Math.max(
        0,
        Math.min(
          FAVORITE_PAGE_REQUEST_GAP_MS,
          FAVORITE_PAGE_REQUEST_GAP_MS - elapsed,
        ),
      );
      if (wait > 0) {
        await new Promise<void>((resolve) => setTimeout(resolve, wait));
      }
      if (requestIdRef.current !== requestId) return;
      pacingRef.current.lastRequestAt = Date.now();
      const page = await api.bilibiliWatchlater(order, keyword);
      if (requestIdRef.current !== requestId) return;
      setItems(page.items);
      setWatchTotal(page.total);
      setSkippedTotal(page.skipped_count);
      clearSelection();
    } catch (err) {
      if (requestIdRef.current !== requestId) return;
      const message = toErrorMessage(err);
      failed = true;
      setError(message);
      if (isAuthExpiredError(err)) {
        onAuthInvalid();
      }
    } finally {
      if (requestIdRef.current === requestId) {
        inFlightRef.current = false;
        setLoading(false);
        if (pendingRestoreRef.current?.requestId === requestId) {
          if (failed) {
            failedRestoreTopRef.current = pendingRestoreRef.current.top;
          }
          pendingRestoreRef.current.settled = true;
          setScrollRestoreSignal((n) => n + 1);
        }
      }
    }
  }, [onAuthInvalid, clearSelection, order, keyword]);

  const loadFolderPage = useCallback(
    async (
      folderId: number,
      pn: number,
      append: boolean,
      kw: string,
      ord: FavoriteOrder,
    ) => {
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
      let failed = false;
      try {
        const elapsed = Math.max(
          0,
          Date.now() - pacingRef.current.lastRequestAt,
        );
        const wait = Math.max(
          0,
          Math.min(
            FAVORITE_PAGE_REQUEST_GAP_MS,
            FAVORITE_PAGE_REQUEST_GAP_MS - elapsed,
          ),
        );
        if (wait > 0) {
          await new Promise<void>((resolve) => setTimeout(resolve, wait));
        }
        if (requestIdRef.current !== requestId) return;
        pacingRef.current.lastRequestAt = Date.now();
        const page = await api.bilibiliFavoriteVideos(
          folderId,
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
        failedReqRef.current = { pn, append };
        failed = true;
        if (append) {
          setMoreError(message);
        } else {
          setError(message);
        }
        if (isAuthExpiredError(err)) {
          onAuthInvalid();
        }
      } finally {
        if (requestIdRef.current === requestId) {
          inFlightRef.current = false;
          setLoading(false);
          setMoreLoading(false);
          if (pendingRestoreRef.current?.requestId === requestId) {
            if (failed) {
              failedRestoreTopRef.current = pendingRestoreRef.current.top;
            }
            pendingRestoreRef.current.settled = true;
            setScrollRestoreSignal((n) => n + 1);
          }
        }
      }
    },
    [onAuthInvalid],
  );

  // Loader identities are kept in refs so the reset effect depends only on
  // primitive triggers; a caller identity change must never retrigger a fetch.
  const loadFolderPageRef = useRef(loadFolderPage);
  loadFolderPageRef.current = loadFolderPage;
  const loadWatchLaterRef = useRef(loadWatchLater);
  loadWatchLaterRef.current = loadWatchLater;
  const updateSelectedRef = useRef(updateSelected);
  updateSelectedRef.current = updateSelected;

  useEffect(() => {
    const pendingTop = pendingScrollTopRef.current;
    const card =
      pendingTop !== null
        ? rootRef.current?.querySelector<HTMLElement>(".bili-wb-main")
        : null;
    const cardHeight = card?.getBoundingClientRect().height ?? 0;
    pendingScrollTopRef.current = null;
    pendingRestoreRef.current = null;
    failedRestoreTopRef.current = null;
    // Keep the loading card tall enough to hold the pending scroll target;
    // otherwise clearing the rows clamps the viewport to the page top until
    // the matching reload settles.
    setRestoreMinHeight(
      pendingTop !== null && cardHeight > 0 ? Math.ceil(cardHeight) : null,
    );
    requestIdRef.current += 1;
    inFlightRef.current = false;
    pageRef.current = 1;
    setItems([]);
    setHasMore(false);
    setLimitReached(false);
    setSkippedTotal(0);
    setError(null);
    setMoreError(null);
    setSummary(null);
    setEnqueueError(null);
    setFailedItems([]);
    setDialogOpen(false);
    setSearchError(null);
    updateSelectedRef.current(new Map(), false);
    if (activeTarget === null) {
      setLoading(false);
      setFolderTotal(0);
    } else if (activeTarget === "watchlater") {
      setFolderTotal(0);
      void loadWatchLaterRef.current();
    } else {
      const folder = foldersRef.current.find(
        (candidate) => candidate.id === activeTarget,
      );
      setFolderTotal(folder?.media_count ?? 0);
      void loadFolderPageRef.current(activeTarget, 1, false, keyword, order);
    }
    if (pendingTop !== null) {
      // The loaders assign the new request id synchronously before their
      // first await; bind the pending target to that request so the restore
      // waits for the matching settle instead of a pre-reset render.
      pendingRestoreRef.current = {
        requestId: requestIdRef.current,
        top: pendingTop,
        settled: activeTarget === null,
      };
      if (activeTarget === null) {
        setScrollRestoreSignal((n) => n + 1);
      }
    }
    return () => {
      requestIdRef.current += 1;
      inFlightRef.current = false;
    };
  }, [activeTarget, keyword, order]);

  useEffect(() => {
    if (!active) {
      setDialogOpen(false);
    }
  }, [active]);

  useEffect(() => {
    const pendingFocus = pendingSummaryFocusRef.current;
    pendingSummaryFocusRef.current = false;
    if (!summary) return;
    summaryRef.current?.scrollIntoView({ block: "nearest" });
    if (summaryRef.current) revealAboveBatchBar(summaryRef.current);
    if (pendingFocus) summaryRef.current?.focus({ preventScroll: true });
  }, [summary]);

  useEffect(() => {
    const el = enqueueErrorRef.current;
    if (!el) return;
    el.scrollIntoView({ block: "nearest" });
    // The kept selection leaves the sticky batch bar mounted over the
    // scrollport bottom edge the error was just aligned to.
    revealAboveBatchBar(el);
  }, [enqueueError]);

  useEffect(() => {
    const root = rootRef.current;
    const main = root?.closest<HTMLElement>(".main") ?? null;
    if (!main) return;
    const onScroll = () => {
      if (!activeRef.current) return;
      pageScrollRef.current = main.scrollTop;
      scheduleScrollUi();
    };
    main.addEventListener("scroll", onScroll, { passive: true });
    window.addEventListener("resize", scheduleScrollUi);
    scheduleScrollUi();
    return () => {
      main.removeEventListener("scroll", onScroll);
      window.removeEventListener("resize", scheduleScrollUi);
      if (scrollRafRef.current !== null) {
        window.cancelAnimationFrame(scrollRafRef.current);
        scrollRafRef.current = null;
      }
    };
  }, [scheduleScrollUi]);

  // Sidebar page switches hide this subtree without unmounting it. Leaving
  // resets the shared scroller for the next page; returning restores the
  // saved workbench scroll position. Mounting a fresh workbench starts at 0.
  useLayoutEffect(() => {
    const wasActive = wasActiveRef.current;
    wasActiveRef.current = active;
    const main = rootRef.current?.closest<HTMLElement>(".main") ?? null;
    if (!mountedRef.current) {
      mountedRef.current = true;
      if (active && main) {
        main.scrollTop = 0;
        pageScrollRef.current = 0;
      }
    } else if (active && !wasActive) {
      if (main) {
        main.scrollTop = pageScrollRef.current;
      }
    } else if (!active && wasActive) {
      if (main) {
        main.scrollTop = 0;
      }
    }
    if (!active) {
      setHeadStuck((prev) => (prev ? false : prev));
      return;
    }
    updateScrollUi();
  }, [active, updateScrollUi]);

  // Applied after the matching reload settles and the new rows are committed,
  // before paint, so list clearing cannot clamp the target away.
  useLayoutEffect(() => {
    const pending = pendingRestoreRef.current;
    if (!pending || !pending.settled || !activeRef.current) return;
    pendingRestoreRef.current = null;
    const main = rootRef.current?.closest<HTMLElement>(".main") ?? null;
    if (!main) return;
    main.scrollTop = pending.top;
    pageScrollRef.current = pending.top;
    setRestoreMinHeight(null);
    updateScrollUi();
  }, [scrollRestoreSignal, active, updateScrollUi]);

  // Folder/Watch Later switches focus the heading only after its new text has
  // committed, so assistive tech announces the selected collection.
  useLayoutEffect(() => {
    if (!pendingTitleFocusRef.current) return;
    pendingTitleFocusRef.current = false;
    titleRef.current?.focus({ preventScroll: true });
  }, [activeTarget]);

  useEffect(() => {
    scheduleScrollUi();
  }, [items.length, loading, moreLoading, activeTarget, active, scheduleScrollUi]);

  useEffect(() => {
    function handleKeyDown(event: KeyboardEvent) {
      const root = rootRef.current;
      const shouldClose = shouldCloseWorkbenchOnEscape({
        key: event.key,
        defaultPrevented: event.defaultPrevented,
        isComposing: isImeComposing(event),
        collectionsActive: activeRef.current,
        dialogOpen: dialogOpenRef.current,
        appInert: Boolean(root?.closest("[inert]")),
        blockedTarget: isEscapeBlockedTarget(event.target),
      });
      if (!shouldClose) return;
      event.preventDefault();
      onHideRef.current();
    }
    document.addEventListener("keydown", handleKeyDown);
    return () => document.removeEventListener("keydown", handleKeyDown);
  }, []);

  const isWatch = activeTarget === "watchlater";
  const activeFolder =
    typeof activeTarget === "number"
      ? (folders.find((folder) => folder.id === activeTarget) ?? null)
      : null;

  useEffect(() => {
    onEntryChange(isWatch ? "watchlater" : "favorites");
  }, [isWatch, onEntryChange]);

  // Top-entry clicks switch the right pane without remounting the workbench;
  // rail-driven switches come back through onEntryChange and must not trigger
  // this effect (viewRequest only changes on explicit entry clicks).
  const lastViewRequestRef = useRef(viewRequest);
  useEffect(() => {
    if (viewRequest === lastViewRequestRef.current) return;
    lastViewRequestRef.current = viewRequest;
    clearSelection();
    resetQuery();
    setActiveTarget(
      view === "watchlater" ? "watchlater" : lastFolderRef.current,
    );
    pendingScrollTopRef.current = null;
    pendingRestoreRef.current = null;
    failedRestoreTopRef.current = null;
    setRestoreMinHeight(null);
    const main = rootRef.current?.closest<HTMLElement>(".main") ?? null;
    if (main) {
      main.scrollTop = 0;
      pageScrollRef.current = 0;
      scheduleScrollUi();
    }
  }, [viewRequest, view, clearSelection]);

  function resetQuery() {
    setKeyword("");
    setSearchInput("");
    setSearchError(null);
    setOrder("mtime");
  }

  function selectFolder(folder: FavoriteFolder) {
    if (activeTarget === folder.id) return;
    lastFolderRef.current = folder.id;
    clearSelection();
    resetQuery();
    setActiveTarget(folder.id);
    pendingTitleFocusRef.current = true;
    scrollToWorkbench({ armPending: true, focusTitle: false });
  }

  function selectWatchLater() {
    if (activeTarget === "watchlater") return;
    clearSelection();
    resetQuery();
    setActiveTarget("watchlater");
    pendingTitleFocusRef.current = true;
    scrollToWorkbench({ armPending: true, focusTitle: false });
  }

  function selectOrder(value: FavoriteOrder) {
    if (order === value) return;
    setOrder(value);
    scrollToWorkbench({ armPending: true, focusTitle: false });
  }

  function submitSearch(value: string) {
    const result = validateFavoriteKeyword(value);
    if (!result.ok) {
      setSearchError(result.message);
      return;
    }
    const keywordChanged = result.keyword !== keyword;
    setSearchError(null);
    setKeyword(result.keyword);
    scrollToWorkbench({
      focusTitle: false,
      armPending: keywordChanged,
    });
  }

  function clearSearch({
    scrollTop = false,
    focusSearch = false,
  }: { scrollTop?: boolean; focusSearch?: boolean } = {}) {
    const keywordChanged = keyword !== "";
    if (scrollTop) {
      scrollToWorkbench({
        focusTitle: false,
        armPending: keywordChanged,
      });
    } else if (keywordChanged) {
      const main = rootRef.current?.closest<HTMLElement>(".main") ?? null;
      pendingScrollTopRef.current = Math.max(0, main?.scrollTop ?? 0);
    }
    setKeyword("");
    setSearchInput("");
    setSearchError(null);
    if (focusSearch) {
      searchInputRef.current?.focus({ preventScroll: true });
    }
  }

  /** Retry rows unmount with their alert on activation; the heading takes
   * focus so keyboard users do not drop to the page body. */
  function focusTitleForRetry() {
    titleRef.current?.focus({ preventScroll: true });
  }

  function retryFolders() {
    focusTitleForRetry();
    void loadFolders();
  }

  function retryLoad() {
    focusTitleForRetry();
    const restoreTop = failedRestoreTopRef.current;
    if (isWatch) {
      const previousRequestId = requestIdRef.current;
      void loadWatchLater();
      if (requestIdRef.current !== previousRequestId) {
        failedRestoreTopRef.current = null;
        if (restoreTop !== null) {
          pendingRestoreRef.current = {
            requestId: requestIdRef.current,
            top: restoreTop,
            settled: false,
          };
        }
      }
      return;
    }
    if (typeof activeTarget === "number") {
      const failed = failedReqRef.current;
      const previousRequestId = requestIdRef.current;
      void loadFolderPage(
        activeTarget,
        failed.pn,
        failed.append,
        keyword,
        order,
      );
      if (requestIdRef.current !== previousRequestId) {
        failedRestoreTopRef.current = null;
        if (restoreTop !== null) {
          pendingRestoreRef.current = {
            requestId: requestIdRef.current,
            top: restoreTop,
            settled: false,
          };
        }
      }
    }
  }

  function loadMore() {
    if (typeof activeTarget !== "number") return;
    void loadFolderPage(
      activeTarget,
      pageRef.current + 1,
      true,
      keyword,
      order,
    );
  }

  function clearSubmittedSelection(bvids: readonly string[]) {
    const current = selectedRef.current;
    if (!bvids.some((bvid) => current.has(bvid))) return;
    // Only the enqueued rows leave the selection: picks toggled while the IPC
    // call was in flight (or in a panel switched to meanwhile) stay selected.
    const next = new Map(current);
    for (const bvid of bvids) next.delete(bvid);
    updateSelected(next, false);
    // The dialog restored focus to the enqueue button inside the bar this clear
    // is about to unmount; hand it to the summary instead of the page body.
    if (next.size === 0 && isFocusInBatchBar(document.activeElement)) {
      pendingSummaryFocusRef.current = true;
    }
  }

  /** Clearing the selection unmounts the bar it sits in: the list head's
  * select-all takes its focus before the clear removes the focused button. */
  function clearSelectionFromBar() {
    if (isFocusInBatchBar(document.activeElement)) {
      selectAllRef.current?.focus({ preventScroll: true });
    }
    clearSelection();
  }

  async function handleBatchSubmit(
    formatId: string,
    audioFormat: string | null,
  ) {
    setDialogOpen(false);
    setSummary(null);
    setEnqueueError(null);
    setFailedItems([]);
    const submittedItems = [...selectedRef.current.values()];
    const submittedBvids = submittedItems.map((item) => item.bvid);
    const submittedTarget = activeTarget;
    const submittedKeyword = keyword;
    const submittedOrder = order;
    const stillShowingPanel = () =>
      activeTargetRef.current === submittedTarget &&
      keywordRef.current === submittedKeyword &&
      orderRef.current === submittedOrder;
    try {
      const result = await api.bilibiliEnqueueBatch({
        items: submittedItems.map((item) => ({
          bvid: item.bvid,
          title: item.title,
          cover: item.cover,
          duration_secs: item.duration_secs,
          uploader: item.uploader,
        })),
        format_id: formatId,
        audio_format: audioFormat,
        uploader: "",
        source: isWatch ? "watchlater" : "favorites",
      });
      if (stillShowingPanel()) {
        const failedNote =
          result.failed.length > 0 ? `，失败 ${result.failed.length} 个` : "";
        setSummary(
          `已入队 ${result.enqueued} 个，跳过已存在 ${result.skipped_existing} 个，队列重复 ${result.skipped_active} 个${failedNote}`,
        );
        setFailedItems(result.failed);
      }
      clearSubmittedSelection(submittedBvids);
      onEnqueued(result.enqueued);
    } catch (err) {
      const message = toErrorMessage(err);
      if (stillShowingPanel()) {
        setEnqueueError(message);
      }
      if (isAuthExpiredError(err)) {
        onAuthInvalid();
      }
    }
  }

  const title = isWatch
    ? "稍后再看"
    : activeFolder
      ? activeFolder.title || "未命名收藏夹"
      : "收藏夹";
  const sub = workbenchSubtitle({
    foldersError,
    isWatch,
    loading,
    error,
    watchTotal,
    keyword,
    itemCount: items.length,
    hasActiveFolder: activeFolder !== null,
    folderTotal,
    foldersLoading,
    foldersCount: folders.length,
  });
  const showToolbar = activeFolder !== null || isWatch;

  return (
    <section
      className="bilibili-workbench"
      aria-label="B 站收藏工作台"
      ref={rootRef}
    >
      <aside className="bili-wb-rail" aria-label="收藏夹导航">
        <button
          type="button"
          className={`bili-rail-item ${isWatch ? "active" : ""}`}
          aria-current={isWatch ? "true" : undefined}
          data-action="collections-watchlater"
          onClick={selectWatchLater}
        >
          <span className="bili-rail-icon">
            <Clock size={14} strokeWidth={1.8} aria-hidden="true" />
          </span>
          <span className="bili-rail-text">
            <strong>稍后再看</strong>
            <small>
              {watchTotal !== null ? `${watchTotal} 个视频` : "点击查看"}
            </small>
          </span>
        </button>
        <div className="bili-rail-sep" />
        <div className="bili-rail-label">我的收藏夹</div>
        {foldersLoading && (
          <p
            className="bili-rail-status"
            role={railFolderLoadingRole(isWatch, activeFolder !== null)}
          >
            正在获取收藏夹…
          </p>
        )}
        {foldersError && (
          <p
            className="bili-rail-status error"
            role={railFolderErrorRole(isWatch, activeFolder !== null)}
          >
            {folderListErrorText(foldersError)}
            <button
              type="button"
              className="btn btn-sm"
              style={{ marginLeft: "0.5rem" }}
              onClick={retryFolders}
            >
              重试
            </button>
          </p>
        )}
        {!foldersLoading && !foldersError && folders.length === 0 && (
          <p className="bili-rail-status">暂无收藏夹</p>
        )}
        {folders.map((folder) => (
          <button
            key={folder.id}
            type="button"
            className={`bili-rail-item ${
              activeTarget === folder.id ? "active" : ""
            }`}
            aria-current={activeTarget === folder.id ? "true" : undefined}
            data-action="collections-folder"
            data-folder={folder.id}
            onClick={() => selectFolder(folder)}
          >
            <span
              className={`bili-rail-tile tint-${folderTint(folder.id)}`}
              aria-hidden="true"
            >
              {folderInitial(folder.title)}
            </span>
            <span className="bili-rail-text">
              <strong>{folder.title || "未命名收藏夹"}</strong>
              <small>{folder.media_count} 个视频</small>
            </span>
            {folder.is_private && (
              <span className="bili-rail-lock" aria-label="私密">
                <Lock size={11} strokeWidth={1.8} aria-hidden="true" />
              </span>
            )}
          </button>
        ))}
      </aside>

      <div
        className="bili-wb-main"
        style={
          restoreMinHeight !== null
            ? { minHeight: restoreMinHeight }
            : undefined
        }
      >
        <div
          className={`bili-wb-head${headStuck ? " is-stuck" : ""}`}
          ref={headRef}
        >
          <div className="bili-wb-head-copy">
            <div className="bili-wb-title-line">
              <h2 className="bili-wb-title" ref={titleRef} tabIndex={-1}>
                {title}
              </h2>
              {!isWatch && activeFolder?.is_private && (
                <span className="private-badge">
                  <Lock size={10} strokeWidth={1.8} aria-hidden="true" />
                  私密
                </span>
              )}
            </div>
            <p className="bili-wb-sub" role="status">{sub}</p>
          </div>
          <div className="bili-wb-head-actions">
            <button
              type="button"
              className="btn btn-ghost btn-sm bili-hide-btn"
              data-action="collections-hide"
              aria-keyshortcuts="Escape"
              title="隐藏收藏夹（Esc）"
              onClick={onHide}
            >
              <PanelRightClose size={14} strokeWidth={1.8} aria-hidden="true" />
              隐藏
            </button>
          </div>
        </div>

        {showToolbar && (
          <div className="space-toolbar bili-wb-toolbar">
            <div className="segmented" role="group" aria-label="排序">
              {(["mtime", "view"] as const).map((value) => (
                <button
                  key={value}
                  type="button"
                  className={
                    order === value ? "segment-item on" : "segment-item"
                  }
                  aria-pressed={order === value}
                  onClick={() => selectOrder(value)}
                >
                  {value === "mtime"
                    ? isWatch
                      ? "最近添加"
                      : "最近收藏"
                    : "最多播放"}
                </button>
              ))}
            </div>
            <div className="space-search-wrap">
              <Search size={14} strokeWidth={2} className="space-search-icon" />
              <input
                className="space-search"
                type="search"
                ref={searchInputRef}
                placeholder={
                  isWatch
                    ? "稍后再看内搜索…（回车触发）"
                    : "收藏夹内搜索…（回车触发）"
                }
                value={searchInput}
                onChange={(event) => {
                  const value = event.target.value;
                  setSearchInput(value);
                  setSearchError(null);
                  if (value === "" && keyword !== "") {
                    // Native search clear / backspacing to empty keeps the
                    // current scroll position; only Enter submits a new filter.
                    clearSearch();
                  }
                }}
                onKeyDown={(event) => {
                  if (event.key === "Escape") {
                    if (isImeComposing(event.nativeEvent)) return;
                    if (event.currentTarget.value !== "" || keyword !== "") {
                      event.preventDefault();
                      event.stopPropagation();
                      clearSearch({ focusSearch: true });
                    }
                    return;
                  }
                  if (event.key === "Enter" && !isImeComposing(event.nativeEvent)) {
                    submitSearch(event.currentTarget.value);
                  }
                }}
              />
            </div>
          </div>
        )}
        {searchError && (
          <p className="url-hint error" role="alert">
            {searchError}
          </p>
        )}

        <div className="bili-wb-scroll">
          {skippedTotal > 0 && (
            <p className="bili-wb-notice" role="status">
              已跳过 {skippedTotal} 项
              {isWatch ? "失效内容" : "非视频或已失效内容"}
            </p>
          )}
          {limitReached && (
            <p className="bili-wb-notice" role="status">
              已加载到 100 页上限，结果可能不完整
            </p>
          )}
          {loading && (
            <p className="loading-text">
              {isWatch ? "正在获取稍后再看…" : "正在获取收藏夹视频…"}
            </p>
          )}
          {error && (
            <p className="url-hint error" role="alert">
              {error}
              <button
                type="button"
                className="btn btn-sm"
                style={{ marginLeft: "0.5rem" }}
                onClick={retryLoad}
              >
                重试
              </button>
            </p>
          )}
          {!loading && !error && activeTarget === null && (
            <p className="queue-empty">
              {foldersLoading
                ? "正在获取收藏夹…"
                : "从左侧选择一个收藏夹开始浏览视频"}
            </p>
          )}
          {!loading &&
            !error &&
            (isWatch || activeFolder) &&
            items.length === 0 &&
            !keyword && (
              <p className="queue-empty">
                {isWatch ? "稍后再看暂无视频" : "该收藏夹暂无可下载视频"}
              </p>
            )}
          {!loading &&
            !error &&
            (isWatch || activeFolder) &&
            items.length === 0 &&
            keyword && (
              <p className="queue-empty">
                没有匹配「{keyword}」的视频
                <button
                  type="button"
                  className="btn btn-sm"
                  style={{ marginLeft: "0.5rem" }}
                  onClick={() => clearSearch({ scrollTop: true, focusSearch: true })}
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
                    selected.has(item.bvid)
                      ? "space-row selected"
                      : "space-row"
                  }
                  data-action="collections-video-row"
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
                  <CoverThumb src={item.cover} />
                  <div className="space-row-main">
                    <p className="space-title">{item.title}</p>
                    <p className="space-meta">
                      <span>{formatDuration(item.duration_secs)}</span>
                      {item.uploader && <span>{item.uploader}</span>}
                      <span>
                        {item.play === null
                          ? "—"
                          : formatPlayCount(item.play)}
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

          {!loading && !error && !moreError && activeFolder && hasMore && (
            <div className="space-more">
              <button
                type="button"
                className="btn"
                data-action="collections-load-more"
                disabled={moreLoading}
                onClick={loadMore}
              >
                {moreLoading
                  ? "加载中…"
                  : `加载更多（已加载 ${items.length}）`}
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
                  onClick={retryLoad}
                >
                  重试
                </button>
              </p>
            </div>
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
                  <li key={failed.bvid}>
                    {failed.bvid}：{failed.error}
                  </li>
                ))}
              </ul>
            </details>
          )}
        </div>

        {selected.size > 0 && (
          <>
            <div className="bili-batch-spacer" />
            <div className="bili-batch-bar">
              <span>
                已选 <b>{selected.size}</b> 项
              </span>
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
                  data-action="collections-batch-download"
                  onClick={() => setDialogOpen(true)}
                >
                  下载已选
                </button>
              </div>
            </div>
          </>
        )}
      </div>

      <BatchFormatDialog
        open={dialogOpen && active}
        count={selected.size}
        onCancel={() => setDialogOpen(false)}
        onSubmit={(formatId, audioFormat) =>
          void handleBatchSubmit(formatId, audioFormat)
        }
      />

      <BackToTopButton active={active} lifted={selected.size > 0} />
    </section>
  );
}
