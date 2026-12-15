/** macOS desktop webviews (WKWebView) report "Macintosh" in the UA; Windows
 * and Linux do not. Same heuristic App.tsx and Sidebar.tsx use for the ⌘N
 * label. Known false positive: iPadOS "request desktop site" Safari also
 * reports Macintosh, but this app ships desktop targets only. */
export function isMacUserAgent(ua: string): boolean {
  return /Mac/i.test(ua);
}

/** Tag `<html>` as macOS before the first render. The overlay-titlebar CSS
 * (the 32px web title strip, its drag region and the sidebar/main offsets) is
 * scoped to `html.is-macos`; other platforms keep their native titlebar
 * layout. */
export function markPlatformClass(
  root: { classList?: { add(name: string): void } } = document.documentElement,
  ua: string = navigator.userAgent,
): void {
  if (isMacUserAgent(ua)) {
    root.classList?.add("is-macos");
  }
}
