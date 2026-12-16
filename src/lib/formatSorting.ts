import type { FormatOption } from "../types.ts";

/** Highest resolution first, then highest bitrate within the same resolution.
 *  YouTube prefers the compatibility AVC stream when two codecs share a height. */
export function sortFormats(
  formats: FormatOption[],
  platform?: string,
): FormatOption[] {
  const preferAvc = platform === "youtube";
  return [...formats].sort((a, b) => {
    const heightDiff = (b.height ?? 0) - (a.height ?? 0);
    if (heightDiff !== 0) {
      return heightDiff;
    }
    if (preferAvc) {
      const aAvc = a.label.includes("AVC");
      const bAvc = b.label.includes("AVC");
      if (aAvc !== bAvc) {
        return aAvc ? -1 : 1;
      }
    }
    return (b.tbr ?? 0) - (a.tbr ?? 0);
  });
}

export function pickDefaultFormat(
  formats: FormatOption[],
  platform?: string,
): FormatOption | null {
  return sortFormats(formats, platform)[0] ?? null;
}

/** YouTube has no lossless source upstream, so FLAC is hidden there. */
export function allowFlacForPlatform(platform?: string): boolean {
  return platform !== "youtube";
}
