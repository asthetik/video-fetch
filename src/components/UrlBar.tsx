import { useCallback, useEffect, useId, useLayoutEffect, useRef, type ReactNode } from "react";
import { SourceGlyph } from "./SourceGlyph";
import {
  EMPTY_RESOLVE_GATE,
  gateInputChange,
  gateResolveOutcome,
  gateSkipAction,
  shouldCancelPendingDebounce,
  type ResolveGate,
} from "../lib/resolveGate";
import { isRetryVisible } from "../lib/retryButton";
import { isImeComposing } from "../lib/bilibiliScroll";

interface UrlBarProps {
  url: string;
  loading: boolean;
  error: string | null;
  onUrlChange: (url: string) => void;
  /** Resolves the URL; resolves to whether the resolve succeeded. */
  onResolve: (url: string) => Promise<boolean> | boolean;
  /** Drops any in-flight resolve without starting a new one. */
  onDiscard: () => void;
  /** Bumped by 新建下载 / ⌘N: forget the dedup gate and pending attempt. */
  resetSignal?: number;
  /** Bumped when the parent retires the in-flight resolve without changing
   * the input (a source switch): the attempt is no longer running, so Enter
   * and a re-paste must not be told the same URL is still resolving. */
  discardSignal?: number;
  /** Bumped when another view opens: cancel only an unfired auto-resolve debounce. */
  cancelPendingSignal?: number;
  /** True while the collections workbench covers the source page. */
  collectionsOpen?: boolean;
  /** Bumped when focus should move to the input (after a reset). */
  focusToken?: number;
  /** Composer placeholder; defaults to the Bilibili copy for existing callers. */
  placeholder?: string;
  /** Source glyph; defaults to Bilibili. */
  icon?: ReactNode;
}

