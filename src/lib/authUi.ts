import type { AuthStatus } from "../types";
import type { LoadState } from "./asyncAction";

/**
 * View models for the auth controls. A failed status read is its own explicit
 * error state with a retry: "未登录" may only appear after a successful read
 * that actually returned logged_out, never as a stand-in for a failure.
 */

/** Whether a confirmed status carries a usable Bilibili session. */
export function hasUsableCookies(status: AuthStatus): boolean {
  return status === "logged_in";
}

/** Whether a LoadState (loading/error/ready) confirms a usable Bilibili session. */
export function canUseBilibiliAuth(state: LoadState<AuthStatus>): boolean {
  return state.status === "ready" && hasUsableCookies(state.data);
}

export type AuthLabelTone = "ok" | "warn" | "muted" | "error";

/** Settings-row label for the current auth read. */
export function authStatusLabel(state: LoadState<AuthStatus>): string {
  if (state.status === "error") return "读取登录状态失败";
  if (state.status === "loading") return "读取登录状态…";
  switch (state.data) {
    case "logged_in":
      return "已登录";
    case "possibly_expired":
      return "登录可能过期";
    case "logged_out":
      return "未登录";
  }
}

/** Tone class (auth-label <tone>) for the settings-row label. */
export function authLabelTone(state: LoadState<AuthStatus>): AuthLabelTone {
  if (state.status === "error") return "error";
  if (state.status === "loading") return "muted";
  switch (state.data) {
    case "logged_in":
      return "ok";
    case "possibly_expired":
      return "warn";
    case "logged_out":
      return "muted";
  }
}

export interface AuthChipView {
  /** What a click does: login, log out, or retry a failed status read. */
  action: "login" | "logout" | "retry";
  /** Button text while no login/logout call is in flight. */
  label: string;
  /** Tooltip text. */
  title: string;
  /** State suffix for the `auth-chip <state>` class chain. */
  stateClass: string;
  disabled: boolean;
}

/** Header-chip presentation for the current auth read. */
export function authChipView(state: LoadState<AuthStatus>): AuthChipView {
  if (state.status === "loading") {
    return {
      action: "retry",
      label: "读取中…",
      title: "正在读取登录状态…",
      // Own class so .auth-chip.loading can style the in-flight read as its
      // own state; the old "unknown" had no CSS rule, so the chip rendered
      // exactly like the muted logged-out dot.
      stateClass: "loading",
      disabled: true,
    };
  }
  if (state.status === "error") {
    return {
      action: "retry",
      label: "重试",
      title: "读取登录状态失败 · 点击重试",
      stateClass: "error",
      disabled: false,
    };
  }
  switch (state.data) {
    case "logged_in":
      return {
        action: "logout",
        label: "登出",
        title: "已登录 · 点击退出登录",
        stateClass: "logged_in",
        disabled: false,
      };
    case "possibly_expired":
      // A stale session is exactly when the user wants a fresh login: the
      // chip re-logs-in directly. Logout stays on the settings row, which
      // offers both actions in this state.
      return {
        action: "login",
        label: "重新登录",
        title: "登录可能过期 · 点击重新登录",
        stateClass: "possibly_expired",
        disabled: false,
      };
    case "logged_out":
      return {
        action: "login",
        label: "登录",
        title: "未登录 · 点击登录 B 站",
        stateClass: "logged_out",
        disabled: false,
      };
  }
}
