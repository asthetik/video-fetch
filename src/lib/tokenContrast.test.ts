import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join } from "node:path";

// Guards the scheme C palette (light and dark) against small-text ink pairs
// that fall below WCAG AA, and pins the consumer rules to the semantic tokens
// they must use. Values are read from tokens.css, so drift fails loudly.
// Text pairs are checked at 4.5:1 and icon/dot pairs at 3:1 on the actual
// backdrops they use.

const TOKENS_CSS = join(import.meta.dirname, "..", "styles", "tokens.css");

function cssBlock(source: string, selector: string): string {
  // Comments are dropped first: they sit between rules, carry commas, and
  // name selectors in prose, any of which would otherwise land in the slice
  // that gets read as the next rule's selector list.
  const css = source.replace(/\/\*[\s\S]*?\*\//g, "");
  // The selector has to be a whole member of a top-level rule's selector
  // list. A substring search finds `.about-card-hint` inside a longer name,
  // and taking the first hit can hand back a dark-theme override instead of
  // the base rule the assertions are about.
  let depth = 0;
  let ruleStart = 0;
  for (let i = 0; i < css.length; i++) {
    const ch = css[i];
    if (ch === "{") {
      const wanted =
        depth === 0 &&
        css
          .slice(ruleStart, i)
          .split(",")
          .some((part) => part.trim() === selector);
      depth++;
      if (!wanted) continue;
      let end = i + 1;
      let inner = 1;
      while (end < css.length && inner > 0) {
        if (css[end] === "{") inner++;
        else if (css[end] === "}") inner--;
        end++;
      }
      assert.equal(inner, 0, `unterminated ${selector} block`);
      return css.slice(i + 1, end - 1);
    }
    if (ch === "}") {
      depth--;
      if (depth === 0) ruleStart = i + 1;
    }
  }
  throw new Error(`no top-level ${selector} rule in the stylesheet`);
}

function readTokens(block: string): Map<string, string> {
  const tokens = new Map<string, string>();
  for (const match of block.matchAll(/--([a-z0-9-]+)\s*:\s*([^;]+);/g)) {
    tokens.set(`--${match[1]}`, match[2].trim());
  }
  return tokens;
}

const css = readFileSync(TOKENS_CSS, "utf8");
const light = readTokens(cssBlock(css, ":root"));
const dark = new Map([...light, ...readTokens(cssBlock(css, 'html[data-theme="dark"]'))]);

function rgba(value: string): [number, number, number, number] {
  const hex = /^#([0-9a-f]{6})$/i.exec(value);
  if (hex) {
    const n = parseInt(hex[1], 16);
    return [(n >> 16) & 255, (n >> 8) & 255, n & 255, 1];
  }
  const fn = /rgba?\(\s*(\d+)\s*,\s*(\d+)\s*,\s*(\d+)\s*(?:,\s*([\d.]+))?\)/.exec(value);
  assert.ok(fn, `unsupported colour value: ${value}`);
  return [Number(fn[1]), Number(fn[2]), Number(fn[3]), fn[4] === undefined ? 1 : Number(fn[4])];
}

function token(name: string, theme: Map<string, string>): string {
  const value = theme.get(name);
  assert.ok(value, `token ${name} is not defined in both themes`);
  return value;
}

/** Token reference (following alias var() chains), or a literal colour. */
function resolve(spec: string, theme: Map<string, string>): string {
  let value = spec;
  const seen = new Set<string>();
  while (value.startsWith("--")) {
    assert.ok(!seen.has(value), `token alias cycle at ${value}`);
    seen.add(value);
    const next = token(value, theme);
    const ref = /^var\((--[a-z0-9-]+)\)$/.exec(next.trim());
    if (ref === null) return next;
    value = ref[1];
  }
  return value;
}

function over(top: string, bottom: string, alphaOverride?: number): string {
  const [tr, tg, tb, ownAlpha] = rgba(top);
  const [br, bg, bb] = rgba(bottom);
  const ta = alphaOverride ?? ownAlpha;
  const mix = (t: number, b: number) => Math.round(t * ta + b * (1 - ta));
  return `#${[mix(tr, br), mix(tg, bg), mix(tb, bb)]
    .map((c) => c.toString(16).padStart(2, "0"))
    .join("")}`;
}

function luminance(colour: string): number {
  const channel = (c: number) => {
    const s = c / 255;
    return s <= 0.04045 ? s / 12.92 : ((s + 0.055) / 1.055) ** 2.4;
  };
  const [r, g, b] = rgba(colour);
  return 0.2126 * channel(r) + 0.7152 * channel(g) + 0.0722 * channel(b);
}

function ratio(a: string, b: string): number {
  const [hi, lo] = [luminance(a), luminance(b)].sort((x, y) => y - x);
  return (hi + 0.05) / (lo + 0.05);
}

// [label, foreground, background, minimum ratio]. A background of the form
// "tint|surface" is that tint composited over the surface, which is the worst
// case a chip label can land on.
const TEXT_MIN = 4.5;
const INDICATOR_MIN = 3;

const CHECKS: Array<[string, string, string, number]> = [
  // Text ink on the surfaces it can land on.
  ["ink on surface", "--ink", "--surface", TEXT_MIN],
  ["ink on bg-base", "--ink", "--bg-base", TEXT_MIN],
  ["ink-2 on surface", "--ink-2", "--surface", TEXT_MIN],
  ["ink-2 on bg-base", "--ink-2", "--bg-base", TEXT_MIN],
  ["placeholder on surface-2", "--placeholder", "--surface-2", TEXT_MIN],
  ["ink-2 on surface-2", "--ink-2", "--surface-2", TEXT_MIN],
  ["ink on surface-3", "--ink", "--surface-3", TEXT_MIN],
  ["ink-2 on surface-3", "--ink-2", "--surface-3", TEXT_MIN],
  ["ink on modal-bg", "--ink", "--modal-bg", TEXT_MIN],
  ["ink-2 on modal-bg", "--ink-2", "--modal-bg", TEXT_MIN],
  ["warn-ink on surface-3", "--warn-ink", "--surface-3", TEXT_MIN],
  ["warn-ink on modal-bg", "--warn-ink", "--modal-bg", TEXT_MIN],
  ["ink on neutral-60", "--ink", "--neutral-60", TEXT_MIN],
  ["ink on neutral-100", "--ink", "--neutral-100", TEXT_MIN],
  ["ink-2 on neutral-60", "--ink-2", "--neutral-60", TEXT_MIN],
  ["ink on hover/modal-bg", "--ink", "--hover|--modal-bg", TEXT_MIN],
  ["ink-2 on hover/modal-bg", "--ink-2", "--hover|--modal-bg", TEXT_MIN],
  ["ink-2 on hover/surface", "--ink-2", "--hover|--surface", TEXT_MIN],
  ["ink on hover/surface", "--ink", "--hover|--surface", TEXT_MIN],
  ["ink on hover/surface-2", "--ink", "--hover|--surface-2", TEXT_MIN],
  ["ink on sidebar-fill", "--ink", "--sidebar-fill", TEXT_MIN],
  ["ink-2 on sidebar-fill", "--ink-2", "--sidebar-fill", TEXT_MIN],
  ["ink on hover/sidebar-fill", "--ink", "--hover|--sidebar-fill", TEXT_MIN],
  ["blue-ink on surface", "--blue-ink", "--surface", TEXT_MIN],
  ["blue-ink on hover/modal-bg", "--blue-ink", "--hover|--modal-bg", TEXT_MIN],
  // Status ink on its own soft tint composited over the surface.
  ["blue-ink on blue-soft/surface", "--blue-ink", "--blue-soft|--surface", TEXT_MIN],
  ["warn-ink on warn-soft/surface", "--warn-ink", "--warn-soft|--surface", TEXT_MIN],
  ["danger-ink on danger-soft/surface", "--danger-ink", "--danger-soft|--surface", TEXT_MIN],
  ["success-ink on success-soft/surface", "--success-ink", "--success-soft|--surface", TEXT_MIN],
  ["hires-ink on hires-soft/surface", "--hires-ink", "--hires-soft|--surface", TEXT_MIN],
  ["success-ink on surface", "--success-ink", "--surface", TEXT_MIN],
  ["warn-ink on surface", "--warn-ink", "--surface", TEXT_MIN],
  ["success-ink on surface-2", "--success-ink", "--surface-2", TEXT_MIN],
  ["warn-ink on surface-2", "--warn-ink", "--surface-2", TEXT_MIN],
  ["danger-ink on surface", "--danger-ink", "--surface", TEXT_MIN],
  ["danger-ink on surface-2", "--danger-ink", "--surface-2", TEXT_MIN],
  ["warn-msg on surface", "--warn-msg", "--surface", TEXT_MIN],
  ["danger-msg on surface", "--danger-msg", "--surface", TEXT_MIN],
  ["warn-ink on warn-soft/surface-2", "--warn-ink", "--warn-soft|--surface-2", TEXT_MIN],
  ["danger-ink on danger-soft/surface-2", "--danger-ink", "--danger-soft|--surface-2", TEXT_MIN],
  ["success-ink on bg-base", "--success-ink", "--bg-base", TEXT_MIN],
  ["warn-ink on bg-base", "--warn-ink", "--bg-base", TEXT_MIN],
  ["btn primary label on primary fill", "--btn-primary-fg", "--btn-primary-bg", TEXT_MIN],
  ["btn primary label on primary hover", "--btn-primary-fg", "--btn-primary-hover", TEXT_MIN],
  ["danger hover label on danger-ink", "--btn-primary-fg", "--danger-ink", TEXT_MIN],
  ["toast ink on toast bg", "--toast-ink", "--toast-bg", TEXT_MIN],
  // Non-text indicators (3:1 floor).
  ["check-mark on ink fill", "--check-mark", "--ink", INDICATOR_MIN],
  ["switch on thumb on primary fill", "--btn-primary-fg", "--btn-primary-bg", INDICATOR_MIN],
  ["danger icon on surface", "--danger", "--surface", INDICATOR_MIN],
  ["ink-3 icon on surface", "--ink-3", "--surface", INDICATOR_MIN],
  ["ink-3 auth dot on surface", "--ink-3", "--surface", INDICATOR_MIN],
  ["ink-3 auth dot on surface-2", "--ink-3", "--surface-2", INDICATOR_MIN],
  // Custom part checkbox boundary (pages.css .check) must clear the 3:1
  // non-text floor on its fill and on the hovered row tint.
  ["ink-3 checkbox border on surface-2", "--ink-3", "--surface-2", INDICATOR_MIN],
  ["ink-3 checkbox border on hover/surface-2", "--ink-3", "--hover|--surface-2", INDICATOR_MIN],
  // Selected segment label sits on the selected fill, not on the track.
  ["ink-2 on seg-track", "--ink-2", "--seg-track", TEXT_MIN],
  ["seg-active ink on seg-active", "--seg-active-ink", "--seg-active", TEXT_MIN],
];

/**
 * "surface" -> that token's colour; "tint|surface" -> the tint composited over
 * the surface, i.e. the worst backdrop a chip label can land on.
 */
function background(spec: string, theme: Map<string, string>): string {
  const [baseSpec, surfaceSpec] = spec.split("|");
  const top = resolve(baseSpec, theme);
  if (!surfaceSpec) return top;
  return over(top, token(surfaceSpec, theme));
}

for (const [themeName, theme] of [
  ["light", light],
  ["dark", dark],
] as const) {
  for (const [label, fgSpec, bgSpec, min] of CHECKS) {
    test(`${themeName}: ${label} clears ${min}:1`, () => {
      const fg = resolve(fgSpec, theme);
      const bg = background(bgSpec, theme);
      const value = ratio(fg, bg);
      assert.ok(
        value >= min,
        `${themeName}: ${label} is ${value.toFixed(2)}:1 (needs ${min}:1) — ${fg} on ${bg}`,
      );
    });
  }
}

test("the dark block defines every themed colour token explicitly", () => {
  const rawDark = readTokens(cssBlock(css, 'html[data-theme="dark"]'));
  const themed = [
    "--bg-base", "--sidebar-fill", "--neutral-60", "--neutral-75", "--neutral-100",
    "--hover", "--active", "--border-l1", "--border-l2", "--border-l3", "--border-l4",
    "--ink", "--ink-2", "--ink-3", "--ink-caption", "--placeholder", "--success", "--warn", "--danger",
    "--blue", "--blue-soft", "--blue-ink", "--surface", "--surface-2", "--surface-3",
    "--modal-bg", "--glass-fill", "--glass-hover", "--check-mark", "--seg-track", "--seg-active",
    "--seg-active-ink", "--toast-bg", "--toast-ink",
    "--switch-off", "--switch-thumb", "--surface-tint", "--surface-2-hover",
    "--sk-bg", "--scroll-thumb", "--scroll-thumb-hover", "--mask", "--btn-primary-bg", "--btn-primary-fg", "--btn-primary-hover",
    "--danger-ink", "--danger-soft", "--danger-hover", "--danger-msg",
    "--warn-soft", "--warn-ink", "--warn-msg", "--success-soft", "--success-ink", "--hires-soft", "--hires-ink",
    "--thumb-rose", "--thumb-coral", "--thumb-green", "--thumb-amber",
    "--thumb-empty-from", "--thumb-empty-to",
    "--elev-soft", "--elev-panel", "--elev-prominent", "--focus-ring-shadow", "--sticky-shadow",
  ];
  for (const name of themed) {
    assert.ok(rawDark.has(name), `${name} is missing from the dark theme block`);
  }
});

// The ratio checks above guard the palette in isolation; these guard the
// migration itself. If a consumer rule gets reverted to a mid-tone (the exact
// defect class this file exists for), the declarations below stop matching
// and the suite fails loudly.
const PAGES_CSS = join(import.meta.dirname, "..", "styles", "pages.css");
const COMPONENTS_CSS = join(import.meta.dirname, "..", "styles", "components.css");
const SHELL_CSS = join(import.meta.dirname, "..", "styles", "shell.css");
const pagesCss = readFileSync(PAGES_CSS, "utf8");
const componentsCss = readFileSync(COMPONENTS_CSS, "utf8");
const shellCss = readFileSync(SHELL_CSS, "utf8");

/** [file css, selector, required declaration snippets]. */
const CONSUMER_RULES: Array<[string, string, string[]]> = [
  [pagesCss, ".settings-hint.warn", ["color: var(--warn-ink)"]],
  [pagesCss, ".log-badge-info", ["background: var(--neutral-60)", "color: var(--ink-2)"]],
  [pagesCss, ".log-badge-warn", ["background: var(--warn-soft)", "color: var(--warn-ink)"]],
  [pagesCss, ".log-badge-error", ["background: var(--danger-soft)", "color: var(--danger-ink)"]],
  [pagesCss, ".log-badge-debug", ["background: var(--neutral-60)", "color: var(--ink-2)"]],
  [pagesCss, ".log-line.warn .log-msg", ["color: var(--warn-msg)"]],
  [pagesCss, ".log-line.error .log-msg", ["color: var(--danger-msg)"]],
  [pagesCss, ".tag.hires", ["background: var(--hires-soft)", "color: var(--hires-ink)"]],
  [pagesCss, ".tag.fmt", ["background: var(--hover)", "color: var(--ink-2)"]],
  [componentsCss, ".url-hint.error", ["color: var(--danger-ink)"]],
  [componentsCss, ".auth-hint", ["color: var(--danger-ink)"]],
  [componentsCss, ".auth-label.ok", ["color: var(--success-ink)"]],
  [componentsCss, ".auth-label.warn", ["color: var(--warn-ink)"]],
  [componentsCss, ".auth-label.error", ["color: var(--danger-ink)"]],
  // Loading is its own chip state, not the logged-out "muted": the chip
  // trades the filled dot for a hollow dashed ring plus a dashed border.
  // The logged-out dot sits on the chip's own surface fill (ink-3 clears 3:1).
  [shellCss, ".auth-chip", ["background: var(--surface)", "color: var(--ink-2)"]],
  [shellCss, ".auth-chip:hover:not(:disabled)", ["background: var(--surface-3)", "color: var(--ink)"]],
  [shellCss, ".auth-chip-dot", ["background: var(--ink-3)"]],
  [shellCss, ".auth-chip.loading", ["border: 1px dashed var(--ink-3)"]],
  [shellCss, ".auth-chip.loading .auth-chip-dot", ["background: transparent", "border: 1px dashed var(--ink-3)"]],
  // The ring's CHECKS row above is only honest while the disabled fade is off.
  [shellCss, ".auth-chip.loading:disabled", ["opacity: 1"]],
  [shellCss, ".auth-chip.error", ["color: var(--danger-ink)"]],
  [shellCss, ".auth-chip.error .auth-chip-dot", ["background: var(--danger)"]],
  [shellCss, ".auth-chip.logged_in", ["color: var(--success-ink)"]],
  [shellCss, ".auth-chip.logged_in .auth-chip-dot", ["background: var(--success-ink)"]],
  [shellCss, ".auth-chip.possibly_expired", ["color: var(--warn-ink)"]],
  [shellCss, ".auth-chip.possibly_expired .auth-chip-dot", ["background: var(--warn-ink)"]],
  [shellCss, ".nav-item", ["color: var(--ink)"]],
  [shellCss, ".nav-item:hover", ["background: var(--hover)"]],
  [shellCss, ".nav-item.active", ["background: var(--hover)"]],
  [pagesCss, ".q-chip", ["background: var(--hover)", "color: var(--ink-2)"]],
  [pagesCss, ".q-chip.running", ["background: var(--blue-soft)", "color: var(--blue-ink)"]],
  [pagesCss, ".q-chip.done", ["background: var(--success-soft)", "color: var(--success-ink)"]],
  [pagesCss, ".q-chip.failed", ["background: var(--danger-soft)", "color: var(--danger-ink)"]],
  [pagesCss, ".q-chip.paused", ["background: var(--warn-soft)", "color: var(--warn-ink)"]],
  [pagesCss, ".h-status.done", ["background: var(--success-soft)", "color: var(--success-ink)"]],
  [pagesCss, ".h-status.failed", ["background: var(--danger-soft)", "color: var(--danger-ink)"]],
  [pagesCss, ".h-status.active", ["background: var(--blue-soft)", "color: var(--blue-ink)"]],
  [pagesCss, ".p-badge", ["background: var(--hover)", "color: var(--ink-2)"]],
  [pagesCss, ".done-label", ["color: var(--ink)"]],
  [pagesCss, ".queue-section-label", ["color: var(--ink-2)"]],
  [pagesCss, ".done-bytes", ["color: var(--ink-2)"]],
  [pagesCss, ".check", ["background: var(--surface-2)", "box-shadow: inset 0 0 0 1px var(--ink-3)"]],
  [pagesCss, ".check.checked", ["background: var(--ink)"]],
  [pagesCss, ".check svg", ["stroke: var(--check-mark)"]],
  [componentsCss, ".btn-primary", ["background: var(--btn-primary-bg)", "color: var(--btn-primary-fg)"]],
  [componentsCss, ".btn-primary:hover:not(:disabled)", ["background: var(--btn-primary-hover)", "color: var(--btn-primary-fg)"]],
  [componentsCss, ".btn-text:hover:not(:disabled)", ["color: var(--blue-ink)"]],
  [componentsCss, ".btn-text", ["color: var(--blue-ink)"]],
  [componentsCss, ".btn-danger", ["color: var(--danger-ink)", "border-color: var(--danger)"]],
  [componentsCss, ".btn-text.btn-danger", ["color: var(--danger-ink)"]],
  [componentsCss, ".btn.btn-ghost.danger", ["color: var(--danger-ink)"]],
  [componentsCss, ".btn.btn-ghost.danger:hover:not(:disabled)", ["background: var(--danger-hover)", "color: var(--danger-ink)"]],
  [componentsCss, ".btn.btn-outline", ["border: none", "background: transparent", "color: var(--ink)"]],
  [componentsCss, ".btn.btn-outline:hover:not(:disabled)", ["background: var(--hover)"]],
  [componentsCss, ".segmented", ["background: var(--seg-track)"]],
  [componentsCss, ".segment-item.on", ["background: var(--seg-active)", "color: var(--seg-active-ink)"]],
  [componentsCss, ".segment-item:hover:not(:disabled):not(.on)", ["color: var(--ink)"]],
  [pagesCss, ".mcard .segment-item.on", ["color: var(--seg-active-ink)"]],
  [pagesCss, ".history-toolbar .segment-item.on", ["color: var(--seg-active-ink)"]],
  [pagesCss, ".preset-chip.active:focus-visible", ["outline-offset: 2px"]],
  [componentsCss, ".switch", ["background: var(--switch-off)"]],
  [componentsCss, ".switch.on", ["background: var(--btn-primary-bg)"]],
  [componentsCss, ".switch-knob", ["background: var(--switch-thumb)"]],
  [componentsCss, ".switch.on .switch-knob", ["background: var(--btn-primary-fg)"]],
  [componentsCss, ".app-toast", [
    "background: var(--toast-bg) !important",
    "border: none !important",
    "box-shadow: var(--elev-panel) !important",
    "color: var(--toast-ink) !important",
    "--normal-bg: var(--toast-bg)",
    "--normal-text: var(--toast-ink)",
    "--success-text: var(--toast-ink)",
    "--warning-text: var(--toast-ink)",
    "--error-text: var(--toast-ink)",
    "--info-text: var(--toast-ink)",
  ]],
  [componentsCss, ".app-toast [data-description]", ["color: var(--toast-ink) !important"]],
  [componentsCss, ".app-toast:focus-visible", ["outline: 2px solid var(--blue)", "outline-offset: 2px"]],
  [pagesCss, ".history-search", ["background: var(--surface)"]],
  [pagesCss, ".log-file-select", ["background: var(--surface)"]],
  [pagesCss, ".h-err", ["color: var(--danger-ink)"]],
  [pagesCss, ".h-fail-n", ["color: var(--danger-ink)"]],
  [pagesCss, ".h-act-n", ["color: var(--blue-ink)"]],
  [pagesCss, ".menu-item.danger", ["color: var(--danger-ink)"]],
  [pagesCss, ".menu-item .count", ["color: var(--ink-2)"]],
  [pagesCss, ".h-total", ["color: var(--ink-2)"]],
  [pagesCss, ".h-day-sum", ["color: var(--ink-2)"]],
  [pagesCss, ".field-input::placeholder", ["color: var(--placeholder)"]],
  [pagesCss, ".m-cell", ["color: var(--ink)"]],
  [pagesCss, ".m-cell.active", ["background: var(--neutral-100)"]],
  [pagesCss, ".set-name", ["font-weight: 500"]],
  [pagesCss, ".set-desc", ["color: var(--ink-2)"]],
  [pagesCss, ".preview-box", ["color: var(--ink-2)"]],
  [pagesCss, ".about-tag", ["color: var(--ink-2)"]],
  [pagesCss, ".about-key", ["color: var(--ink)"]],
  [pagesCss, ".about-val", ["color: var(--blue-ink)"]],
  [pagesCss, ".about-ext", ["color: var(--blue-ink)"]],
  [pagesCss, ".about-chip", ["background: var(--hover)", "color: var(--ink-2)"]],
  [pagesCss, ".about-desc", ["color: var(--ink-2)"]],
  [pagesCss, ".about-mono", ["color: var(--ink-2)"]],
  [pagesCss, ".about-note", ["color: var(--ink-2)"]],
  [pagesCss, ".about-link:hover", ["background: var(--hover)"]],
  [pagesCss, ".about-link:focus-visible", ["outline: 2px solid var(--blue)", "outline-offset: -2px"]],
];

for (const [css, selector, declarations] of CONSUMER_RULES) {
  test(`consumer rule ${selector} keeps its ink/tint tokens`, () => {
    const block = cssBlock(css, selector);
    for (const declaration of declarations) {
      assert.ok(
        block.includes(declaration),
        `${selector} no longer declares "${declaration}" — the ink migration regressed`,
      );
    }
  });
}

test("the dark selected segment pill separates from its track", () => {
  // The selected pill must be distinguishable from the unselected track in
  // dark theme. The near-white pill glared on the settings panel and the
  // darker layer-1 pill reached only 1.45:1, so the track is a recessed slot
  // and the pill a muted mid-dark gray whose fill still clears the 3:1
  // indicator floor; its primary ink clears the text floor (CHECKS above).
  const fill = resolve("--seg-active", dark);
  const track = resolve("--seg-track", dark);
  const value = ratio(fill, track);
  assert.ok(
    value >= INDICATOR_MIN,
    `dark --seg-active on --seg-track is ${value.toFixed(2)}:1 (needs ${INDICATOR_MIN}:1)`,
  );
  assert.equal(resolve("--seg-active-ink", dark), resolve("--ink", dark));
  assert.match(
    cssBlock(componentsCss, ".segment-item.on"),
    /box-shadow:\s*inset 0 0 0 0\.5px var\(--border-l4\),\s*var\(--elev-soft\);/,
    "the dark pill carries the border-l4 ring and soft elevation shadow",
  );
  // Hovering a selected segment must not repaint its label with --ink through
  // a rule that also matches .on: the selected label color stays owned by
  // --seg-active-ink in both themes.
  assert.doesNotMatch(
    componentsCss,
    /\.segment-item:hover:not\(:disabled\)\s*\{/,
    "the hover rule must exclude the selected segment (.on)",
  );
});

test("the dark off switch thumb separates from its capsule", () => {
  // The light switch follows harness border-l3 (#e0e0e0 capsule over the
  // white card) with the white thumb, matching the native macOS low-contrast
  // off state; the dark thumb keeps neutral-bluish-400 over the border-l3
  // veil and must stay above the 3:1 indicator floor.
  const value = ratio(
    resolve("--switch-thumb", dark),
    resolve("--switch-off", dark),
  );
  assert.ok(
    value >= INDICATOR_MIN,
    `dark --switch-thumb on --switch-off is ${value.toFixed(2)}:1 (needs ${INDICATOR_MIN}:1)`,
  );
});

test("the toast description keeps the text floor at its rendered opacity", () => {
  // The description dims the fixed toast ink with opacity instead of its own
  // colour token; blend it over the toast surface so lowering the opacity or
  // darkening the ink fails here rather than only in the raw token pair.
  const block = cssBlock(componentsCss, ".app-toast [data-description]");
  const opacity = /opacity:\s*([\d.]+)/.exec(block);
  assert.ok(opacity, ".app-toast [data-description] must set opacity");
  const alpha = Number(opacity[1]);
  assert.ok(alpha > 0 && alpha <= 1, `opacity ${opacity[1]} is out of range`);
  for (const [themeName, theme] of [
    ["light", light],
    ["dark", dark],
  ] as const) {
    const bg = resolve("--toast-bg", theme);
    const blended = over(resolve("--toast-ink", theme), bg, alpha);
    const value = ratio(blended, bg);
    assert.ok(
      value >= TEXT_MIN,
      `${themeName}: toast description at opacity ${alpha} is ${value.toFixed(2)}:1 (needs ${TEXT_MIN}:1) — ${blended} on ${bg}`,
    );
  }
});

test("the switch, toast and scrollbar tokens keep the harness values", () => {
  assert.equal(resolve("--switch-off", light), "#e0e0e0");
  assert.equal(resolve("--switch-thumb", light), "#ffffff");
  assert.equal(resolve("--toast-bg", light), "#353638");
  assert.equal(resolve("--toast-ink", light), "#ffffff");
  assert.equal(resolve("--toast-bg", dark), "#43454a");
  assert.equal(resolve("--toast-ink", dark), "#ffffff");
  assert.equal(resolve("--scroll-thumb", light), "#e5e5e5");
  assert.equal(resolve("--scroll-thumb-hover", light), "#d4d4d4");
});

test("Hi-Res tag needs no dark override (tint is a themed token)", () => {
  assert.equal(
    pagesCss.indexOf('html[data-theme="dark"] .tag.hires'),
    -1,
    "the dark .tag.hires override should not exist; --hires-soft carries the dark value",
  );
});
