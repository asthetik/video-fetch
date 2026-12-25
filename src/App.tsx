import { useCallback, useEffect, useRef, useState } from "react";
import { MotionConfig } from "motion/react";
import { toast, Toaster } from "sonner";
import { PageTransition, type AppPage } from "./components/PageTransition";
import { ConfirmDialog } from "./components/ConfirmDialog";
import { DownloadQueue } from "./components/DownloadQueue";
import { Sidebar } from "./components/Sidebar";
import { UpdateInstallingOverlay } from "./components/UpdateInstallingOverlay";
import { UpdatePrompt } from "./components/UpdatePrompt";
import { useTheme } from "./hooks/useTheme";
import { useUpdateStatus } from "./hooks/useUpdateStatus";
import { toErrorMessage } from "./lib/asyncAction";
import { readSidebarPref, writeSidebarPref } from "./lib/sidebarPref";
import {
  installableUpdate,
  promptVisible,
  readDismissedVersion,
  restartConfirmMessage,
  sidebarBadge,
  writeDismissedVersion,
} from "./lib/updateUi";
import { api } from "./lib/tauri";
import { toastCornerReserve } from "./lib/toastReserve";
import {
  SOURCE_IDS,
  bumpSourceSignal,
  isSourcePage,
  type EnabledSourceId,
} from "./lib/sources";
import { SOURCE_RUNTIMES } from "./lib/sourceRuntimes";
import { HistoryPage } from "./pages/HistoryPage";
import { HomePage } from "./pages/HomePage";
import { LogsPage } from "./pages/LogsPage";
import { SettingsModal } from "./components/settings/SettingsModal";
import type {
  SettingsModalState,
  SettingsSection,
} from "./components/settings/types";
import "./styles.css";

