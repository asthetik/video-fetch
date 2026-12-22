import type { UpdateStatus } from "../types";

/** Event name the backend emits the `UpdateStatus` snapshot on. */
export const UPDATE_STATUS_EVENT = "update://status";

/** localStorage key remembering which ready version's prompt was dismissed. */
export const UPDATE_DISMISSED_KEY = "videofetch.update.dismissedVersion";

export interface UpdateBadge {
  text: string;
  title: string;
}

/**
 * Sidebar 关于 badge: a readable pill while expanded ("新版本" / "42%" /
 * "重启更新"); the rail CSS shrinks the same element to a corner dot.
 */
export function sidebarBadge(status: UpdateStatus | null): UpdateBadge | null {
  if (!status) return null;
  const version = status.availableVersion ?? "";
  switch (status.phase) {
    case "ready":
      return {
        text: "重启更新",
        title: `新版本 v${version} 已下载，点击打开关于页安装`,
      };
    case "error":
      if (status.errorKind === "install" && version) {
        return {
          text: "安装失败",
          title: `新版本 v${version} 安装失败，点击打开关于页重试`,
        };
      }
      return version
        ? { text: "新版本", title: `发现新版本 v${version}，点击打开关于页` }
        : null;
    case "available":
      return { text: "新版本", title: `发现新版本 v${version}，点击打开关于页` };
    case "downloading": {
      const text = status.progress === null ? "更新中" : `${status.progress}%`;
      return {
        text,
        title: `正在下载更新 v${version}（${text}），点击打开关于页`,
      };
    }
    default:
      return null;
  }
}

/** Whether the bottom-right "ready to install" prompt card is shown. */
export function promptVisible(
  status: UpdateStatus | null,
  dismissedVersion: string | null,
): boolean {
  return (
    !!status &&
    status.phase === "ready" &&
    status.availableVersion !== null &&
    status.availableVersion !== dismissedVersion
  );
}

export function readDismissedVersion(): string | null {
  try {
    if (typeof localStorage === "undefined") return null;
    return localStorage.getItem(UPDATE_DISMISSED_KEY);
  } catch {
    return null;
  }
}

export function writeDismissedVersion(version: string): void {
  try {
    if (typeof localStorage === "undefined") return;
    localStorage.setItem(UPDATE_DISMISSED_KEY, version);
  } catch {
    // Storage unavailable: the dismissal still holds for this session.
  }
}

export type UpdateAction = "check" | "download" | "install" | "retry";

export interface UpdateCopy {
  /** Version-row status line. */
  desc: string;
  /** Warning hint under the status line; null when there is nothing to say. */
  hint: string | null;
  action: UpdateAction | null;
}

/** Version-row copy and primary action for every backend phase. */
export function describeUpdate(status: UpdateStatus | null): UpdateCopy {
  if (!status) {
    return { desc: "正在读取更新状态…", hint: null, action: null };
  }
  const version = status.availableVersion ?? "";
  switch (status.phase) {
    case "idle":
      return {
        desc: `当前版本 v${status.currentVersion}`,
        hint: null,
        action: status.supported ? "check" : null,
      };
    case "checking":
      return { desc: "正在检查更新…", hint: null, action: null };
    case "up_to_date":
      return {
        desc: `当前版本 v${status.currentVersion}，已是最新版本`,
        hint: null,
        action: status.supported ? "check" : null,
      };
    case "available":
      return {
        desc: `发现新版本 v${version}（当前 v${status.currentVersion}）`,
        hint: null,
        action: "download",
      };
    case "downloading": {
      const pct = status.progress === null ? "" : ` · ${status.progress}%`;
      return { desc: `正在下载更新 v${version}${pct}`, hint: null, action: null };
    }
    case "ready":
      return { desc: `v${version} 已下载，重启后生效`, hint: null, action: "install" };
    case "error": {
      if (status.errorKind === "install") {
        return {
          desc: "安装更新失败",
          hint: "请关闭占用安装目录的程序，或检查写入权限后重试",
          action: "retry",
        };
      }
      if (status.errorKind === "check") {
        return {
          desc: "检查更新失败",
          hint: "请检查网络连接后重试",
          action: "retry",
        };
      }
      return {
        desc: "下载更新失败",
        hint: status.autoUpdateEnabled
          ? "请检查网络连接后重试；自动更新会在下一轮检查时重试"
          : "请检查网络连接后重试",
        action: "retry",
      };
    }
    case "installing":
      return { desc: "正在安装更新…", hint: null, action: null };
  }
}

/** Whether an update can be handed to the installer now: a downloaded
 *  package is ready, or the previous install failed and is retryable. */
export function installableUpdate(
  status: Pick<UpdateStatus, "phase" | "errorKind"> | null | undefined,
): boolean {
  return (
    status?.phase === "ready" ||
    (status?.phase === "error" && status.errorKind === "install")
  );
}

export interface FocusRestoreCandidate {
  readonly isConnected: boolean;
  getClientRects(): ArrayLike<unknown>;
}

/** Target to focus when the installing overlay unmounts: the opener when it
 *  is still rendered and focusable, otherwise the sidebar 关于 entry (a
 *  prompt or dialog opener unmounts with the overlay, leaving body). */
export function restorableFocusTarget<T extends FocusRestoreCandidate>(
  previous: T | null,
  doc: { body: T | null; documentElement: T | null },
  fallback: () => T | null,
): T | null {
  if (
    previous !== null &&
    previous !== doc.body &&
    previous !== doc.documentElement &&
    previous.isConnected &&
    previous.getClientRects().length > 0
  ) {
    return previous;
  }
  return fallback();
}

/** About-page hint for an install that cannot run in-app updates. Only
 *  points at manual downloads when an update version is actually known. */
export function unsupportedUpdateHint(
  status: Pick<UpdateStatus, "availableVersion">,
): string {
  return status.availableVersion
    ? "当前安装方式不支持应用内自动更新，请前往 GitHub Releases 下载新版本，或使用系统包管理器更新。"
    : "当前安装方式不支持应用内自动更新（开发模式或该安装格式）。";
}

/** Release notes block visibility: an update is known and the state is past
 *  the check (or shows an error for that same version). */
export function showUpdateNotes(status: UpdateStatus | null): boolean {
  if (!status || !status.availableVersion) return false;
  return (
    status.phase === "available" ||
    status.phase === "downloading" ||
    status.phase === "ready" ||
    status.phase === "error"
  );
}

/** Warning line on the prompt card when downloads are still active. */
export function promptJobsWarning(activeJobs: number): string | null {
  if (activeJobs <= 0) return null;
  return activeJobs === 1
    ? "有 1 个下载任务进行中，重启后会暂停。"
    : `有 ${activeJobs} 个下载任务进行中，重启后会暂停。`;
}

/** Confirmation copy before restarting with active downloads. */
export function restartConfirmMessage(
  version: string,
  activeJobs: number,
): string {
  const jobs =
    activeJobs === 1 ? "1 个下载任务" : `${activeJobs} 个下载任务`;
  const them = activeJobs === 1 ? "它" : "它们";
  return `更新到 v${version} 需要重启应用。还有 ${jobs}进行中，重启会中断${them}；下次启动后任务会显示为已暂停，可手动继续。`;
}
