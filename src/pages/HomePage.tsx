import { useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import { Bookmark, ChevronDown, Clock, Folder } from "lucide-react";
import {
  toErrorMessage,
  toLoadState,
  type LoadState,
} from "../lib/asyncAction";
import { canUseBilibiliAuth } from "../lib/authUi";
import { listen } from "@tauri-apps/api/event";
import { toast } from "sonner";
import {
  api,
  type ResolveFormatsFailedEvent,
  type ResolveMetaEvent,
} from "../lib/tauri";
import {
  initialResolveStatus,
  reduceResolveStatus,
  shouldDispatchComplete,
  type ResolveStatus,
} from "../lib/resolveStatus";
import { createListenerBag } from "../lib/listenerBag";
import { claimSurvivesDiscard } from "../lib/resolveClaim";
import { workspaceSaveDirLabel } from "../lib/saveDirNotice";
import { AuthChip } from "../components/AuthChip";
import { whenSettingsWritesSettled } from "../components/settings/useSettingsDraft";
import { BilibiliCollectionsView } from "../components/BilibiliCollectionsView";
import { SpaceListView } from "../components/SpaceListView";
import { UrlBar } from "../components/UrlBar";
import { YoutubeCollectionView } from "../components/YoutubeCollectionView";
import { VideoCard } from "../components/VideoCard";
import type {
  AuthStatus as AuthStatusType,
  VideoMeta,
  YoutubeChannelTab,
} from "../types";
import {
  SOURCE_CONFIGS,
  sourceRejectionForUrl,
  type SourceRuntime,
} from "../lib/sources";
import { SourceGlyph } from "../components/SourceGlyph";

type BilibiliViewKind = "favorites" | "watchlater";

interface HomePageProps {
  runtime: SourceRuntime;
  onQueueRefresh: () => void;
  onOpenSettings: (opener: HTMLElement) => void;
  /** Bumped by the sidebar's 新建下载 and ⌘N: reset the composer in place. */
  newDownloadSignal: number;
  /** Bumped when the settings modal closes: re-read settings the modal saved. */
  settingsVersion: number;
  active?: boolean;
  /** True while a different source page is displayed: retire this source's in-flight resolve. */
  otherSourceActive?: boolean;
}

export function HomePage({
  runtime,
  onQueueRefresh,
  onOpenSettings,
  newDownloadSignal,
  settingsVersion,
  active = true,
  otherSourceActive = false,
}: HomePageProps) {
  const [url, setUrl] = useState("");
  const [meta, setMeta] = useState<VideoMeta | null>(null);
  const [space, setSpace] = useState<{ mid: number } | null>(null);
  const [youtubeCollection, setYoutubeCollection] = useState<{
    url: string;
    kind: "playlist" | "channel";
    /** Backend-normalized channel identifier (channel kind only). */
    channel?: string;
    /** Tab from URL detection (channel kind only); drives the initial tab. */
    tab?: YoutubeChannelTab;
    revision: number;
  } | null>(null);
  const [bilibiliView, setBilibiliView] = useState<BilibiliViewKind | null>(
    null,
  );
  const [bilibiliViewRevision, setBilibiliViewRevision] = useState(0);
  const [pendingResolveCancelSignal, setPendingResolveCancelSignal] = useState(0);
  // Retires UrlBar's pending attempt when the source-switch discard below
  // runs: Enter and a re-paste work at once when the hidden page returns.
  const [discardSignal, setDiscardSignal] = useState(0);
  const [bilibiliViewRequest, setBilibiliViewRequest] = useState(0);
  const [loading, setLoading] = useState(false);
  const [resolveStatus, setResolveStatus] =
    useState<ResolveStatus>(initialResolveStatus);
  const [authState, setAuthState] = useState<LoadState<AuthStatusType>>({
    status: "loading",
  });
  const [saveDir, setSaveDir] = useState("");
  const [saveDirNotice, setSaveDirNotice] = useState<string | null>(null);
  const [focusToken, setFocusToken] = useState(0);
  const [pendingFocus, setPendingFocus] = useState(false);
  const lastNewDownloadRef = useRef(newDownloadSignal);
  const pendingFocusTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const heroRef = useRef<HTMLDivElement>(null);
  const favoritesEntryRef = useRef<HTMLButtonElement>(null);
  const watchlaterEntryRef = useRef<HTMLButtonElement>(null);
  const bilibiliViewRef = useRef<BilibiliViewKind | null>(bilibiliView);
  const bilibiliSourceScrollRef = useRef(0);
  const pendingHideFocusRef = useRef<BilibiliViewKind | null>(null);

  const urlRef = useRef(url);
  const metaRef = useRef(meta);
  const authRef = useRef<LoadState<AuthStatusType>>({ status: "loading" });
  const authRefreshRef = useRef(0);
  const requestIdRef = useRef(0);
  const discardEpochRef = useRef(0);
  urlRef.current = url;
  metaRef.current = meta;
  authRef.current = authState;
  bilibiliViewRef.current = bilibiliView;
  const authUsable = canUseBilibiliAuth(authState);
  const collectionsView = authUsable ? bilibiliView : null;
  const collectionsOpen = collectionsView !== null;
  const wasCollectionsOpenRef = useRef(collectionsOpen);
  const needsSourceScrollRestoreRef = useRef(false);

  useLayoutEffect(() => {
    const wasOpen = wasCollectionsOpenRef.current;
    wasCollectionsOpenRef.current = collectionsOpen;
    if (collectionsOpen) {
      needsSourceScrollRestoreRef.current = false;
      return;
    }
    if (wasOpen) {
      needsSourceScrollRestoreRef.current = true;
    }
    if (!needsSourceScrollRestoreRef.current || !active) return;
    needsSourceScrollRestoreRef.current = false;
    // Every close path restores the page's own scroll position; focus only
    // comes back when the close was a user gesture (hide button / Esc /
    // re-clicking the same entry).
    const main = heroRef.current?.closest<HTMLElement>(".main") ?? null;
    if (main) {
      main.scrollTop = bilibiliSourceScrollRef.current;
    }
    const focusView = pendingHideFocusRef.current;
    pendingHideFocusRef.current = null;
    if (focusView === null) return;
    const entry =
      focusView === "watchlater"
        ? watchlaterEntryRef.current
        : favoritesEntryRef.current;
    entry?.focus({ preventScroll: true });
  }, [collectionsOpen, active]);

  const handleResolve = useCallback(
    async (
      nextUrl: string,
      force = false,
      clearExisting = !force,
    ): Promise<boolean> => {
      // A new resolve replaces whatever Bilibili collection view was open.
      setBilibiliView(null);
      // Each source page owns only its own hosts. A pasted link for another
      // source is refused here so a YouTube page can never open Bilibili
      // space/auth flows (and vice versa) by typing a foreign URL.
      const rejection = sourceRejectionForUrl(runtime.id, nextUrl);
      if (rejection) {
        // Retire any in-flight resolve for this page before showing the error.
        discardEpochRef.current += 1;
        requestIdRef.current = 0;
        setLoading(false);
        setMeta(null);
        setSpace(null);
        setYoutubeCollection(null);
        setResolveStatus((s) =>
          reduceResolveStatus(s, {
            type: "resolve_rejected",
            message: rejection,
            hasCard: false,
          }),
        );
        return false;
      }
      // The backend allocates the id: a locally generated one could be
      // crafted to poison the backend's active generation. The claim is
      // one IPC round-trip; in that window a newer claim may settle first
      // (ids are monotonic, so an older id is superseded) or the input may
      // be discarded — discard bumps the ref itself, and the fresh id can
      // come back equal to the bumped ref, so the epoch must vouch that no
      // discard happened either.
      const epochAtClaim = discardEpochRef.current;
      let requestId: number;
      try {
        requestId = await runtime.nextResolveId();
      } catch {
        // The IPC channel is down; nothing was started and later invokes
        // surface the failure. This resolve simply does not start.
        return false;
      }
      if (
        !claimSurvivesDiscard(
          requestId,
          requestIdRef.current,
          epochAtClaim,
          discardEpochRef.current,
        )
      ) {
        return false;
      }
      requestIdRef.current = requestId;
      setLoading(true);
      setResolveStatus((s) => reduceResolveStatus(s, { type: "resolve_started" }));
      if (clearExisting) {
        setMeta(null);
      }
      try {
        const kind = await runtime.detectUrl(nextUrl);
        if (requestIdRef.current !== requestId) {
          return false;
        }
        if (kind.kind === "space") {
          setSpace({ mid: kind.mid });
          setYoutubeCollection(null);
          setMeta(null);
          setResolveStatus((s) => reduceResolveStatus(s, { type: "settled_idle" }));
          setLoading(false);
          return true;
        }
        if (kind.kind === "invalid_space") {
          setSpace(null);
          setYoutubeCollection(null);
          setMeta(null);
          setResolveStatus((s) =>
            reduceResolveStatus(s, {
              type: "settled_page_error",
              message: "无效的空间链接",
            }),
          );
          setLoading(false);
          return false;
        }
        if (kind.kind === "invalid_youtube_link") {
          setSpace(null);
          setYoutubeCollection(null);
          setMeta(null);
          setResolveStatus((s) =>
            reduceResolveStatus(s, {
              type: "settled_page_error",
              message: "不支持该 YouTube 链接，请粘贴有效的视频、播放列表或频道链接",
            }),
          );
          setLoading(false);
          return false;
        }
        if (
          kind.kind === "youtube_playlist" ||
          kind.kind === "youtube_channel"
        ) {
          setSpace(null);
          setYoutubeCollection({
            url: nextUrl.trim(),
            kind: kind.kind === "youtube_playlist" ? "playlist" : "channel",
            channel:
              kind.kind === "youtube_channel" ? kind.channel : undefined,
            tab: kind.kind === "youtube_channel" ? kind.tab : undefined,
            // A fresh resolve of the same URL must remount and reload the list.
            revision: requestId,
          });
          setMeta(null);
          setResolveStatus((s) => reduceResolveStatus(s, { type: "settled_idle" }));
          setLoading(false);
          return true;
        }
        setSpace(null);
        setYoutubeCollection(null);
        const result = await runtime.resolveUrl(nextUrl, force, requestId);
        if (requestIdRef.current !== requestId) {
          return false;
        }
        setMeta(result);
        if (shouldDispatchComplete(result)) {
          setResolveStatus((s) => reduceResolveStatus(s, { type: "complete" }));
        }
        // Only a meta with no formats of either kind is left to the
        // complete / formats_failed events; anything carrying video or audio
        // formats is complete as returned (cache hits emit no events at all).
        return true;
      } catch (err) {
        if (requestIdRef.current !== requestId) {
          return false;
        }
        // Unconditional: a rejected resolve always ends the formats spinner and
        // folds the message into formatsError (in-card retry), even when a card
        // is already rendered. Only the page-level error needs to know about
        // the card — without one, the URL bar is where the message is read.
        const message = toErrorMessage(err);
        setResolveStatus((s) =>
          reduceResolveStatus(s, {
            type: "resolve_rejected",
            message,
            hasCard: metaRef.current !== null,
          }),
        );
        if (metaRef.current) {
          // A result is still on screen (partial meta or a kept card): the URL
          // itself resolved, so the caller may treat this as a success.
          return true;
        }
        return false;
      } finally {
        if (requestIdRef.current === requestId) {
          setLoading(false);
        }
      }
    },
    [runtime],
  );

  const applyAuthUpdate = useCallback(
    (next: LoadState<AuthStatusType>) => {
      const prevUsable = canUseBilibiliAuth(authRef.current);
      const nextUsable = canUseBilibiliAuth(next);
      setAuthState(next);
      authRef.current = next;
      if (!nextUsable) {
        setBilibiliView(null);
      }
      if (
        prevUsable !== nextUsable &&
        metaRef.current &&
        urlRef.current.trim()
      ) {
        void handleResolve(urlRef.current.trim(), false, false);
      }
    },
    [handleResolve],
  );

  /**
   * Retire an in-flight resolve whose input is gone. The request-id bump makes
   * every pending response and event inert; the spinner is settled here
   * because the stale request's own `finally` will no longer match.
   */
  const discardResolve = useCallback(() => {
    discardEpochRef.current += 1;
    // Zero invalidates every old request id without lifting the floor above
    // the backend's next allocation: repeated resets with no claim between
    // would otherwise outrun `next_resolve_id` and reject the next claim.
    requestIdRef.current = 0;
    setLoading(false);
    setResolveStatus((s) => reduceResolveStatus(s, { type: "settled_idle" }));
  }, []);

  const handleOpenBilibiliView = useCallback(
    (view: BilibiliViewKind) => {
      if (bilibiliView === view) {
        pendingHideFocusRef.current = view;
        setBilibiliView(null);
        return;
      }
      if (bilibiliView === null) {
        const main = heroRef.current?.closest<HTMLElement>(".main") ?? null;
        bilibiliSourceScrollRef.current = main?.scrollTop ?? 0;
      }
      pendingHideFocusRef.current = null;
      // Cancel an unfired URL debounce so a pending auto-resolve cannot close
      // the collection view that is being opened; existing results stay
      // mounted underneath and return unchanged when the view is hidden.
      setPendingResolveCancelSignal((n) => n + 1);
      setBilibiliViewRequest((n) => n + 1);
      if (bilibiliView === null) {
        setBilibiliViewRevision((n) => n + 1);
      }
      setBilibiliView(view);
    },
    [bilibiliView],
  );

  const handleHideBilibiliView = useCallback(() => {
    const closingView = bilibiliViewRef.current;
    if (closingView === null) return;
    pendingHideFocusRef.current = closingView;
    setBilibiliView(null);
  }, []);

  const handleCollectionEntryChange = useCallback((view: BilibiliViewKind) => {
    setBilibiliView(view);
  }, []);

  const handleAuthInvalid = useCallback(() => {
    // A -101 from the server is reconciled against the persisted auth read
    // before mutating UI state, so a stale rejection from an old session cannot
    // hide entries or close a workbench opened under a newer session.
    const generation = ++authRefreshRef.current;
    void toLoadState(() => api.getAuthStatus()).then((next) => {
      if (authRefreshRef.current !== generation) return;
      applyAuthUpdate(next);
    });
  }, [applyAuthUpdate]);

  const handleChipStatusChange = useCallback(
    (status: AuthStatusType) => {
      applyAuthUpdate({ status: "ready", data: status });
    },
    [applyAuthUpdate],
  );

  useEffect(() => {
    if (!authUsable) {
      setBilibiliView(null);
    }
  }, [authUsable]);

  const prevOtherSourceActiveRef = useRef(otherSourceActive);
  useEffect(() => {
    const prev = prevOtherSourceActiveRef.current;
    prevOtherSourceActiveRef.current = otherSourceActive;
    if (otherSourceActive && !prev) {
      // Switching to another source retires this source's in-flight resolve
      // silently (no error shown when the hidden page returns). UrlBar must
      // retire its pending attempt too: the input still holds the URL, and
      // its gate would otherwise treat Enter and a re-paste as that URL still
      // resolving until the superseded backend resolve settles.
      discardResolve();
      setDiscardSignal((n) => n + 1);
    }
  }, [otherSourceActive, discardResolve]);

  useEffect(() => {
    if (!runtime.hasAuth) {
      return;
    }
    let cancelled = false;
    const generation = ++authRefreshRef.current;
    void toLoadState(() => api.getAuthStatus()).then((next) => {
      if (cancelled || authRefreshRef.current !== generation) return;
      setAuthState(next);
      authRef.current = next;
      if (!canUseBilibiliAuth(next)) {
        setBilibiliView(null);
      }
    });
    return () => {
      cancelled = true;
    };
  }, [runtime.hasAuth]);

  // The workspace chip mirrors the configured save directory; refresh each
  // time the source page becomes active or the settings modal closes, so a
  // change made in settings shows up on return.
  useEffect(() => {
    if (!active) {
      return;
    }
    let cancelled = false;
    void (async () => {
      // The modal's unmount flush is queued asynchronously; wait for every
      // queued settings write so the chip never reads the pre-edit directory.
      await whenSettingsWritesSettled();
      if (cancelled) {
        return;
      }
      // The chip must not assert a configured directory that this session
      // redirected to the app-data fallback: read the notice alongside.
      const [settings, notice] = await Promise.all([
        api.getSettings(),
        api.getSaveDirNotice().catch(() => null),
      ]);
      if (!cancelled) {
        setSaveDir(settings.save_dir ?? "");
        setSaveDirNotice(notice ?? null);
      }
    })().catch(() => {
      // A failed read leaves the chip on "使用默认下载目录"; downloads still run.
    });
    return () => {
      cancelled = true;
    };
  }, [active, settingsVersion]);

  // 新建下载 / ⌘N: drop the composer contents and result without touching
  // the queue. The URL bar's gate resets too, so re-pasting the same link
  // resolves again.
  useEffect(() => {
    if (newDownloadSignal === lastNewDownloadRef.current) {
      return;
    }
    lastNewDownloadRef.current = newDownloadSignal;
    discardResolve();
    setUrl("");
    setMeta(null);
    setSpace(null);
    setYoutubeCollection(null);
    setBilibiliView(null);
    setPendingFocus(true);
    if (pendingFocusTimerRef.current !== null) {
      clearTimeout(pendingFocusTimerRef.current);
    }
    // If the user navigates somewhere else during the transition back, the
    // focus request expires instead of ambushing a later visit.
    pendingFocusTimerRef.current = setTimeout(() => {
      pendingFocusTimerRef.current = null;
      setPendingFocus(false);
    }, 800);
  }, [newDownloadSignal, discardResolve]);

  useEffect(() => {
    return () => {
      if (pendingFocusTimerRef.current !== null) {
        clearTimeout(pendingFocusTimerRef.current);
      }
    };
  }, []);

  // Focus lands once the page is actually on screen: a shortcut pressed from
  // a global page waits for the transition back to the source page.
  useEffect(() => {
    if (!pendingFocus || !active) {
      return;
    }
    if (pendingFocusTimerRef.current !== null) {
      clearTimeout(pendingFocusTimerRef.current);
      pendingFocusTimerRef.current = null;
    }
    setPendingFocus(false);
    setFocusToken((n) => n + 1);
  }, [pendingFocus, active]);

  useEffect(() => {
    // listen() resolves asynchronously. A late unlisten must be called, not
    // stored: the cleanup below has already run by then, and a stored one
    // would leave its global listener registered past this effect.
    const listeners = createListenerBag();

    void listen<ResolveMetaEvent>("resolve://partial", (event) => {
      const { request_id, meta: partial } = event.payload;
      if (request_id !== requestIdRef.current) {
        return;
      }
      setMeta(partial);
      setResolveStatus((s) => reduceResolveStatus(s, { type: "partial" }));
      setLoading(false);
    }).then(listeners.track);

    void listen<ResolveMetaEvent>("resolve://formats_progress", (event) => {
      const { request_id, meta: progress } = event.payload;
      if (request_id !== requestIdRef.current) {
        return;
      }
      setMeta(progress);
      setResolveStatus((s) =>
        reduceResolveStatus(s, { type: "formats_progress" }),
      );
    }).then(listeners.track);

    void listen<ResolveMetaEvent>("resolve://complete", (event) => {
      const { request_id, meta: complete } = event.payload;
      if (request_id !== requestIdRef.current) {
        return;
      }
      setMeta(complete);
      setResolveStatus((s) => reduceResolveStatus(s, { type: "complete" }));
      setLoading(false);
    }).then(listeners.track);

    void listen<ResolveFormatsFailedEvent>("resolve://formats_failed", (event) => {
      const { request_id, error: message } = event.payload;
      if (request_id !== requestIdRef.current) {
        return;
      }
      setResolveStatus((s) =>
        reduceResolveStatus(s, { type: "formats_failed", message }),
      );
      setLoading(false);
    }).then(listeners.track);

    if (runtime.hasAuth) {
      void listen<AuthStatusType>("auth://status", (event) => {
        const next = event.payload;
        if (next === "possibly_expired") {
          // A possibly_expired event can race with a newer login/logout;
          // reconcile with the backend's persisted auth state before applying.
          const generation = ++authRefreshRef.current;
          void toLoadState(() => api.getAuthStatus()).then((fresh) => {
            if (authRefreshRef.current !== generation) return;
            applyAuthUpdate(fresh);
          });
          return;
        }
        authRefreshRef.current += 1;
        const nextState: LoadState<AuthStatusType> = {
          status: "ready",
          data: next,
        };
        applyAuthUpdate(nextState);
      }).then(listeners.track);
    }

    return () => {
      listeners.dispose();
    };
  }, [applyAuthUpdate, runtime.hasAuth]);

  function handleEnqueued(count: number) {
    onQueueRefresh();
    // All-skipped batch: queue refresh is still needed, but a "queued" toast would lie.
    if (count > 0) {
      toast.success(count > 1 ? `已加入下载队列 · ${count} 项` : "已加入下载队列");
    }
  }

  const saveDirLabel = workspaceSaveDirLabel(saveDir, saveDirNotice);
  const sourceConfig = SOURCE_CONFIGS[runtime.id];
  const sourceViewClass = collectionsOpen
    ? "source-view source-view-hidden"
    : "source-view";

  return (
    <>
      {runtime.hasAuth && (
        <AuthChip onStatusChange={handleChipStatusChange} />
      )}
      <div className="hero-group" ref={heroRef}>
          <div className="workspace-row">
            <button
              type="button"
              className="workspace"
              title={saveDirNotice ?? "更改保存目录"}
              onClick={(e) => onOpenSettings(e.currentTarget)}
            >
              <Folder size={16} strokeWidth={1.75} aria-hidden="true" />
              <span>{saveDirLabel}</span>
              <ChevronDown
                className="chev"
                size={12}
                strokeWidth={2}
                aria-hidden="true"
              />
            </button>
            <span className="workspace-spacer" />
            {runtime.id === "bilibili" && authUsable && (
              <div
                className="bilibili-entry-row"
                role="group"
                aria-label="B 站收藏入口"
              >
                <button
                  type="button"
                  className="bilibili-entry-btn"
                  data-action="open-bilibili-favorites"
                  aria-pressed={bilibiliView === "favorites"}
                  ref={favoritesEntryRef}
                  onClick={() => handleOpenBilibiliView("favorites")}
                >
                  <Bookmark size={14} strokeWidth={1.8} aria-hidden="true" />
                  收藏夹
                </button>
                <button
                  type="button"
                  className="bilibili-entry-btn"
                  data-action="open-bilibili-watchlater"
                  aria-pressed={bilibiliView === "watchlater"}
                  ref={watchlaterEntryRef}
                  onClick={() => handleOpenBilibiliView("watchlater")}
                >
                  <Clock size={14} strokeWidth={1.8} aria-hidden="true" />
                  稍后再看
                </button>
              </div>
            )}
          </div>
        <UrlBar
          url={url}
          loading={loading}
          error={resolveStatus.error}
          onUrlChange={(next) => {
            setUrl(next);
          }}
          onResolve={(next) => handleResolve(next)}
          onDiscard={discardResolve}
          cancelPendingSignal={pendingResolveCancelSignal}
          collectionsOpen={collectionsOpen}
          resetSignal={newDownloadSignal}
          discardSignal={discardSignal}
          focusToken={focusToken}
          placeholder={sourceConfig.placeholder}
          icon={
            <SourceGlyph
              icon={sourceConfig.icon}
              className="composer-glyph"
            />
          }
        />
      </div>

      {loading && !meta && !space && !youtubeCollection && !bilibiliView && (
        <article className="video-card" role="status">
          <div className="sk-note">
            <span className="pending-dot" aria-hidden="true" />
            正在获取视频信息…
          </div>
          <div className="video-top" aria-hidden="true">
            <div className="sk-thumb" />
            <div className="video-info">
              <div className="sk-line w70" />
              <div className="sk-line w40" />
              <div className="sk-line w24" />
            </div>
          </div>
          <div className="sk-block" aria-hidden="true" />
        </article>
      )}

      {collectionsView && (
        <BilibiliCollectionsView
          key={`collections:${bilibiliViewRevision}`}
          view={collectionsView}
          viewRequest={bilibiliViewRequest}
          active={active}
          onEnqueued={handleEnqueued}
          onAuthInvalid={handleAuthInvalid}
          onHide={handleHideBilibiliView}
          onEntryChange={handleCollectionEntryChange}
        />
      )}

      {(space || youtubeCollection || meta) && (
        <div key="source-view" className={sourceViewClass}>
          {space ? (
            <SpaceListView
              key={space.mid}
              mid={space.mid}
              active={active && !collectionsOpen}
              onEnqueued={handleEnqueued}
            />
          ) : youtubeCollection ? (
            <YoutubeCollectionView
              key={`${youtubeCollection.kind}:${youtubeCollection.url}:${youtubeCollection.revision}`}
              url={youtubeCollection.url}
              kind={youtubeCollection.kind}
              channel={youtubeCollection.channel}
              initialTab={youtubeCollection.tab}
              active={active && !collectionsOpen}
              onEnqueued={handleEnqueued}
            />
          ) : (
            meta && (
              <VideoCard
                runtime={runtime}
                meta={meta}
                active={active}
                refreshing={loading}
                formatsLoading={resolveStatus.formatsLoading}
                formatsError={resolveStatus.formatsError}
                onEnqueued={handleEnqueued}
                onRefresh={() => void handleResolve(meta.webpage_url, true)}
              />
            )
          )}
        </div>
      )}
    </>
  );
}
