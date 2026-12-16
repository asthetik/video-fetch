import test from "node:test";
import assert from "node:assert/strict";
import { readdirSync, readFileSync } from "node:fs";
import { join } from "node:path";

// Design-token conformance for scheme C (DeepSeek Harness style): the radius
// scale (panel tier 28px), the CJK base line-height (1.6), the system UI font
// stack (MiSans removed), and .modal landing on the panel tier.
const read = (rel: string) => readFileSync(join(import.meta.dirname, "..", rel), "utf8");
const tokens = read("styles/tokens.css");
const pages = read("styles/pages.css");
const components = read("styles/components.css");
const base = read("styles/base.css");
const shell = read("styles/shell.css");

test("token sheet defines the panel radius tier and CJK line height", () => {
  assert.match(tokens, /--r-panel:\s*28px;/);
  assert.match(tokens, /--r-md:\s*12px;/);
  assert.match(tokens, /--r-xs:\s*4px;/);
  assert.match(tokens, /line-height:\s*1\.6;/);
});

test("empty-state copy uses the UI font", () => {
  const uses = pages.match(/var\(--font-display\)/g)?.length ?? 0;
  assert.equal(uses, 0, "the display font is gone; nothing may reference --font-display");
  // Counting absences proves nothing about presence: each empty-state rule
  // must actually carry the UI font.
  for (const sel of [".queue-empty", ".logs-viewer-empty", ".empty-state-title"]) {
    const block = pages.match(new RegExp(`^${sel.replace(".", "\\.")}\\s*\\{[^}]*\}`, "m"))?.[0] ?? "";
    assert.match(
      block,
      /font-family:\s*var\(--font-ui\);/,
      `${sel} must set the UI font`,
    );
  }
});

test("the modal dialog lands on the panel radius tier", () => {
  const modal = components.match(/^\.modal\s*\{[^}]*\}/m)?.[0] ?? "";
  assert.match(modal, /border-radius:\s*var\(--r-panel\);/);
});

test("the UI font stack is the system stack and MiSans is gone", () => {
  assert.doesNotMatch(tokens, /@font-face/, "no bundled UI webfont may remain");
  assert.doesNotMatch(tokens, /MiSans/, "MiSans was removed from the bundle");
  assert.match(tokens, /--font-ui:\s*-apple-system,\s*BlinkMacSystemFont/);
  assert.match(
    tokens,
    /"Microsoft YaHei",\s*"Noto Sans CJK SC",\s*"Source Han Sans SC",\s*"WenQuanYi Micro Hei"/,
    "Linux CJK fallbacks must follow the macOS/Windows CJK fonts now that MiSans is gone",
  );
  assert.doesNotMatch(tokens, /--font-human:/);
  for (const sheet of [pages, components, base, shell, tokens]) {
    assert.doesNotMatch(sheet, /var\(--font-display\)/);
    assert.doesNotMatch(sheet, /Smiley Sans/);
  }
});

test("stylesheets avoid color-mix while the macOS floor is 12.0", () => {
  // color-mix shipped in Safari 16.2; the declared minimumSystemVersion 12.0
  // WebKit cannot parse it and silently drops the whole declaration.
  for (const [name, sheet] of [
    ["tokens.css", tokens],
    ["pages.css", pages],
    ["components.css", components],
    ["shell.css", shell],
    ["base.css", base],
  ] as const) {
    assert.doesNotMatch(
      sheet,
      /color-mix\(/,
      `${name} must not use color-mix() (unsupported on macOS 12.0–12.4 WebKit)`,
    );
  }
});

test("window minimum size and narrow-width guards are pinned", () => {
  const root = join(import.meta.dirname, "..", "..");
  const baseConfig = JSON.parse(
    readFileSync(join(root, "src-tauri", "tauri.conf.json"), "utf8"),
  );
  const macConfig = JSON.parse(
    readFileSync(join(root, "src-tauri", "tauri.macos.conf.json"), "utf8"),
  );
  for (const [name, win] of [
    ["base", baseConfig.app.windows[0]],
    ["macos", macConfig.app.windows[0]],
  ] as const) {
    assert.equal(win.minWidth, 720, `${name} window must not shrink below the layout floor`);
    assert.equal(win.minHeight, 520, `${name} window must not shrink below the layout floor`);
  }
  const workspace = /^\.workspace \{([^}]*)\}/m.exec(shell)?.[1] ?? "";
  assert.match(workspace, /min-width:\s*0;/, "a long save-dir path must be allowed to shrink");
  assert.match(workspace, /max-width:\s*100%;/, "the chip must stay inside its row");
  const workspaceSpan = /^\.workspace > span \{([^}]*)\}/m.exec(shell)?.[1] ?? "";
  assert.match(workspaceSpan, /min-width:\s*0;/, "the label must ellipsize instead of overflowing");
  const logoRow = /^\.logo-row \{([^}]*)\}/m.exec(shell)?.[1] ?? "";
  assert.match(
    logoRow,
    /margin:\s*0 -8px;/,
    "the brand row must bleed over the inner padding so the macOS drag band spans the full sidebar width",
  );
  const railLogo = /^\.sidebar-inner\.rail \.logo-row \{([^}]*)\}/m.exec(shell)?.[1] ?? "";
  assert.match(railLogo, /margin:\s*0 -10px;/, "the rail brand row must bleed over its padding too");
  const mainTsx = read("main.tsx");
  assert.match(
    mainTsx,
    /import "@fontsource\/jetbrains-mono\/600\.css";/,
    "data-font rules request weight 600; the face must be bundled instead of synthesized",
  );
});

test("both palettes define the core semantic tokens", () => {
  const root = tokens.split('html[data-theme="dark"]')[0] ?? "";
  const dark = tokens.split('html[data-theme="dark"]')[1] ?? "";
  for (const [label, sheet, values] of [
    [
      "light",
      root,
      [
        /--bg-base:\s*#ffffff;/,
        /--ink:\s*#0f1115;/,
        /--blue:\s*#4176e6;/,
        /--surface:\s*#ffffff;/,
        /--r-panel:\s*28px;/,
      ],
    ],
    [
      "dark",
      dark,
      [
        /--bg-base:\s*#151517;/,
        /--ink:\s*#f9fafb;/,
        /--blue:\s*#7aaaff;/,
        /--surface:\s*#2c2c2e;/,
        /--modal-bg:\s*#2c2c2e;/,
        /--btn-primary-bg:\s*#f9fafb;/,
      ],
    ],
  ] as const) {
    for (const pattern of values) {
      assert.match(sheet, pattern, `${label} palette is missing ${pattern}`);
    }
  }
});

test("the theme switch suppresses transitions while swapping", () => {
  assert.match(
    base,
    /\.theme-switching \*,\s*\.theme-switching \*::before,\s*\.theme-switching \*::after\s*\{[^}]*transition:\s*none !important;/,
  );
});

test("no MiSans or --font-human references remain in app sources", () => {
  const srcRoot = join(import.meta.dirname, "..");
  const entries = readdirSync(srcRoot, { recursive: true, withFileTypes: true });
  const files = entries
    .filter(
      (entry) =>
        entry.isFile() &&
        /\.(ts|tsx|css|html)$/.test(entry.name) &&
        !entry.name.endsWith(".test.ts"),
    )
    .map((entry) => join(entry.parentPath, entry.name));
  for (const file of files) {
    const content = readFileSync(file, "utf8");
    assert.doesNotMatch(content, /MiSans|--font-human/, `${file} still references the removed font`);
  }
});
