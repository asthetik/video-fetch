/** macOS webviews (WKWebView) report "Macintosh" in the UA; Windows and Linux
 * do not. Same heuristic App.tsx and Sidebar.tsx use for the ⌘N label. */
export function isMacUserAgent(ua: string): boolean {
  return /Mac/i.test(ua);
}

/** Tag `<html>` as macOS before the first render. The overlay-titlebar CSS
 * (traffic-light clearance and the window drag region) is scoped to
 * `html.is-macos`; other platforms keep their native titlebar layout. */
export function markPlatformClass(
  root: { classList?: { add(name: string): void } } = document.documentElement,
  ua: string = navigator.userAgent,
): void {
  if (isMacUserAgent(ua)) {
    root.classList?.add("is-macos");
  }
}
