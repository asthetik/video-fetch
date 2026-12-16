import test from "node:test";
import assert from "node:assert/strict";
import {
  allowFlacForPlatform,
  pickDefaultFormat,
  sortFormats,
} from "./formatSorting.ts";
import type { FormatOption } from "../types.ts";

function option(
  id: string,
  height: number | null,
  tbr: number,
  label: string,
): FormatOption {
  return {
    format_id: id,
    label,
    height,
    fps: 60,
    tbr,
    hires: false,
  };
}

const formats = [
  option("1080-av1", 1080, 1713, "1080p60 · AV1 · 1713kbps"),
  option("1080-avc", 1080, 3558, "1080p60 · AVC · 3558kbps"),
  option("1440-av1", 1440, 4110, "1440p60 · AV1 · 4110kbps"),
  option("1440-vp9", 1440, 6579, "1440p60 · VP9 · 6579kbps"),
];

test("Bilibili sorts by height then bitrate", () => {
  const sorted = sortFormats(formats, "bilibili");
  assert.deepEqual(
    sorted.map((f) => f.format_id),
    ["1440-vp9", "1440-av1", "1080-avc", "1080-av1"],
  );
});

test("YouTube prefers AVC among equal heights", () => {
  const sorted = sortFormats(
    [
      option("1080-av1", 1080, 5000, "1080p60 · AV1 · 5000kbps"),
      option("1080-avc", 1080, 1000, "1080p60 · AVC · 1000kbps"),
    ],
    "youtube",
  );
  assert.deepEqual(
    sorted.map((f) => f.format_id),
    ["1080-avc", "1080-av1"],
  );
  assert.equal(pickDefaultFormat(formats, "youtube")?.format_id, "1440-vp9");
});

test("YouTube hides FLAC; Bilibili keeps it", () => {
  assert.equal(allowFlacForPlatform("youtube"), false);
  assert.equal(allowFlacForPlatform("bilibili"), true);
});
