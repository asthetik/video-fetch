import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { isMacUserAgent, markPlatformClass } from "./platform.ts";

// macOS 26+ defers the native title bar recomposite after an NSWindow
// appearance change, so a theme switch left the native title bar stale until
// the next full content commit. macOS therefore runs with the overlay title
// bar (cc-switch's pattern): the webview paints the whole window, including
// the strip under the traffic lights, so light/dark switching is pure CSS.
// These pins keep the macOS window config, the html.is-macos rules and the
// drag region aligned.

const ROOT = join(import.meta.dirname, "..", "..");
const base = JSON.parse(
  readFileSync(join(ROOT, "src-tauri", "tauri.conf.json"), "utf8"),
);
const mac = JSON.parse(
  readFileSync(join(ROOT, "src-tauri", "tauri.macos.conf.json"), "utf8"),
);
const shellCss = readFileSync(
  join(ROOT, "src", "styles", "shell.css"),
  "utf8",
);
const sidebar = readFileSync(
  join(ROOT, "src", "components", "Sidebar.tsx"),
  "utf8",
);
const mainTsx = readFileSync(join(ROOT, "src", "main.tsx"), "utf8");

test("macOS window uses the overlay titlebar and mirrors the shared window fields", () => {
  const baseWin = base.app.windows[0];
  const macWin = mac.app.windows[0];
  assert.equal(mac.app.windows.length, 1, "the macos config replaces the whole windows array");
  assert.equal(macWin.titleBarStyle, "Overlay");
  assert.equal(macWin.hiddenTitle, true, "the window title text must not draw over the webview");
  assert.deepEqual(macWin.trafficLightPosition, { x: 18, y: 36 });
  assert.equal(macWin.label ?? "main", baseWin.label ?? "main", "the capability matches the main label");
  for (const key of ["title", "width", "height", "resizable", "visible"]) {
    assert.deepEqual(
      macWin[key],
      baseWin[key],
      `tauri.macos.conf.json drifts from tauri.conf.json on ${key}: a JSON merge patch replaces the windows array, so both must carry the same ${key}`,
    );
  }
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
  assert.match(mainTsx, /import \{ markPlatformClass \} from "\.\/lib\/platform";/);
  const callAt = mainTsx.indexOf("markPlatformClass();");
  assert.ok(callAt > 0, "main.tsx must call markPlatformClass()");
  assert.ok(
    callAt < mainTsx.indexOf("ReactDOM.createRoot"),
    "the class must land before React renders",
  );
});

test("overlay CSS clears the traffic lights and marks the drag region", () => {
  const row = /html\.is-macos \.logo-row \{([^}]*)\}/.exec(shellCss)?.[1] ?? "";
  assert.match(row, /padding-left:\s*84px;/, "the expanded brand row clears the traffic lights");
  assert.match(row, /-webkit-app-region:\s*drag;/);
  assert.match(
    shellCss,
    /html\.is-macos \.logo-row \.sidebar-toggle \{\s*-webkit-app-region:\s*no-drag;/,
    "the collapse button must stay clickable inside the drag region",
  );
  assert.match(shellCss, /\.sidebar-drag \{\s*display:\s*none;/);
  assert.match(
    shellCss,
    /html\.is-macos \.sidebar\.collapsed \{\s*padding-top:\s*46px;/,
    "the collapsed rail starts below the traffic lights",
  );
  assert.match(
    shellCss,
    /html\.is-macos \.sidebar\.collapsed \.sidebar-drag \{\s*display:\s*block;[\s\S]*?-webkit-app-region:\s*drag;/,
    "the collapsed rail keeps a drag strip under the traffic lights",
  );
  assert.match(sidebar, /<div className="sidebar-drag" aria-hidden="true" \/>/);
});
