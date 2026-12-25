import type {
  DownloadConflict,
  DownloadJob,
  UrlKind,
  VideoMeta,
} from "../types.ts";
import type { CheckConflictArgs, EnqueueArgs } from "./tauri.ts";

export type SourceId = "bilibili" | "youtube";

/** Sources enabled in the sidebar/source switcher, in sidebar order. */
export const SOURCE_IDS = ["bilibili", "youtube"] as const satisfies readonly SourceId[];
export type EnabledSourceId = (typeof SOURCE_IDS)[number];

function isEnabledSourceId(id: string): id is EnabledSourceId {
  return (SOURCE_IDS as readonly string[]).includes(id);
}

export function isSourcePage(page: string): page is EnabledSourceId {
  return isEnabledSourceId(page);
}

/** User-facing label for a platform id, or null when no enabled source owns it. */
export function sourceLabelForPlatform(
  platform: string | null | undefined,
): string | null {
  if (!platform) {
    return null;
  }
  return isEnabledSourceId(platform) ? SOURCE_CONFIGS[platform].label : null;
}

/** Increment one source's "new download" reset counter without touching others. */
export function bumpSourceSignal(
  signals: Record<EnabledSourceId, number>,
  source: EnabledSourceId,
): Record<EnabledSourceId, number> {
  return { ...signals, [source]: signals[source] + 1 };
}

export interface SourceConfig {
  id: SourceId;
  label: string;
  /** Icon key rendered by Sidebar; kept out of this module so it stays testable in Node. */
  icon: "bilibili" | "youtube";
  /** Composer placeholder shown on this source page. */
  placeholder: string;
  /** Whether this source owns Bilibili-style login/cookie UI and auth events. */
  hasAuth: boolean;
}

export const SOURCE_CONFIGS: Record<SourceId, SourceConfig> = {
  bilibili: {
    id: "bilibili",
    label: "哔哩哔哩",
    icon: "bilibili",
    placeholder: "粘贴哔哩哔哩视频链接或 UP 主空间地址…",
    hasAuth: true,
  },
  youtube: {
    id: "youtube",
    label: "YouTube",
    icon: "youtube",
    placeholder: "粘贴 YouTube 视频、播放列表或频道链接…",
    hasAuth: false,
  },
};

export interface SourceNavEntry {
  id: EnabledSourceId;
  label: string;
  icon: SourceConfig["icon"];
}

export const SOURCE_NAV: SourceNavEntry[] = SOURCE_IDS.map((id) => ({
  id,
  label: SOURCE_CONFIGS[id].label,
  icon: SOURCE_CONFIGS[id].icon,
}));

// These host allowlists mirror the Rust classifiers (is_bilibili_url,
// parse_space_mid, YOUTUBE_HOSTS in src-tauri/src/platform/);
// sources.test.ts pins the sets against that source.
const BILIBILI_HOSTS = new Set([
  "bilibili.com",
  "www.bilibili.com",
  "m.bilibili.com",
  "b23.tv",
  "www.b23.tv",
  "space.bilibili.com",
]);

const YOUTUBE_HOSTS = new Set([
  "youtube.com",
  "www.youtube.com",
  "m.youtube.com",
  "music.youtube.com",
  "youtu.be",
  "youtube-nocookie.com",
  "www.youtube-nocookie.com",
]);

/** Which source page owns a pasted http(s) URL; null for unknown/malformed hosts. */
export function sourceIdForUrl(raw: string): SourceId | null {
  let parsed: URL;
  try {
    parsed = new URL(raw.trim());
  } catch {
    return null;
  }
  if (parsed.protocol !== "http:" && parsed.protocol !== "https:") {
    return null;
  }
  const host = parsed.hostname.toLowerCase().replace(/\.$/, "");
  if (BILIBILI_HOSTS.has(host)) {
    return "bilibili";
  }
  if (YOUTUBE_HOSTS.has(host)) {
    return "youtube";
  }
  return null;
}

/** User-facing rejection for a URL pasted into `sourceId`'s page, or null when owned. */
export function sourceRejectionForUrl(
  sourceId: SourceId,
  raw: string,
): string | null {
  const owner = sourceIdForUrl(raw);
  if (!owner) {
    return "请粘贴哔哩哔哩或 YouTube 视频、播放列表或频道链接";
  }
  if (owner !== sourceId) {
    const label = SOURCE_CONFIGS[owner]?.label ?? owner;
    return `请在「${label}」页面粘贴该链接`;
  }
  return null;
}

export interface SourceRuntime {
  id: SourceId;
  hasAuth: boolean;
  detectUrl(url: string): Promise<UrlKind>;
  nextResolveId(): Promise<number>;
  resolveUrl(url: string, force: boolean, requestId: number): Promise<VideoMeta>;
  checkDownloadConflict(args: CheckConflictArgs): Promise<DownloadConflict>;
  enqueue(args: EnqueueArgs): Promise<DownloadJob>;
}
