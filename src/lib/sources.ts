import type {
  DownloadConflict,
  DownloadJob,
  UrlKind,
  VideoMeta,
} from "../types.ts";
import type { CheckConflictArgs, EnqueueArgs } from "./tauri.ts";

export type SourceId = "bilibili" | "youtube";

/**
 * Sources enabled in the sidebar/source switcher. YouTube is declared in the
 * type and runtime registry already; it joins this list when its page lands.
 */
export const SOURCE_IDS = ["bilibili"] as const satisfies readonly SourceId[];
export type EnabledSourceId = (typeof SOURCE_IDS)[number];

export function isSourcePage(page: string): page is EnabledSourceId {
  return (SOURCE_IDS as readonly string[]).includes(page);
}

export interface SourceConfig {
  id: SourceId;
  label: string;
  /** Icon key rendered by Sidebar; kept out of this module so it stays testable in Node. */
  icon: "bilibili" | "youtube";
  /** Composer placeholder (YouTube gets its own copy when its page lands). */
  placeholder: string;
  /** Whether this source owns Bilibili-style login/cookie UI and auth events. */
  hasAuth: boolean;
}

export const SOURCE_CONFIGS: Partial<Record<SourceId, SourceConfig>> = {
  bilibili: {
    id: "bilibili",
    label: "哔哩哔哩",
    icon: "bilibili",
    placeholder: "粘贴哔哩哔哩视频链接或 UP 主空间地址…",
    hasAuth: true,
  },
};

export interface SourceNavEntry {
  id: EnabledSourceId;
  label: string;
  icon: SourceConfig["icon"];
}

export const SOURCE_NAV: SourceNavEntry[] = SOURCE_IDS.flatMap((id) => {
  const config = SOURCE_CONFIGS[id];
  return config ? [{ id, label: config.label, icon: config.icon }] : [];
});

export interface SourceRuntime {
  id: SourceId;
  hasAuth: boolean;
  detectUrl(url: string): Promise<UrlKind>;
  nextResolveId(): Promise<number>;
  resolveUrl(url: string, force: boolean, requestId: number): Promise<VideoMeta>;
  checkDownloadConflict(args: CheckConflictArgs): Promise<DownloadConflict>;
  enqueue(args: EnqueueArgs): Promise<DownloadJob>;
}
