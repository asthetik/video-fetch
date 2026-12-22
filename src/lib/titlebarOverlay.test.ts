import test from "node:test";
import assert from "node:assert/strict";
import { readdirSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { isMacUserAgent, markPlatformClass } from "./platform.ts";

// macOS 26+ defers the native title bar recomposite after an NSWindow
// appearance change, so a theme switch left the native title bar stale until
// the next full content commit. macOS therefore runs with the overlay title
// bar and a real 32px strip element at the top holding the native traffic
// lights — deepseek-harness's topStrip pattern, spanning the window instead
// of the sidebar column so the collapsed rail never slides under the lights
// and the strip stays pure CSS on every theme switch. These pins keep the
// macOS window config, the html.is-macos rules and the drag region aligned.

const ROOT = join(import.meta.dirname, "..", "..");
const base = JSON.parse(
  readFileSync(join(ROOT, "src-tauri", "tauri.conf.json"), "utf8"),
);
const mac = JSON.parse(
  readFileSync(join(ROOT, "src-tauri", "tauri.macos.conf.json"), "utf8"),
);
// Comments stripped so a commented-out duplicate (CSS or JSX) can never
// satisfy a source pin.
const stripComments = (source: string): string =>
  source
    .replace(/\/\*[\s\S]*?\*\//g, "")
    .replace(/(^|\s)\/\/.*$/gm, "$1");
const shellCss = stripComments(
  readFileSync(join(ROOT, "src", "styles", "shell.css"), "utf8"),
);
const sidebar = stripComments(
  readFileSync(join(ROOT, "src", "components", "Sidebar.tsx"), "utf8"),
);
const mainTsx = stripComments(
  readFileSync(join(ROOT, "src", "main.tsx"), "utf8"),
);
const appTsx = stripComments(
  readFileSync(join(ROOT, "src", "App.tsx"), "utf8"),
);

test("macOS window uses the overlay titlebar and mirrors every shared window field", () => {
  const baseWin: Record<string, unknown> = {
    label: "main",
    ...base.app.windows[0],
  };
  const macWin: Record<string, unknown> = {
    label: "main",
    ...mac.app.windows[0],
  };
  assert.equal(mac.app.windows.length, 1, "the macos config replaces the whole windows array");
  assert.equal(macWin.titleBarStyle, "Overlay");
  assert.equal(macWin.hiddenTitle, true, "the window title text must not draw over the webview");
  assert.deepEqual(
    macWin.trafficLightPosition,
    { x: 10, y: 18 },
    "the macOS traffic-light position: a 10px left inset centers the 60px trio (14px buttons at a 23px pitch) in the 80px collapsed rail and centers it in the 32px strip",
  );
  assert.equal(macWin.label, baseWin.label, "the capability matches the main label");
  const macOnly = ["titleBarStyle", "hiddenTitle", "trafficLightPosition"];
  assert.deepEqual(
    Object.keys(macWin).sort(),
    [...new Set([...Object.keys(baseWin), ...macOnly])].sort(),
    "the macOS window must declare the base fields plus exactly its titlebar keys",
  );
  for (const key of macOnly) {
    delete macWin[key];
  }
  assert.deepEqual(
    macWin,
    baseWin,
    "a JSON merge patch replaces the windows array wholesale: tauri.macos.conf.json must mirror every tauri.conf.json window field (a new base field would otherwise silently vanish on macOS)",
  );
  assert.equal(baseWin.titleBarStyle, undefined, "the native titlebar stays on Windows and Linux");
});

test("the platform class is only added for macOS webviews", () => {
  const added: string[] = [];
  const root = { classList: { add: (name: string) => void added.push(name) } };
  markPlatformClass(
    root,
    "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15",
  );
  assert.deepEqual(added, ["is-macos"]);
  markPlatformClass(root, "Mozilla/5.0 (Windows NT 10.0; Win64; x64) Edg/130");
  markPlatformClass(root, "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36");
  assert.deepEqual(added, ["is-macos"], "Windows and Linux keep the native titlebar layout");
  markPlatformClass({}, "Macintosh");
  assert.equal(isMacUserAgent("Mozilla/5.0 (X11; Linux x86_64)"), false);
});

test("main.tsx marks the platform before the first render", () => {
  assert.match(
    mainTsx,
    /import \{[^}]*\bmarkPlatformClass\b[^}]*\} from "\.\/lib\/platform";/,
  );
  assert.match(
    mainTsx,
    /if \("__TAURI_INTERNALS__" in window\) \{\s*markPlatformClass\(\);\s*\}/,
    "browser previews must not paint the overlay-only titlebar chrome",
  );
  const callAt = mainTsx.indexOf("markPlatformClass();");
  assert.ok(callAt > 0, "main.tsx must call markPlatformClass()");
  assert.ok(
    callAt < mainTsx.indexOf("ReactDOM.createRoot"),
    "the class must land before React renders",
  );
});

