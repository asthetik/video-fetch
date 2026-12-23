import test from "node:test";
import assert from "node:assert/strict";
import {
  YOUTUBE_CHANNEL_TABS,
  channelTabUrl,
  normalizeChannelTab,
  playlistUrl,
} from "./youtubeChannel.ts";

test("channel tabs keep YouTube's order and labels", () => {
  assert.deepEqual(
    YOUTUBE_CHANNEL_TABS.map((tab) => tab.id),
    ["videos", "shorts", "streams", "playlists"],
  );
  assert.deepEqual(
    YOUTUBE_CHANNEL_TABS.map((tab) => tab.label),
    ["视频", "Shorts", "直播", "播放列表"],
  );
});

test("normalizeChannelTab keeps known tabs and defaults to videos", () => {
  assert.equal(normalizeChannelTab("playlists"), "playlists");
  assert.equal(normalizeChannelTab("shorts"), "shorts");
  assert.equal(normalizeChannelTab("streams"), "streams");
  assert.equal(normalizeChannelTab("videos"), "videos");
  assert.equal(normalizeChannelTab(undefined), "videos");
  assert.equal(normalizeChannelTab(null), "videos");
  assert.equal(normalizeChannelTab("live"), "videos");
});

test("channelTabUrl builds canonical URLs for every channel identifier form", () => {
  assert.equal(
    channelTabUrl("@minkoder", "playlists"),
    "https://www.youtube.com/@minkoder/playlists",
  );
  assert.equal(
    channelTabUrl("@minkoder", "videos"),
    "https://www.youtube.com/@minkoder/videos",
  );
  assert.equal(
    channelTabUrl("UCJhxD5EcWFKhw__8hnr3yUg", "shorts"),
    "https://www.youtube.com/channel/UCJhxD5EcWFKhw__8hnr3yUg/shorts",
  );
  assert.equal(
    channelTabUrl("c/Foo Bar", "streams"),
    "https://www.youtube.com/c/Foo%20Bar/streams",
  );
  assert.equal(
    channelTabUrl("user/SomeUser", "playlists"),
    "https://www.youtube.com/user/SomeUser/playlists",
  );
});

test("playlistUrl encodes the list id into a canonical playlist link", () => {
  assert.equal(
    playlistUrl("PLSo-C2L8kdSNq9lwnW_w9StHNPk13FS3F"),
    "https://www.youtube.com/playlist?list=PLSo-C2L8kdSNq9lwnW_w9StHNPk13FS3F",
  );
  assert.equal(
    playlistUrl("OLAK5uy_abc"),
    "https://www.youtube.com/playlist?list=OLAK5uy_abc",
  );
});
