import type { YoutubeChannelTab } from "../types";

/** Channel tabs shown in the collection view header, in YouTube's own order. */
export const YOUTUBE_CHANNEL_TABS: { id: YoutubeChannelTab; label: string }[] = [
  { id: "videos", label: "视频" },
  { id: "shorts", label: "Shorts" },
  { id: "streams", label: "直播" },
  { id: "playlists", label: "播放列表" },
];

/** Coerce a detected tab value into a channel tab; anything unknown lists videos. */
export function normalizeChannelTab(
  tab: string | null | undefined,
): YoutubeChannelTab {
  return tab === "shorts" || tab === "streams" || tab === "playlists"
    ? tab
    : "videos";
}

/**
 * Canonical URL for a channel tab, built from the backend-normalized channel
 * identifier (`@handle`, `UC…`, `c/<name>` or `user/<name>`). The backend
 * re-canonicalizes the URL before listing, so this only has to build a
 * well-formed link; `c/` names may contain a space and are percent-encoded.
 */
export function channelTabUrl(
  channel: string,
  tab: YoutubeChannelTab,
): string {
  if (channel.startsWith("@")) {
    return `https://www.youtube.com/${channel}/${tab}`;
  }
  if (channel.startsWith("c/")) {
    return `https://www.youtube.com/c/${encodeURIComponent(channel.slice(2))}/${tab}`;
  }
  if (channel.startsWith("user/")) {
    return `https://www.youtube.com/user/${encodeURIComponent(channel.slice(5))}/${tab}`;
  }
  return `https://www.youtube.com/channel/${channel}/${tab}`;
}

/** Canonical playlist URL for a list id returned by the playlists listing. */
export function playlistUrl(listId: string): string {
  return `https://www.youtube.com/playlist?list=${encodeURIComponent(listId)}`;
}