test("is-macos is added only through platform.ts", () => {
  const platform = stripComments(
    readFileSync(join(ROOT, "src", "lib", "platform.ts"), "utf8"),
  );
  assert.match(platform, /classList\?\.add\("is-macos"\)/);
  const sources: Array<[string, string]> = [];
  for (const rel of readdirSync(join(ROOT, "src"), { recursive: true })
    .map(String)
    .filter(
      (file) =>
        /\.(ts|tsx)$/.test(file) &&
        !file.endsWith(".test.ts") &&
        file !== join("lib", "platform.ts"),
    )) {
    sources.push([
      rel,
      stripComments(readFileSync(join(ROOT, "src", rel), "utf8")),
    ]);
  }
  sources.push([
    "index.html",
    stripComments(readFileSync(join(ROOT, "index.html"), "utf8")),
  ]);
  for (const [name, src] of sources) {
    assert.doesNotMatch(src, /is-macos/, `${name} must not add the platform class itself`);
  }
});

test("overlay layout: a 32px real title strip holds the lights and Tauri drag regions cover strip and brand row", () => {
  assert.doesNotMatch(
    shellCss,
    /\.app::before/,
    "the strip must be a real DOM element so Tauri's drag script and the theme CSS can hit it, not an ::before pseudo-element",
  );
  const app = /^html\.is-macos \.app \{([^}]*)\}/m.exec(shellCss)?.[1] ?? "";
  assert.match(app, /padding-top:\s*32px;/, "sidebar and main start below the strip");
  assert.match(app, /box-sizing:\s*border-box;/);
  const hidden = /^\.titlebar-strip \{([^}]*)\}/m.exec(shellCss)?.[1] ?? "";
  assert.match(
    hidden,
    /display:\s*none;/,
    "Windows and Linux keep the native titlebar and hide the strip",
  );
  const strip = /^html\.is-macos \.titlebar-strip \{([^}]*)\}/m.exec(shellCss)?.[1] ?? "";
  assert.match(strip, /display:\s*block;/);
  assert.match(strip, /position:\s*absolute;/);
  assert.match(strip, /top:\s*0;/);
  assert.match(strip, /left:\s*0;/);
  assert.match(strip, /right:\s*0;/);
  assert.match(strip, /height:\s*32px;/);
  assert.match(strip, /z-index:\s*30;/);
  assert.match(
    strip,
    /background-color:\s*var\(--bg-base\);/,
    "the strip's main-column band keeps the base ground, not the sidebar tint",
  );
  const plate =
    /^html\.is-macos \.titlebar-strip::before \{([^}]*)\}/m.exec(shellCss)?.[1] ?? "";
  assert.ok(plate, "the strip needs its sidebar-width plate under the drag layer");
  assert.match(plate, /content:\s*"";/);
  assert.match(plate, /left:\s*0;/);
  assert.match(plate, /width:\s*var\(--sidebar-w\);/);
  assert.match(plate, /background-color:\s*var\(--sidebar-fill\);/);
  assert.match(
    plate,
    /box-sizing:\s*border-box;/,
    "the hairline stays inside the sidebar box so it lines up with the sidebar's own border below the strip",
  );
  assert.match(
    plate,
    /border-right:\s*0\.5px solid var\(--border-l3\);/,
    "the sidebar's right hairline continues through the strip above it",
  );
  assert.match(
    plate,
    /rgb\(122 155 240 \/ 0\.1\)/,
    "the light plate matches the light sidebar top wash",
  );
  assert.match(
    plate,
    /transition:\s*var\(--sidebar-motion\);/,
    "the plate shares the sidebar's width transition so the seam stays aligned during collapse",
  );
  assert.match(plate, /pointer-events:\s*none;/);
  const collapsedPlate =
    /^html\.is-macos \.titlebar-strip\.collapsed::before \{([^}]*)\}/m.exec(
      shellCss,
    )?.[1] ?? "";
  assert.match(
    collapsedPlate,
    /width:\s*var\(--sidebar-rail-w\);/,
    "the plate tracks the collapsed rail width so the sidebar wash never shows a seam",
  );
  assert.doesNotMatch(
    shellCss,
    /-webkit-app-region/,
    "WKWebView ignores -webkit-app-region; window dragging uses Tauri's data-tauri-drag-region script",
  );
  assert.doesNotMatch(
    strip,
    /border(?:-top|-bottom)?\s*:/,
    "the strip has no full-width hairline cutting across the sidebar wash",
  );
  const mainMac =
    /^html\.is-macos \.app > \.main \{([^}]*)\}/m.exec(shellCss)?.[1] ?? "";
  assert.match(
    mainMac,
    /border-top:\s*0\.5px solid var\(--border-l3\);/,
    "the titlebar hairline spans only the main column",
  );
  const darkPlate =
    /^html\[data-theme="dark"\]\.is-macos \.titlebar-strip::before \{([^}]*)\}/m.exec(
      shellCss,
    )?.[1] ?? "";
  assert.match(
    darkPlate,
    /rgb\(255 255 255 \/ 0\.04\)/,
    "the dark plate mirrors the dark sidebar's white top sheen",
  );
  assert.match(
    darkPlate,
    /rgb\(122 155 240 \/ 0\.1\)/,
    "the dark plate matches the dark sidebar wash",
  );
  assert.match(
    shellCss,
    /html\.is-macos \.sidebar,\s*html\.is-macos \.main \{\s*height:\s*100%;/,
    "sidebar and main fill the space below the strip",
  );
  assert.doesNotMatch(
    shellCss,
    /^html\.is-macos \.logo-row \{/m,
    "the brand row no longer needs macOS-only CSS drag overrides",
  );
  assert.doesNotMatch(
    shellCss,
    /\.sidebar-drag\b|^html\.is-macos \.sidebar\.collapsed \{\s*padding-top/m,
    "the collapsed rail no longer reserves space for the lights; the strip owns them",
  );
  assert.doesNotMatch(sidebar, /sidebar-drag/);
  assert.match(
    sidebar,
    /import \{ isMacUserAgent \} from "\.\.\/lib\/platform";/,
    "Sidebar.tsx must share the platform heuristic",
  );
  assert.match(
    sidebar,
    /<div\s+className="logo-row"\s+data-tauri-drag-region=\{IS_MAC \? "deep" : undefined\}\s*>/,
    "macOS marks the brand row deep so non-button clicks drag while buttons stay clickable; other platforms get no drag attribute",
  );
  const appTag = /<div\b[^>]*\bclassName="app"[^>]*>/.exec(appTsx);
  assert.ok(appTag, "App.tsx renders a .app root");
  const appChildren = appTsx.slice(appTag.index + appTag[0].length).trimStart();
  assert.match(
    appChildren,
    /^<div\s+className=\{sidebarCollapsed \? "titlebar-strip collapsed" : "titlebar-strip"\}\s+aria-hidden="true"\s+data-tauri-drag-region="true"\s+\/>\s*<Sidebar\s+page=\{page\}/,
    "App.tsx renders the decorative strip as the first .app child, directly above Sidebar, as a Tauri drag region, and marks it collapsed with the rail",
  );
});

test("macOS collapsed rail holds the traffic lights and centers the rail controls", () => {
  const macApp = /^html\.is-macos \.app \{([^}]*)\}/m.exec(shellCss)?.[1] ?? "";
  const railWidth = Number(/--sidebar-rail-w:\s*(\d+)px;/.exec(macApp)?.[1]);
  assert.equal(railWidth, 80, "the macOS rail override sets the collapsed width");
  const pos = mac.app.windows[0].trafficLightPosition as { x: number; y: number };
  // tao keeps the buttons' native geometry: on macOS 27 screenshots the three
  // 14px buttons sit at a 23px center pitch, so the trio spans 2*23 + 14 = 60px
  // and the zoom button reaches x + 2*23 + 14. Older macOS (20px pitch, 12px
  // buttons) spans 52px. Re-measure and update the rail width, the inset, and
  // these numbers together if a future macOS changes the button metrics.
  const buttonPitch = 23;
  const buttonSize = 14;
  const zoomRight = pos.x + 2 * buttonPitch + buttonSize;
  assert.equal(
    pos.x,
    railWidth - zoomRight,
    "the traffic-light trio sits centered in the collapsed rail with equal left and right insets",
  );
  assert.ok(
    railWidth >= zoomRight + 2,
    `the collapsed plate must clear the zoom button (${zoomRight}px) by at least 2px so the hairline never touches it`,
  );
  assert.match(
    /^html\.is-macos \.titlebar-strip\.collapsed::before \{([^}]*)\}/m.exec(shellCss)?.[1] ?? "",
    /width:\s*var\(--sidebar-rail-w\);/,
    "the titlebar plate tracks the widened macOS rail",
  );
  const rail = /^\.sidebar-inner\.rail \{([^}]*)\}/m.exec(shellCss)?.[1] ?? "";
  assert.match(
    rail,
    /align-items:\s*center;/,
    "rail controls stay centered in the wider macOS rail",
  );
  const railLogo = /^\.sidebar-inner\.rail \.logo-row \{([^}]*)\}/m.exec(shellCss)?.[1] ?? "";
  assert.match(
    railLogo,
    /align-self:\s*stretch;/,
    "the brand row keeps spanning the full rail so the drag band still covers the widened sidebar",
  );
  for (const [selector, pattern] of [
    [".new-task-row", /^\.sidebar-inner\.rail \.new-task-row \{([^}]*)\}/m],
    [".nav", /^\.sidebar-inner\.rail \.nav \{([^}]*)\}/m],
    [".foot-area", /^\.sidebar-inner\.rail \.foot-area \{([^}]*)\}/m],
  ] as const) {
    const block = pattern.exec(shellCss)?.[1] ?? "";
    assert.match(
      block,
      /width:\s*36px;/,
      `${selector} stays the 36px control column centered in the wider rail`,
    );
  }
});