export function UrlBar({
  url,
  loading,
  error,
  onUrlChange,
  onResolve,
  onDiscard,
  resetSignal,
  discardSignal,
  cancelPendingSignal,
  collectionsOpen = false,
  focusToken,
  placeholder = "粘贴哔哩哔哩视频链接或 UP 主空间地址…",
  icon,
}: UrlBarProps) {
  const debounceRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  // Dedup gate: remembers only URLs whose resolve succeeded, so re-pasting a
  // link after a failure schedules a fresh attempt instead of dead-ending.
  const gateRef = useRef<ResolveGate>(EMPTY_RESOLVE_GATE);
  // URL of the resolve currently in flight, and an attempt counter that makes
  // a superseded outcome inert (it must not rewrite the gate).
  const pendingRef = useRef<string | null>(null);
  const attemptRef = useRef(0);
  // Whether the screen currently shows the remembered URL's result. Starting
  // a resolve clears the card (HomePage clears it), and only a successful
  // outcome puts one back.
  const resultShownRef = useRef(false);
  const urlRef = useRef(url);
  urlRef.current = url;
  const inputRef = useRef<HTMLInputElement>(null);
  const lastResetRef = useRef(resetSignal ?? 0);
  const lastDiscardRef = useRef(discardSignal ?? 0);
  const lastCancelRef = useRef(cancelPendingSignal ?? 0);
  const cancelSignalRef = useRef(cancelPendingSignal);
  cancelSignalRef.current = cancelPendingSignal;
  const debounceCancelSignalRef = useRef<number | undefined>(undefined);
  const cancelledUrlRef = useRef<string | null>(null);
  const lastCollectionsOpenRef = useRef(collectionsOpen);
  const lastFocusRef = useRef(focusToken ?? 0);
  const urlInputId = `video-url-${useId()}`;

  // Clearing a timer must also drop the ref it was stored in: the cancel
  // layout effect treats a non-null ref as an armed debounce, so a stale one
  // lets a later collections toggle cancel nothing and re-run its URL.
  const cancelDebounce = useCallback(() => {
    if (debounceRef.current) {
      clearTimeout(debounceRef.current);
    }
    debounceRef.current = null;
    debounceCancelSignalRef.current = undefined;
  }, []);

  const runResolve = useCallback(
    (trimmed: string) => {
      cancelledUrlRef.current = null;
      const attempt = ++attemptRef.current;
      pendingRef.current = trimmed;
      resultShownRef.current = false;
      void Promise.resolve(onResolve(trimmed)).then((succeeded) => {
        if (attempt !== attemptRef.current) {
          return;
        }
        pendingRef.current = null;
        resultShownRef.current = succeeded;
        // A late outcome for a URL the input moved away from must not rewrite
        // the gate: the screen no longer shows what this attempt produced.
        if (urlRef.current.trim() !== trimmed) {
          return;
        }
        gateRef.current = gateResolveOutcome(gateRef.current, trimmed, succeeded);
      });
    },
    [onResolve],
  );

  const handleSkippedSchedule = useCallback(
    (nextUrl: string) => {
      switch (gateSkipAction(nextUrl, pendingRef.current, resultShownRef.current)) {
        case "rerun":
          // The display moved away from the remembered URL (an in-flight or
          // failed attempt cleared it). Resolving it again also bumps the
          // parent's request id, discarding the other attempt's late result.
          runResolve(nextUrl.trim());
          break;
        case "discard":
          // The input cleared while another resolve is in flight. Make its
          // outcome inert and let the parent retire the spinner.
          attemptRef.current += 1;
          pendingRef.current = null;
          resultShownRef.current = false;
          onDiscard();
          break;
        case "none":
          break;
      }
    },
    [onDiscard, runResolve],
  );

  const scheduleResolve = useCallback(
    (nextUrl: string) => {
      cancelDebounce();
      const { schedule, gate } = gateInputChange(
        gateRef.current,
        nextUrl,
        pendingRef.current,
      );
      gateRef.current = gate;
      if (schedule) {
        debounceCancelSignalRef.current = cancelSignalRef.current;
        debounceRef.current = setTimeout(() => {
          debounceRef.current = null;
          debounceCancelSignalRef.current = undefined;
          runResolve(nextUrl.trim());
        }, 300);
        return;
      }
      handleSkippedSchedule(nextUrl);
    },
    [cancelDebounce, handleSkippedSchedule, runResolve],
  );

  useEffect(() => {
    return cancelDebounce;
  }, [cancelDebounce]);

  // 新建下载: a fresh composer must not remember the previous link as already
  // resolved, nor let a pending debounce fire into the cleared input.
  useEffect(() => {
    if (resetSignal === undefined || lastResetRef.current === resetSignal) {
      return;
    }
    lastResetRef.current = resetSignal;
    cancelDebounce();
    cancelledUrlRef.current = null;
    gateRef.current = EMPTY_RESOLVE_GATE;
    pendingRef.current = null;
    attemptRef.current += 1;
    resultShownRef.current = false;
  }, [cancelDebounce, resetSignal]);

  // The parent retired the in-flight resolve itself (source switch). The
  // superseded attempt has no outcome left to wait for: its result is already
  // dropped, so it must stop counting as in flight — otherwise Enter and a
  // re-paste of the same link stay ignored until the backend settle of a
  // resolve nobody is watching. resultShownRef is left alone: it mirrors
  // whether the screen shows the remembered URL's card, and the switch hides
  // the page without unmounting that card — a resolve that was in flight
  // already cleared it when it started.
  useEffect(() => {
    if (discardSignal === undefined || lastDiscardRef.current === discardSignal) {
      return;
    }
    lastDiscardRef.current = discardSignal;
    // A paste debounce still unfired would start its resolve on the hidden
    // page; the switch retires it like the attempt in flight.
    cancelDebounce();
    attemptRef.current += 1;
    pendingRef.current = null;
  }, [cancelDebounce, discardSignal]);

  useLayoutEffect(() => {
    if (
      cancelPendingSignal === undefined ||
      lastCancelRef.current === cancelPendingSignal
    ) {
      return;
    }
    lastCancelRef.current = cancelPendingSignal;
    if (
      debounceRef.current &&
      shouldCancelPendingDebounce(
        debounceCancelSignalRef.current,
        cancelPendingSignal,
      )
    ) {
      clearTimeout(debounceRef.current);
      debounceRef.current = null;
      debounceCancelSignalRef.current = undefined;
      const pendingUrl = urlRef.current.trim();
      cancelledUrlRef.current = pendingUrl || null;
      gateRef.current = gateInputChange(gateRef.current, urlRef.current).gate;
    }
  }, [cancelPendingSignal]);

  useEffect(() => {
    const wasOpen = lastCollectionsOpenRef.current;
    lastCollectionsOpenRef.current = collectionsOpen;
    if (!wasOpen || collectionsOpen) {
      return;
    }
    const cancelled = cancelledUrlRef.current;
    cancelledUrlRef.current = null;
    if (cancelled && urlRef.current.trim() === cancelled) {
      scheduleResolve(cancelled);
    }
  }, [collectionsOpen, scheduleResolve]);

  useEffect(() => {
    if (focusToken === undefined || lastFocusRef.current === focusToken) {
      return;
    }
    lastFocusRef.current = focusToken;
    inputRef.current?.focus();
  }, [focusToken]);

  function handleChange(value: string) {
    cancelledUrlRef.current = null;
    onUrlChange(value);
    scheduleResolve(value);
  }

  function handleRetry() {
    const trimmed = url.trim();
    if (!trimmed) {
      return;
    }
    cancelDebounce();
    // Retry bypasses the dedup gate: an error state must always re-run.
    runResolve(trimmed);
  }

  function handleSubmit() {
    const trimmed = url.trim();
    if (!trimmed || loading) {
      return;
    }
    cancelDebounce();
    // Same gate as the debounced path: Enter flushes a pending resolve now,
    // retries after a failure, and does nothing while the remembered URL's
    // result is on screen or the same URL is still resolving (resolving
    // again would only blank the card and supersede the in-flight work).
    const { schedule, gate } = gateInputChange(
      gateRef.current,
      trimmed,
      pendingRef.current,
    );
    gateRef.current = gate;
    if (schedule) {
      runResolve(trimmed);
      return;
    }
    handleSkippedSchedule(trimmed);
  }

  return (
    <>
      <div className="composer">
        <div className="composer-input">
          {icon ?? <SourceGlyph icon="bilibili" className="composer-glyph" />}
          <input
            ref={inputRef}
            id={urlInputId}
            aria-label="视频链接"
            type="url"
            placeholder={placeholder}
            value={url}
            onChange={(e) => handleChange(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Enter" && !isImeComposing(e.nativeEvent)) {
                e.preventDefault();
                handleSubmit();
              }
            }}
            onFocus={(e) => {
              if (url.trim()) {
                e.currentTarget.select();
              }
            }}
            onClick={(e) => {
              if (url.trim()) {
                e.currentTarget.select();
              }
            }}
          />
        </div>
      </div>
      {loading && (
        <p className="url-hint" role="status">
          正在解析链接…
        </p>
      )}
      {error && !loading && (
        <p className="url-hint error">
          {error}
          {/* The error stays readable after the input empties, but retry only
              offers itself while there is a URL to retry — see isRetryVisible. */}
          {isRetryVisible(error, url) && (
            <button
              type="button"
              className="btn btn-sm hint-action"
              onClick={handleRetry}
            >
              重试
            </button>
          )}
        </p>
      )}
      {!loading && !error && url.trim() && (
        <p className="url-hint">粘贴或修改链接后自动解析</p>
      )}
    </>
  );
}
