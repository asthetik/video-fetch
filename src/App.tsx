import { useCallback, useEffect, useState } from "react";
import { MotionConfig } from "motion/react";
import { toast, Toaster } from "sonner";
import { PageTransition, type AppPage } from "./components/PageTransition";
import { Sidebar } from "./components/Sidebar";
import { useTheme } from "./hooks/useTheme";
import { readSidebarPref, writeSidebarPref } from "./lib/sidebarPref";
import { api } from "./lib/tauri";
import { HistoryPage } from "./pages/HistoryPage";
import { HomePage } from "./pages/HomePage";
import { AboutPage } from "./pages/AboutPage";
import { LogsPage } from "./pages/LogsPage";
import { SettingsPage } from "./pages/SettingsPage";
import "./styles.css";

function App() {
  const { resolved } = useTheme();
  const [page, setPage] = useState<AppPage>("bilibili");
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
  const [newDownloadSignal, setNewDownloadSignal] = useState(0);
  const handleNewDownload = useCallback(() => {
    setPage("bilibili");
    setNewDownloadSignal((n) => n + 1);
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
      if (event.key.toLowerCase() !== "n") {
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
            description: "所有下载入口都会被拒绝并直接报错，不会静默以未登录状态下载",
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
      <div className="app">
        <Sidebar
          page={page}
          collapsed={sidebarCollapsed}
          onToggleCollapsed={handleToggleSidebar}
          onNavigate={setPage}
          onNewDownload={handleNewDownload}
        />

        <main className="main">
          <PageTransition
            page={page}
            sources={{
              bilibili: (active) => (
                <HomePage
                  queueRefresh={queueRefresh}
                  onQueueRefresh={bumpQueueRefresh}
                  onOpenHistory={() => setPage("history")}
                  onOpenSettings={() => setPage("settings")}
                  newDownloadSignal={newDownloadSignal}
                  active={active}
                />
              ),
            }}
          >
            {(p) => (
              <div className={`page global active page-${p}`}>
                {p === "history" ? (
                  <HistoryPage
                    onJobsChanged={bumpQueueRefresh}
                    onGoHome={() => setPage("bilibili")}
                  />
                ) : p === "settings" ? (
                  <SettingsPage />
                ) : p === "logs" ? (
                  <LogsPage />
                ) : (
                  <AboutPage />
                )}
              </div>
            )}
          </PageTransition>
        </main>

        <Toaster
          position="bottom-right"
          theme={resolved}
          toastOptions={{ className: "app-toast" }}
        />
      </div>
    </MotionConfig>
  );
}

export default App;
