import { useEffect, useState } from "react";
import { Play } from "lucide-react";

/**
 * Cover thumbnail for list rows and the resolved-video card.
 *
 * The B 站 CDN (hdslb.com) answers 403 to any request whose Referer is not
 * bilibili.com, and a Tauri webview always sends `tauri://localhost`, so a
 * valid cover URL still fails to load. A request without any Referer is
 * accepted, so every cover request carries `no-referrer`.
 *
 * A missing or refused cover falls back to the app's own gradient tile, and
 * the tile keeps the row's box, so titles stay aligned whether or not a
 * cover loads.
 */
export function CoverThumb({
  src,
  variant = "row",
}: {
  src?: string | null;
  variant?: "row" | "card";
}) {
  const [failed, setFailed] = useState(false);
  // A different cover (recycled row) deserves a fresh load attempt.
  useEffect(() => setFailed(false), [src]);

  if (!src || failed) {
    return variant === "card" ? (
      <div className="video-thumb video-thumb-empty" aria-hidden="true" />
    ) : (
      <span className="space-thumb cover-thumb-fallback" aria-hidden="true">
        <Play size={14} strokeWidth={2} />
      </span>
    );
  }

  return variant === "card" ? (
    <img
      className="video-thumb"
      src={src}
      alt=""
      referrerPolicy="no-referrer"
      onError={() => setFailed(true)}
    />
  ) : (
    <img
      className="space-thumb"
      src={src}
      alt=""
      loading="lazy"
      referrerPolicy="no-referrer"
      onError={() => setFailed(true)}
    />
  );
}
