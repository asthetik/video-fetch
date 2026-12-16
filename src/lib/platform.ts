/** macOS desktop webviews (WKWebView) report "Macintosh" in the UA; Windows
 * and Linux do not. Sidebar.tsx uses this helper for the ⌘N label; App.tsx
 * keeps the same heuristic for its shortcut handler. Known false positive:
 * iPadOS "request desktop site" Safari also reports Macintosh, but this app
 * ships desktop targets only. */
export function isMacUserAgent(ua: string): boolean {
  return /Mac/i.test(ua);
}

/** Tag `<html>` as macOS before the first render. Called from main.tsx only
 * when the Tauri runtime bridge exists, so browser previews never paint the
 * overlay-only titlebar CSS (the 32px web title strip, its drag region and
 * the sidebar/main offsets). Other platforms keep their native titlebar
 * layout. */
export function markPlatformClass(
  root: { classList?: { add(name: string): void } } = document.documentElement,
  ua: string = navigator.userAgent,
): void {
  if (isMacUserAgent(ua)) {
    root.classList?.add("is-macos");
  }
}