test("native fullscreen drops the macOS title strip, its offsets and the main hairline", () => {
  const app =
    /^html\.is-macos\.is-fullscreen \.app \{([^}]*)\}/m.exec(shellCss)?.[1] ?? "";
  assert.match(app, /padding-top:\s*0;/, "fullscreen reclaims the 32px top band");
  assert.doesNotMatch(
    app,
    /--sidebar-rail-w\s*:/,
    "fullscreen keeps the macOS 80px rail so entering or leaving fullscreen never shifts the collapsed sidebar",
  );
  assert.doesNotMatch(
    shellCss,
    /is-fullscreen[^{]*\{[^}]*--sidebar-rail-w\s*:/,
    "no fullscreen rule overrides the macOS rail width",
  );
  const strip =
    /^html\.is-macos\.is-fullscreen \.titlebar-strip \{([^}]*)\}/m.exec(shellCss)?.[1] ?? "";
  assert.match(strip, /display:\s*none;/, "open fullscreen hides the empty strip");
  const main =
    /^html\.is-macos\.is-fullscreen \.app > \.main \{([^}]*)\}/m.exec(shellCss)?.[1] ?? "";
  assert.match(
    main,
    /border-top:\s*0;/,
    "the strip's framing hairline disappears with the strip in fullscreen",
  );
});

test("main.tsx starts the fullscreen watcher only on macOS Tauri windows", () => {
  assert.match(mainTsx, /import \{ watchFullscreen \} from "\.\/lib\/fullscreen";/);
  const watcher =
    /async function watchOverlayFullscreen\(\): Promise<void> \{([\s\S]*?)\n\}/.exec(
      mainTsx,
    )?.[1] ?? "";
  assert.ok(watcher, "main.tsx must keep watchOverlayFullscreen");
  assert.match(watcher, /"__TAURI_INTERNALS__" in window/);
  assert.match(watcher, /!isMacUserAgent\(navigator\.userAgent\)/);
  assert.match(
    watcher,
    /isFullscreen: \(\) => getCurrentWindow\(\)\.isFullscreen\(\)/,
    "isFullscreen must stay a direct getCurrentWindow call so the capability scan sees it",
  );
  assert.match(
    watcher,
    /onResized: \(handler\) => getCurrentWindow\(\)\.onResized\(handler\)/,
  );
  assert.ok(
    mainTsx.indexOf("watchOverlayFullscreen();") > 0,
    "the watcher must be started at module load",
  );
});
