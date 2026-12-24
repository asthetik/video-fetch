import test from "node:test";
import assert from "node:assert/strict";
import { historyFormatTag, historyResolution } from "./historyFormat.ts";

test("audio rows use the audio format label and flag FLAC as Hi-Res", () => {
  assert.deepEqual(
    historyFormatTag({ audio_format: "mp3", format_id: "bestaudio", output_path: "/a/x.mp3" }),
    { label: "MP3", hires: false },
  );
  assert.deepEqual(
    historyFormatTag({ audio_format: "flac", format_id: "bestaudio", output_path: "/a/x.flac" }),
    { label: "FLAC", hires: true },
  );
  assert.deepEqual(
    historyFormatTag({ audio_format: "m4a", format_id: "", output_path: null }),
    { label: "M4A", hires: false },
  );
});

test("video rows combine the output container with the resolution embedded in the selector", () => {
  assert.deepEqual(
    historyFormatTag({
      format_id: "bestvideo[height=1080][vcodec^=avc1]+bestaudio/best",
      output_path: "/Users/you/Downloads/影取/Bilibili/title.mp4",
    }),
    { label: "MP4 1080P", hires: false },
  );
  assert.deepEqual(
    historyFormatTag({
      format_id:
        "137+bestaudio[ext=m4a]/137+bestaudio/bestvideo[height<=2160]+bestaudio[ext=m4a]/bestvideo[height<=2160]+bestaudio",
      output_path: "/Users/you/Downloads/影取/YouTube/T.mkv",
    }),
    { label: "MKV 2160P", hires: false },
  );
  assert.deepEqual(
    historyFormatTag({
      format_id: "vh720",
      output_path: "/tmp/a.webm",
    }),
    { label: "WEBM 720P", hires: false },
  );
});

test("legacy bilibili qn codes map to resolution labels", () => {
  assert.equal(historyResolution("80"), "1080P");
  assert.equal(historyResolution("64"), "720P");
  assert.equal(
    historyFormatTag({ format_id: "80", output_path: "/tmp/x.mp4" })?.label,
    "MP4 1080P",
  );
});

test("unknown selectors yield no resolution and no invented container", () => {
  assert.equal(historyResolution("137"), null);
  assert.equal(historyResolution(""), null);
  assert.equal(
    historyFormatTag({ format_id: "137", output_path: null }),
    null,
  );
  assert.equal(
    historyFormatTag({ format_id: "137", output_path: "/tmp/notes.txt" }),
    null,
  );
  assert.equal(
    historyFormatTag({ format_id: "137", output_path: "/tmp/x.mp4" })?.label,
    "MP4",
  );
});
