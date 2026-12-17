import { useCallback, useEffect, useRef, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { toast } from "sonner";
import { api } from "../lib/tauri";
import {
  toApiError,
  toErrorMessage,
  toLoadState,
  type LoadState,
} from "../lib/asyncAction";
import type { AuthStatus as AuthStatusType } from "../types";

const LOGIN_HINT =
  "未获取到登录凭证。请完成网页登录，或在设置 → B 站登录 导入 cookies.txt。";

/**
 * Shared auth state + actions for auth controls: initial fetch,
 * auth://status event stream, busy flags, logout confirmation, and a transient
 * hint for failures. Consumers without room for a hint line surface it as a
 * toast instead. authState is a LoadState so a failed status read is its own
 * error state with retry — never a silent stand-in for logged_out.
 */
export function useAuthActions(
  onStatusChange?: (status: AuthStatusType) => void,
) {
  const [authState, setAuthState] = useState<LoadState<AuthStatusType>>({
    status: "loading",
  });
  const [loggingIn, setLoggingIn] = useState(false);
  const [loggingOut, setLoggingOut] = useState(false);
  const [confirmLogout, setConfirmLogout] = useState(false);
  const [hint, setHint] = useState<string | null>(null);
  const generationRef = useRef(0);

  const applyStatus = useCallback(
    (next: AuthStatusType) => {
      setAuthState({ status: "ready", data: next });
      onStatusChange?.(next);
    },
    [onStatusChange],
  );

  const retryStatus = useCallback(async () => {
    const generation = ++generationRef.current;
    setAuthState({ status: "loading" });
    const next = await toLoadState(() => api.getAuthStatus());
    if (generationRef.current !== generation) return;
    if (next.status === "ready") applyStatus(next.data);
    else setAuthState(next);
  }, [applyStatus]);

  const dismissHint = useCallback(() => setHint(null), []);
  const requestLogout = useCallback(() => setConfirmLogout(true), []);
  const cancelLogout = useCallback(() => setConfirmLogout(false), []);

  useEffect(() => {
    let unlisten: (() => void) | undefined;
    let active = true;
    const generation = ++generationRef.current;
    void toLoadState(() => api.getAuthStatus()).then((next) => {
      if (!active || generationRef.current !== generation) return;
      if (next.status === "ready") applyStatus(next.data);
      else setAuthState(next);
    });
    void listen<AuthStatusType>("auth://status", (event) => {
      const next = event.payload;
      if (next === "possibly_expired") {
        // Reconcile with the persisted backend auth state: a possibly_expired
        // event can be out of order relative to a newer login/logout.
        const reconcileGeneration = ++generationRef.current;
        void toLoadState(() => api.getAuthStatus()).then((fresh) => {
          if (!active || generationRef.current !== reconcileGeneration) return;
          if (fresh.status === "ready") applyStatus(fresh.data);
          else setAuthState(fresh);
        });
        return;
      }
      generationRef.current += 1;
      applyStatus(next);
      if (next === "logged_in") {
        setHint(null);
      }
    }).then((fn) => {
      if (active) unlisten = fn;
      else fn();
    });
    return () => {
      active = false;
      unlisten?.();
    };
  }, [applyStatus]);

  const login = useCallback(async () => {
    setLoggingIn(true);
    setHint(null);
    try {
      const next = await api.startBilibiliLogin();
      generationRef.current += 1;
      applyStatus(next);
      if (next !== "logged_in") {
        setHint(LOGIN_HINT);
      }
    } catch (err) {
      const { message, kind } = toApiError(err);
      // A voluntary close is the user saying "not now" — stay silent
      // instead of nagging. Timeouts and real failures still surface.
      if (kind !== "cancelled") {
        setHint(message);
      }
    } finally {
      setLoggingIn(false);
    }
  }, [applyStatus]);

  const logout = useCallback(async () => {
    setConfirmLogout(false);
    setLoggingOut(true);
    setHint(null);
    try {
      await api.clearAuth();
      const next = await api.getAuthStatus();
      generationRef.current += 1;
      applyStatus(next);
      toast.success("已退出登录");
    } catch (err) {
      setHint(toErrorMessage(err));
    } finally {
      setLoggingOut(false);
    }
  }, [applyStatus]);

  return {
    authState,
    loggingIn,
    loggingOut,
    confirmLogout,
    hint,
    dismissHint,
    login,
    logout,
    retryStatus,
    requestLogout,
    cancelLogout,
  };
}
