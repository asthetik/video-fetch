import type { DownloadJob } from "../types";

export interface HistoryFormatTag {
  label: string;
  /** True for lossless FLAC rows; renders the separate Hi-Res chip. */
  hires: boolean;
}

const VIDEO_EXTENSIONS = new Set([
  "mp4",
  "mkv",
  "webm",
  "mov",
  "m4v",
  "flv",
  "ts",
  "avi",
]);

// Legacy bilibili rows stored the bare qn code as format_id instead of the
// yt-dlp selector the current playurl parser builds.
const BILIBILI_QN_RESOLUTION: Record<string, string> = {
  "16": "360P",
  "32": "480P",
  "64": "720P",
  "74": "720P60",
  "80": "1080P",
  "112": "1080P+",
  "116": "1080P60",
  "120": "4K",
  "125": "4K",
  "127": "8K",
};

/**
 * Derive a display resolution from the stored yt-dlp format selector:
 * batch height tiers are "vh{H}", bilibili/YouTube selectors embed
 * "height={H}" or "height<={H}", and legacy bilibili rows carry a qn code.
 * Anything else (bare numeric YouTube itags) yields null rather than a guess.
 */
export function historyResolution(
  formatId: string,
  platform?: string | null,
): string | null {
  const trimmed = formatId.trim();
  if (!trimmed) {
    return null;
  }
  const tier = /^vh(\d+)$/i.exec(trimmed);
  if (tier) {
    return `${Number(tier[1])}P`;
  }
  const height = /height(?:<=|=)(\d+)/.exec(trimmed);
  if (height) {
    return `${Number(height[1])}P`;
  }
  // Bare numeric ids are legacy bilibili qn codes only; a numeric YouTube
  // itag (e.g. "16" = 480p) must not be read through the bilibili table.
  if (platform === "bilibili") {
    return BILIBILI_QN_RESOLUTION[trimmed] ?? null;
  }
  return null;
}

function containerLabel(outputPath: string | null | undefined): string | null {
  if (!outputPath) {
    return null;
  }
  const base = outputPath.replace(/\\/g, "/").split("/").pop() ?? "";
  const dot = base.lastIndexOf(".");
  if (dot <= 0) {
    return null;
  }
  const ext = base.slice(dot + 1).toLowerCase();
  return VIDEO_EXTENSIONS.has(ext) ? ext.toUpperCase() : null;
}

/**
 * Row format chip: audio rows show the audio format (MP3 / M4A / FLAC +
 * Hi-Res); video rows combine the container from output_path with the
 * derived resolution, e.g. "MP4 1080P". Returns null when nothing reliable
 * can be shown (e.g. a failed video row with no output file and a selector
 * that carries no height).
 */
export function historyFormatTag(
  job: Pick<
    DownloadJob,
    "audio_format" | "format_id" | "output_path" | "platform"
  >,
): HistoryFormatTag | null {
  const audio = job.audio_format?.trim().toLowerCase();
  if (audio) {
    return { label: audio.toUpperCase(), hires: audio === "flac" };
  }
  const label = [
    containerLabel(job.output_path),
    historyResolution(job.format_id, job.platform),
  ]
    .filter(Boolean)
    .join(" ");
  return label ? { label, hires: false } : null;
}
