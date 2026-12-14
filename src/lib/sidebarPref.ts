/**
 * Sidebar collapse preference persisted in localStorage under
 * `videofetch.sidebar` ("expanded" | "collapsed").
 *
 * Every storage access is wrapped: a blocked or full localStorage (private
 * windows, embedded webviews, quota) must never break navigation. When
 * storage is unavailable the preference simply holds for this session.
 */
export const SIDEBAR_STORAGE_KEY = "videofetch.sidebar";

export type SidebarPref = "expanded" | "collapsed";

export interface SidebarStorage {
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
}

function browserStorage(): SidebarStorage | null {
  try {
    if (typeof localStorage === "undefined") {
      return null;
    }
    return localStorage;
  } catch {
    return null;
  }
}

/** Only the exact stored "collapsed" collapses the sidebar; anything else is expanded. */
export function parseSidebarPref(raw: string | null | undefined): SidebarPref {
  return raw === "collapsed" ? "collapsed" : "expanded";
}

export function readSidebarPref(
  storage: SidebarStorage | null = browserStorage(),
): SidebarPref {
  if (!storage) {
    return "expanded";
  }
  try {
    return parseSidebarPref(storage.getItem(SIDEBAR_STORAGE_KEY));
  } catch {
    return "expanded";
  }
}

export function writeSidebarPref(
  pref: SidebarPref,
  storage: SidebarStorage | null = browserStorage(),
): void {
  if (!storage) {
    return;
  }
  try {
    storage.setItem(SIDEBAR_STORAGE_KEY, pref);
  } catch {
    // Storage full or blocked: keep the in-memory state for this session.
  }
}