function App() {
  const { resolved } = useTheme();
  const update = useUpdateStatus();
  const updateStatus = update.status;
  const { install: installUpdate, refresh: refreshUpdate } = update;
  // Latest snapshot for async gate handling: a blocked outcome applies only
  // while the update is still installable, never against a later phase.
  const updateStatusRef = useRef(updateStatus);
  updateStatusRef.current = updateStatus;
  const [dismissedVersion, setDismissedVersion] = useState<string | null>(
    readDismissedVersion,
  );
  const promptShown = promptVisible(updateStatus, dismissedVersion);
  useEffect(() => {
    if (!promptShown) {
      return;
    }
    // Re-read the snapshot while the prompt is up so the "downloads in
    // progress" warning follows job state changes while the modal is closed.
    const timer = window.setInterval(() => void refreshUpdate(), 5000);
    return () => window.clearInterval(timer);
  }, [promptShown, refreshUpdate]);
  const dismissPrompt = useCallback((version: string) => {
    writeDismissedVersion(version);
    setDismissedVersion(version);
  }, []);
  // Set when the backend reported active downloads; drives the restart
  // confirmation dialog. Null when there is nothing to confirm.
  const [blockedInstallJobs, setBlockedInstallJobs] = useState<number | null>(
    null,
  );
  const installRequestRef = useRef(false);
  const requestInstall = useCallback(async () => {
    // Double clicks and overlapping prompt/About entries share one gate call.
    if (installRequestRef.current) {
      return;
    }
    installRequestRef.current = true;
    try {
      const outcome = await installUpdate(false);
      if (
        outcome.kind === "blocked" &&
        installableUpdate(updateStatusRef.current)
      ) {
        setBlockedInstallJobs(outcome.activeJobs);
      }
    } catch (err) {
      toast.error("安装更新失败", { description: toErrorMessage(err) });
    } finally {
      installRequestRef.current = false;
    }
  }, [installUpdate]);
  const installOpenerRef = useRef<HTMLElement | null>(null);
  const requestInstallAction = useCallback((opener?: HTMLElement) => {
    // Capture the trigger before a blocked outcome opens the confirm dialog
    // in the same commit that makes the prompt card inert (which blurs focus
    // to body), so cancelling can restore focus to the trigger. WebKit does
    // not focus buttons on mouse click, so the button passes itself and
    // activeElement is only the keyboard/fallback source.
    installOpenerRef.current =
      opener ??
      (document.activeElement instanceof HTMLElement &&
      document.activeElement !== document.body
        ? document.activeElement
        : null);
    void requestInstall();
  }, [requestInstall]);
  const confirmRestartInstall = useCallback(async () => {
    setBlockedInstallJobs(null);
    try {
      await installUpdate(true);
    } catch (err) {
      toast.error("安装更新失败", { description: toErrorMessage(err) });
    }
  }, [installUpdate]);
  const [page, setPage] = useState<AppPage>("bilibili");
  // In-page links (the queue footer's history link, the history empty state's
  // home link) swap the page while their trigger unmounts or turns inert, which
  // drops focus to body; the request makes PageTransition focus the page
  // that comes in. Sidebar navigation leaves focus on its own button.
  const [focusRequest, setFocusRequest] = useState(0);
  const openPageWithFocus = useCallback((next: AppPage) => {
    setFocusRequest((n) => n + 1);
    setPage(next);
  }, []);
  const [settingsModal, setSettingsModal] = useState<SettingsModalState>({
    open: false,
    section: "look",
  });
  const installing = updateStatus?.phase === "installing";
  const installFailed =
    updateStatus?.phase === "error" && updateStatus.errorKind === "install";
  // The restart confirmation (ready or failed-install retry) and the ready
  // prompt card are exclusive layers: the card goes inert under the dialog.
  const confirmRestartOpen =
    blockedInstallJobs !== null && installableUpdate(updateStatus);
  // Install failures surface as a toast so a retry from the prompt card is
  // never silently swallowed while the About page is closed.
  useEffect(() => {
    if (installFailed) {
      toast.error("安装更新失败", {
        id: "update-install-failed",
        description: "请关闭占用安装目录的程序，或检查写入权限后重试",
      });
    }
  }, [installFailed]);
  const settingsOpenerRef = useRef<HTMLElement | null>(null);
  const openSettings = useCallback(
    (section: SettingsSection, opener?: HTMLElement) => {
      // Capture before the commit that makes .app inert: browsers drop focus
      // from an inert subtree, and the passive focus effect would otherwise
      // see body instead of the trigger to restore on close.
      settingsOpenerRef.current =
        opener ??
        (document.activeElement instanceof HTMLElement &&
        document.activeElement !== document.body
          ? document.activeElement
          : null);
      setSettingsModal({ open: true, section });
    },
    [],
  );
  const [settingsVersion, setSettingsVersion] = useState(0);
  const closeSettings = useCallback(() => {
    setSettingsModal((prev) => ({ ...prev, open: false }));
    // Surfaces mirror settings outside the draft (the Home save-dir chip):
    // bump a version on close so they re-read what the modal saved.
    setSettingsVersion((n) => n + 1);
  }, []);
  // Installing closes the settings modal: the overlay owns focus, and the
  // modal's focus trap must not stay active behind it. Routed through
  // closeSettings so surfaces mirroring settings still re-read afterwards.
  useEffect(() => {
    if (installing && settingsModal.open) {
      closeSettings();
    }
  }, [installing, settingsModal.open, closeSettings]);
  // A restart confirmation belongs to installable states only (ready, or a
  // failed install whose package is retryable): leaving them drops any stale
  // dialog.
  useEffect(() => {
    if (!installableUpdate(updateStatus) && blockedInstallJobs !== null) {
      setBlockedInstallJobs(null);
    }
  }, [updateStatus, blockedInstallJobs]);
  const handleSettingsSection = useCallback((section: SettingsSection) => {
    setSettingsModal((prev) => (prev.open ? { ...prev, section } : prev));
  }, []);
  const [queueRefresh, setQueueRefresh] = useState(0);
  const bumpQueueRefresh = useCallback(() => {
    setQueueRefresh((n) => n + 1);
  }, []);
  const [sidebarCollapsed, setSidebarCollapsed] = useState(
    () => readSidebarPref() === "collapsed",
  );
  const handleToggleSidebar = useCallback((collapsed: boolean) => {
    setSidebarCollapsed(collapsed);
    writeSidebarPref(collapsed ? "collapsed" : "expanded");
  }, []);
  const [newDownloadSignals, setNewDownloadSignals] = useState<
    Record<EnabledSourceId, number>
  >(() => Object.fromEntries(SOURCE_IDS.map((id) => [id, 0])) as Record<EnabledSourceId, number>);
  const lastSourceRef = useRef<EnabledSourceId>("bilibili");
  useEffect(() => {
    if (isSourcePage(page)) {
      lastSourceRef.current = page;
    }
  }, [page]);
  const handleNewDownload = useCallback(() => {
    const target = lastSourceRef.current;
    setPage(target);
    // Reset only the target source's composer; the other mounted source page
    // keeps its draft and resolved result untouched.
    setNewDownloadSignals((signals) => bumpSourceSignal(signals, target));
  }, []);

  // ⌘N / Ctrl+N: new download on the current source page (clears the
  // composer and result, focuses the input; the queue is untouched).
  useEffect(() => {
    function onKeyDown(event: KeyboardEvent) {
      const isMac = /Mac/i.test(navigator.userAgent);
      const primaryModifier = isMac
        ? event.metaKey && !event.ctrlKey
        : event.ctrlKey && !event.metaKey;
      if (!primaryModifier || event.shiftKey || event.altKey || event.repeat) {
        return;
      }
      // Latin layouts bind by the character (so the key labelled N works on
      // Dvorak, and a different letter on physical KeyN does not misfire);
      // non-Latin layouts report the layout's own character in key, so they
      // fall back to the physical KeyN.
      const matchesShortcut = /^[a-z]$/i.test(event.key)
        ? event.key.toLowerCase() === "n"
        : event.code === "KeyN";
      if (!matchesShortcut) {
        return;
      }
      // A confirm/format dialog owns the keyboard while it is open: reusing
      // the shortcut must not clear the composer behind it.
      if (document.querySelector('[aria-modal="true"]')) {
        return;
      }
      event.preventDefault();
      handleNewDownload();
    }
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [handleNewDownload]);

  // Startup-only notice: when the configured save directory is unavailable
  // the backend redirects this session's downloads to the app-data fallback
  // without touching the setting — say so once instead of letting files
  // quietly land elsewhere.
  useEffect(() => {
    let cancelled = false;
    api
      .getSaveDirNotice()
      .then((notice) => {
        if (!cancelled && notice) {
          toast.warning(notice, {
            description: "本次下载暂存至应用数据目录，设置中的保存路径未更改",
          });
        }
      })
      .catch(() => {
        // A notice failure must never block startup; downloads still run.
      });
    return () => {
      cancelled = true;
    };
  }, []);

  // Startup-only notice: when cookie materialization failed at launch the
  // login chip keeps reading "logged in" but downloads cannot carry the
  // session — say so once instead of letting the first download fail cold.
  useEffect(() => {
    let cancelled = false;
    api
      .getCookieNotice()
      .then((notice) => {
        if (!cancelled && notice) {
          toast.warning(notice, {
            description: "B 站下载入口会被拒绝并直接报错，YouTube 不受影响；不会静默以未登录状态下载",
          });
        }
      })
      .catch(() => {
        // A notice failure must never block startup; downloads still run.
      });
    return () => {
      cancelled = true;
    };
  }, []);

  // Startup-only notice: when the jobs database was found corrupt and had
  // to be reset (history lost, original quarantined), say so once instead
  // of letting the empty history read as "user cleared it".
  useEffect(() => {
    let cancelled = false;
    api
      .getDbNotice()
      .then((notice) => {
        if (!cancelled && notice) {
          toast.warning(notice, {
            description: "损坏的数据库原件已保留为 jobs.bad，可供排查",
          });
        }
      })
      .catch(() => {
        // A notice failure must never block startup; downloads still run.
      });
    return () => {
      cancelled = true;
    };
  }, []);

  // Toasts share the bottom-right corner with the sticky batch bars and the
  // lifted back-to-top button. A limit notice that wraps makes a bar taller
  // than its 57px CSS spacer, so the reserve is measured from the bars on
  // screen and published as a property the Toaster's offset reads. Bars mount
  // with a selection (child list changes) and grow by wrapping (box changes);
  // a bar in a hidden source panel has no box and does not count.
  useEffect(() => {
    const scope = document.querySelector<HTMLElement>(".main");
    if (scope === null) {
      return;
    }
    const root = document.documentElement;
    const bars = () =>
      Array.from(scope.querySelectorAll<HTMLElement>(".bili-batch-bar, .space-batch-bar"));
    const publish = () => {
      root.style.setProperty(
        "--toast-corner-reserve",
        `${toastCornerReserve(bars().map((bar) => bar.getBoundingClientRect().height))}px`,
      );
    };
    const resize =
      typeof ResizeObserver !== "undefined" ? new ResizeObserver(publish) : null;
    const track = () => {
      resize?.disconnect();
      for (const bar of bars()) {
        resize?.observe(bar);
      }
      publish();
    };
    const mutation = new MutationObserver(track);
    mutation.observe(scope, { childList: true, subtree: true });
    track();
    return () => {
      mutation.disconnect();
      resize?.disconnect();
      root.style.removeProperty("--toast-corner-reserve");
    };
  }, []);

  return (
    <MotionConfig reducedMotion="user">
      <div
        className="app"
        inert={settingsModal.open || installing}
        aria-hidden={settingsModal.open || installing || undefined}
      >
        <div
          className={sidebarCollapsed ? "titlebar-strip collapsed" : "titlebar-strip"}
          aria-hidden="true"
          data-tauri-drag-region="true"
        />
        <Sidebar
          page={page}
          collapsed={sidebarCollapsed}
          updateBadge={sidebarBadge(updateStatus)}
          onToggleCollapsed={handleToggleSidebar}
          onNavigate={setPage}
          onOpenSettings={openSettings}
          onNewDownload={handleNewDownload}
        />

        <main className="main">
          <PageTransition
            page={page}
            focusRequest={focusRequest}
            sources={Object.fromEntries(
              SOURCE_IDS.map((id) => [
                id,
                (active: boolean, otherSourceActive: boolean) => (
                  <HomePage
                    runtime={SOURCE_RUNTIMES[id]}
                    onQueueRefresh={bumpQueueRefresh}
                    onOpenSettings={(opener) => openSettings("download", opener)}
                    newDownloadSignal={newDownloadSignals[id]}
                    settingsVersion={settingsVersion}
                    active={active}
                    otherSourceActive={otherSourceActive}
                  />
                ),
              ]),
            )}
            sourceFooter={(activeSource) => (
              <DownloadQueue
                refreshToken={queueRefresh}
                onOpenHistory={() => openPageWithFocus("history")}
                active={activeSource !== null}
                sourceKey={activeSource ?? "global"}
                platform={activeSource ?? undefined}
              />
            )}
          >
            {(p) => (
              <div className={`page global active page-${p}`}>
                {p === "history" ? (
                  <HistoryPage
                    onJobsChanged={bumpQueueRefresh}
                    onGoHome={() => openPageWithFocus(lastSourceRef.current)}
                  />
                ) : (
                  <LogsPage />
                )}
              </div>
            )}
          </PageTransition>
        </main>

      </div>
      {/* While the installing overlay owns focus, toasts leave the tab order
          and accessibility tree; sonner's Alt+T hotkey can no longer focus them. */}
      <div
        inert={installing || undefined}
        aria-hidden={installing || undefined}
      >
        <Toaster
          position="bottom-right"
          theme={resolved}
          toastOptions={{ className: "app-toast" }}
          // Follows the same measured lift as the sticky bars and back-to-top:
          // the prompt offset, then the corner reserve measured from the batch
          // bars on screen (the bar's real height, the 12px gap where
          // BackToTopButton parks above it, the 30px lifted button and a 12px
          // gap) — so a toast never covers the bars' right-end actions or the
          // back-to-top button, which shares this corner whenever the list is
          // scrolled past its threshold. Without a bar on screen the fallback
          // keeps the 57px spacer's zone clear. Without a prompt the first
          // variable is unset and its 0px fallback applies.
          offset={{
            bottom:
              "calc(var(--update-prompt-offset, 0px) + var(--toast-corner-reserve, 111px))",
          }}
          // Sonner's default stacking sits above every app layer; while the
          // installing overlay is up, keep toasts behind it.
          style={installing ? { zIndex: 1000 } : undefined}
        />
      </div>
      <UpdatePrompt
        status={updateStatus}
        dismissedVersion={dismissedVersion}
        suppressed={settingsModal.open || confirmRestartOpen}
        onLater={dismissPrompt}
        onInstall={requestInstallAction}
      />
      <SettingsModal
        state={settingsModal}
        opener={settingsOpenerRef.current}
        update={update}
        onRequestInstall={requestInstallAction}
        onSectionChange={handleSettingsSection}
        onClose={closeSettings}
      />
      <ConfirmDialog
        open={confirmRestartOpen}
        opener={installOpenerRef.current}
        title="重启并安装更新？"
        message={restartConfirmMessage(
          updateStatus?.availableVersion ?? "",
          blockedInstallJobs ?? 0,
        )}
        confirmLabel="仍要重启并安装"
        cancelLabel="取消"
        onCancel={() => setBlockedInstallJobs(null)}
        onConfirm={() => void confirmRestartInstall()}
      />
      <UpdateInstallingOverlay visible={installing} />
    </MotionConfig>
  );
}

export default App;
