import { useEffect, useLayoutEffect, useRef, useState } from "react";
import {
  YOUTUBE_CHANNEL_TABS,
  channelTabUrl,
  normalizeChannelTab,
  playlistUrl,
} from "../lib/youtubeChannel";
import type { YoutubeChannelTab, YoutubePlaylistItem } from "../types";
import { YoutubePlaylistsPanel } from "./YoutubePlaylistsPanel";
import { YoutubeVideoPanel } from "./YoutubeVideoPanel";

interface YoutubeCollectionViewProps {
  /** The pasted URL (playlist kind) or channel URL (channel kind). */
  url: string;
  kind: "playlist" | "channel";
  /** Backend-normalized channel identifier; required for the channel kind. */
  channel?: string;
  /** Channel tab from URL detection (videos / shorts / streams / playlists). */
  initialTab?: string;
  active?: boolean;
  onEnqueued: (count: number) => void;
}

interface EnteredPlaylist {
  listId: string;
  title: string;
}

/**
 * YouTube collection view: a pasted playlist URL lists its videos directly;
 * a channel URL opens the channel shell with the 视频 / Shorts / 直播 / 播放列表
 * tabs. The playlists tab lists playlist references one page at a time and
 * drills into a playlist's video list (with a back link) in place, matching
 * the two-level browse YouTube itself uses.
 */
export function YoutubeCollectionView({
  url,
  kind,
  channel,
  initialTab,
  active = true,
  onEnqueued,
}: YoutubeCollectionViewProps) {
  const rootRef = useRef<HTMLElement>(null);
  const pendingFocusRef = useRef<"panel-heading" | "playlists-tab" | null>(
    null,
  );
  const [tab, setTab] = useState<YoutubeChannelTab>(() =>
    normalizeChannelTab(initialTab),
  );
  const [entered, setEntered] = useState<EnteredPlaylist | null>(null);
  const [channelName, setChannelName] = useState("");

  const isChannel = kind === "channel";
  const drilldown = tab === "playlists" ? entered : null;
  const listKey = !isChannel
    ? `playlist-url:${url}`
    : tab === "playlists"
      ? drilldown
        ? `channel-playlist:${drilldown.listId}`
        : "channel-playlists"
      : `channel-tab:${channel ?? ""}:${tab}`;

  // A new list identity starts at the top of the page: switching tabs or
  // drilling into/out of a playlist must not carry the old scroll offset.
  useEffect(() => {
    const scroller = rootRef.current?.closest<HTMLElement>(".main");
    if (scroller) {
      scroller.scrollTop = 0;
    }
  }, [listKey]);

  // Drilling in or returning unmounts the control that was activated along
  // with its panel, which would drop focus to body. Hand focus to the new
  // panel heading when a playlist opens and back to the playlists tab on
  // return (its panel's heading may still be absent while the first page
  // loads).
  useLayoutEffect(() => {
    const pending = pendingFocusRef.current;
    if (!pending) return;
    pendingFocusRef.current = null;
    if (pending === "playlists-tab") {
      rootRef.current
        ?.querySelector<HTMLButtonElement>(
          '[data-action="youtube-channel-tab"][data-tab="playlists"]',
        )
        ?.focus({ preventScroll: true });
      return;
    }
    rootRef.current
      ?.querySelector<HTMLElement>(".space-header .page-title")
      ?.focus({ preventScroll: true });
  }, [listKey]);

  function handleTabClick(next: YoutubeChannelTab) {
    if (next === tab) {
      // Clicking the active 播放列表 tab while drilled into a playlist returns
      // to the playlist list; other active-tab clicks are inert.
      if (drilldown) {
        setEntered(null);
      }
      return;
    }
    setTab(next);
    setEntered(null);
  }

  function openPlaylist(playlist: YoutubePlaylistItem) {
    pendingFocusRef.current = "panel-heading";
    setEntered({ listId: playlist.list_id, title: playlist.title });
  }

  function backToPlaylists() {
    pendingFocusRef.current = "playlists-tab";
    setEntered(null);
  }

  if (!isChannel) {
    return (
      <section className="space-list-block" ref={rootRef}>
        <YoutubeVideoPanel
          key={listKey}
          url={url}
          header="playlist"
          active={active}
          onEnqueued={onEnqueued}
        />
      </section>
    );
  }

  return (
    <section className="space-list-block" ref={rootRef}>
      <div className="yt-channel-head">
        <h2 className="page-title" tabIndex={-1}>{channelName || channel || ""}</h2>
        <div className="segmented" role="group" aria-label="频道栏目">
          {YOUTUBE_CHANNEL_TABS.map(({ id, label }) => (
            <button
              key={id}
              type="button"
              aria-pressed={tab === id}
              className={tab === id ? "segment-item on" : "segment-item"}
              data-action="youtube-channel-tab"
              data-tab={id}
              onClick={() => handleTabClick(id)}
            >
              {label}
            </button>
          ))}
        </div>
      </div>
      {tab === "playlists" && !drilldown ? (
        <YoutubePlaylistsPanel
          key={listKey}
          channel={channel ?? ""}
          active={active}
          onOpen={openPlaylist}
          onUploader={setChannelName}
        />
      ) : (
        <YoutubeVideoPanel
          key={listKey}
          url={
            drilldown
              ? playlistUrl(drilldown.listId)
              : channelTabUrl(channel ?? "", tab)
          }
          header={drilldown ? "channel-playlist" : "channel-tab"}
          fallbackTitle={drilldown?.title}
          onBackToPlaylists={backToPlaylists}
          active={active}
          onEnqueued={onEnqueued}
          onUploader={setChannelName}
        />
      )}
    </section>
  );
}
