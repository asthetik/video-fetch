import { useCallback, useEffect, useRef, useState } from "react";
import { MotionConfig } from "motion/react";
import { toast, Toaster } from "sonner";
import { PageTransition, type AppPage } from "./components/PageTransition";
import { DownloadQueue } from "./components/DownloadQueue";
import { Sidebar } from "./components/Sidebar";
import { useTheme } from "./hooks/useTheme";
import { readSidebarPref, writeSidebarPref } from "./lib/sidebarPref";
import { api } from "./lib/tauri";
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
  const [page, setPage] = useState<AppPage>("bilibili");
  const [settingsModal, setSettingsModal] = useState<SettingsModalState>({
    open: false,
    section: "look",
  });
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

  return (
    <MotionConfig reducedMotion="user">
      <div
        className="app"
        inert={settingsModal.open}
        aria-hidden={settingsModal.open || undefined}
      >
        <div
          className={sidebarCollapsed ? "titlebar-strip collapsed" : "titlebar-strip"}
          aria-hidden="true"
          data-tauri-drag-region="true"
        />
        <Sidebar
          page={page}
          collapsed={sidebarCollapsed}
          onToggleCollapsed={handleToggleSidebar}
          onNavigate={setPage}
          onOpenSettings={openSettings}
          onNewDownload={handleNewDownload}
        />

        <main className="main">
          <PageTransition
            page={page}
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
                onOpenHistory={() => setPage("history")}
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
                    onGoHome={() => setPage(lastSourceRef.current)}
                  />
                ) : (
                  <LogsPage />
                )}
              </div>
            )}
          </PageTransition>
        </main>

      </div>
      <Toaster
        position="bottom-right"
        theme={resolved}
        toastOptions={{ className: "app-toast" }}
      />
      <SettingsModal
        state={settingsModal}
        opener={settingsOpenerRef.current}
        onSectionChange={handleSettingsSection}
        onClose={closeSettings}
      />
    </MotionConfig>
  );
}

export default App;
