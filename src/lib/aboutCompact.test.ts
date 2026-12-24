import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { test } from "node:test";

// The About section ships the compact "无框极简" layout: an unboxed identity
// header plus plain 40px rows in two h3 groups, no card surfaces. Node tests
// cannot mount React, so structure, copy, link wiring, accessibility labels
// and the layout rules are pinned in source; visual tokens are covered by
// tokenContrast.test.ts.
const ABOUT = join(
  import.meta.dirname,
  "..",
  "components",
  "settings",
  "AboutSection.tsx",
);
const PAGES = join(import.meta.dirname, "..", "styles", "pages.css");
const about = readFileSync(ABOUT, "utf8");
const pages = readFileSync(PAGES, "utf8");

// Comment-free, selector-aware top-level rule lookup (same grammar as
// tokenContrast.test.ts): a prefix override such as `html[data-theme="dark"]
// .about-row {` or a commented-out duplicate can never satisfy a pin.
function cssBlocks(selector: string): string[] {
  const css = pages.replace(/\/\*[\s\S]*?\*\//g, "");
  const blocks: string[] = [];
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
      blocks.push(css.slice(i + 1, end - 1));
      continue;
    }
    if (ch === "}") {
      depth--;
      if (depth === 0) ruleStart = i + 1;
    }
  }
  return blocks;
}

/** The sole top-level rule for `selector`; duplicate later rules would win the
 *  cascade, so pinning the first copy alone would let an override slip by. */
function cssBlock(selector: string): string {
  const blocks = cssBlocks(selector);
  assert.equal(
    blocks.length,
    1,
    `expected exactly one top-level ${selector} rule in pages.css`,
  );
  return blocks[0];
}

/** Last declaration value for `property` inside a rule block (last one wins). */
function lastValue(block: string, property: string): string | null {
  let value: string | null = null;
  for (const part of block.split(";")) {
    const colon = part.indexOf(":");
    if (colon < 0) continue;
    if (part.slice(0, colon).trim() === property) {
      value = part.slice(colon + 1).trim();
    }
  }
  return value;
}

test("About keeps the unboxed identity header and original copy", () => {
  assert.match(about, /className="about-wrap"/);
  assert.match(about, /className="about-head"[\s\S]{0,120}?<BrandMark className="brand-mark" \/>/);
  assert.match(about, /<div className="about-name">影取 Video Fetch<\/div>/);
  assert.match(
    about,
    /<p className="about-tag">\s*轻量桌面视频下载器；当前支持哔哩哔哩（B 站）与 YouTube，下载引擎为 yt-dlp。\s*<\/p>/,
  );
  assert.match(about, /className=\{`m-section about-section\$\{active \? " active" : ""\}`\}/);
});

test("About renders two h3 groups of compact rows, with no card surface in the ghost groups", () => {
  assert.match(about, /<h3 className="about-cap">应用<\/h3>/);
  assert.match(about, /<h3 className="about-cap">引擎与许可<\/h3>/);
  const appAt = about.indexOf('<h3 className="about-cap">应用</h3>');
  const engineAt = about.indexOf('<h3 className="about-cap">引擎与许可</h3>');
  assert.ok(appAt > 0 && engineAt > appAt, "应用 group comes before 引擎与许可");
  const appGroup = about.slice(appAt, engineAt);
  const rowOrder = ["作者", "源码", "许可证"].map((label) =>
    appGroup.indexOf(`label="${label}"`),
  );
  assert.ok(
    rowOrder.every((pos, i) => pos >= 0 && (i === 0 || pos > rowOrder[i - 1])),
    "link rows stay ordered 作者 / 源码 / 许可证 inside 应用",
  );
  assert.equal(
    (about.match(/<span className="about-chip">内置<\/span>/g) ?? []).length,
    3,
    "exactly the three engine rows carry the 内置 chip",
  );
  const ghostAt = about.indexOf('<div className="about-ghost">');
  assert.ok(ghostAt > 0, "the ghost row groups exist");
  assert.equal(
    about.slice(ghostAt).includes("mcard"),
    false,
    "the ghost row groups stay unboxed: the update card lives above them",
  );
  for (const legacy of [
    "about-hero",
    "about-links",
    "link-card",
    "ver-pill",
    "set-group",
  ]) {
    assert.equal(
      about.includes(legacy),
      false,
      `legacy About markup must stay removed (${legacy})`,
    );
  }
});

test("the update card owns the version line and the auto-update switch", () => {
  assert.match(about, /<div className="mcard update-card">/);
  assert.match(
    about,
    /<div className="set-name">版本<\/div>\s*<div className="set-desc">\{copy\.desc\}<\/div>/,
  );
  assert.match(about, /<div className="set-name-row">\s*<div className="set-name">自动更新<\/div>/);
  assert.match(about, /describeUpdate\(status\)/);
  assert.match(about, /role="switch"[\s\S]{0,400}?aria-checked=\{autoUpdateOn\}/);
  assert.match(
    about,
    /draft\.patch\(\{ auto_update_enabled: !settings\.auto_update_enabled \}\)/,
    "the switch patches the shared settings draft, which triggers the backend download state change on save",
  );
  assert.match(
    about,
    /releaseUrl\(version\)/,
    "查看更新说明 opens the release page of the known update",
  );
  // The old header version row is gone; the card's status line is the only
  // version display.
  assert.equal(about.includes("versionLabel"), false);
  assert.doesNotMatch(about, /ver-pill|about-ver/);
});

test("the auto-update description lives in a hover/focus hint beside the label", () => {
  assert.match(
    about,
    /<button\s+type="button"\s+className="set-hint-trigger"\s+aria-label="自动更新说明"\s+aria-describedby="auto-update-hint"\s*>\s*<Info size=\{14\} strokeWidth=\{1\.8\} aria-hidden="true" \/>\s*<\/button>/,
  );
  assert.match(
    about,
    /<span\s+className="set-hint-tip"\s+id="auto-update-hint"\s+role="tooltip"\s*>\s*检测到新版本后在后台自动下载；下载完成后提示你重启安装\s*<\/span>/,
  );
  // The switch shares the hint as its accessible description.
  assert.match(
    about,
    /role="switch"\s+aria-checked=\{autoUpdateOn\}\s+aria-label="自动更新"\s+aria-describedby="auto-update-hint"/,
  );
  const hintStart = about.indexOf('<div className="set-name-row">');
  const switchStart = about.indexOf('role="switch"', hintStart);
  const autoUpdateRow = about.slice(hintStart, switchStart);
  assert.match(autoUpdateRow, /检测到新版本后在后台自动下载；下载完成后提示你重启安装/);
  assert.doesNotMatch(
    autoUpdateRow,
    /className="set-desc"/,
    "the auto-update row keeps no permanently visible description line",
  );
  assert.equal(
    (about.match(/检测到新版本后在后台自动下载/g) ?? []).length,
    1,
    "the auto-update copy appears once, inside the tooltip",
  );
  const tip = cssBlock(".set-hint-tip");
  assert.equal(lastValue(tip, "visibility"), "hidden");
  assert.equal(lastValue(tip, "opacity"), "0");
  assert.equal(lastValue(tip, "background"), "var(--toast-bg)");
  assert.equal(lastValue(tip, "color"), "var(--toast-ink)");
  assert.equal(
    lastValue(tip, "max-width"),
    "min(280px, calc(100vw - 182px))",
    "the bubble narrows on small viewports instead of overflowing the panel",
  );
  assert.equal(lastValue(cssBlock(".set-hint-trigger"), "color"), "var(--ink-3)");
  assert.equal(
    lastValue(cssBlock(".set-hint-trigger::before"), "inset"),
    "-3px",
    "the trigger pads its 18px glyph to a 24px hit target",
  );
  assert.equal(
    lastValue(cssBlock(".set-hint-tip::before"), "left"),
    "-10px",
    "a transparent bridge keeps the bubble hoverable",
  );
  for (const selector of [
    ".set-hint:hover .set-hint-tip",
    ".set-hint:focus-within .set-hint-tip",
  ]) {
    const block = cssBlock(selector);
    assert.equal(lastValue(block, "opacity"), "1");
    assert.equal(lastValue(block, "visibility"), "visible");
  }
  assert.equal(
    lastValue(tip, "top"),
    "50%",
    "the tooltip opens to the right of the icon, clear of the scroll viewport edge",
  );
  assert.equal(lastValue(tip, "left"), "calc(100% + 8px)");
  assert.match(
    pages,
    /@media \(prefers-reduced-motion: reduce\) \{[\s\S]{0,160}?\.set-hint-tip \{\s*transition: none;/,
    "the tooltip fade respects reduced motion",
  );
});

test("all external actions are real buttons wired through openExternal", () => {
  assert.match(about, /function AboutLink\(\{ label, value, title, url \}: AboutLinkProps\)/);
  assert.match(about, /<button\s+type="button"\s+className="about-row about-link"/);
  assert.match(about, /data-action="open-external"/);
  assert.match(about, /title=\{title\}/);
  assert.match(about, /aria-label=\{`\$\{label\} \$\{value\}，\$\{title\}`\}/);
  assert.match(
    about,
    /<ExternalLink\s+className="about-ext"\s+size=\{12\}\s+strokeWidth=\{2\}\s+aria-hidden="true"\s+\/>/,
  );
  assert.match(about, /onClick=\{\(\) => void openExternal\(url\)\}/);
  for (const [label, value, title, url] of [
    ["作者", "asthetik", "打开 GitHub 主页", "AUTHOR_URL"],
    ["源码", "asthetik/video-fetch", "打开 GitHub 仓库", "REPO_URL"],
    ["许可证", "Apache-2.0", "打开许可证全文", "LICENSE_URL"],
    ["开源许可", "THIRD_PARTY.md", "打开仓库说明", "THIRD_PARTY_URL"],
  ]) {
    const re = new RegExp(
      `label="${label}"\\s*value="${value}"\\s*title="${title}"\\s*url=\\{${url}\\}`,
    );
    assert.match(about, re, `${label} row must keep its value, action label and URL`);
  }
  assert.match(about, /openUrl\(url\)/);
  assert.match(about, /logUi\("about", `打开外部链接失败: \$\{toErrorMessage\(err\)\}`, "warn"\)/);
});

test("engine rows are static info with the 内置 chip and em-dash placeholders", () => {
  for (const [name, desc, key] of [
    ["yt-dlp", "视频解析与下载引擎", "ytDlp"],
    ["ffmpeg", "音视频封装与转码", "ffmpeg"],
    ["deno", "YouTube 解析 JavaScript 运行时", "deno"],
  ]) {
    assert.match(
      about,
      new RegExp(
        `<div className="about-row">\\s*<span className="about-key">${name}</span>\\s*<span className="about-chip">内置</span>\\s*<span className="about-desc">${desc}</span>\\s*<span className="about-mono">\\{engineVersions\\?\\.${key} \\?\\? "—"\\}</span>\\s*</div>`,
      ),
      `${name} must stay a static row with the bundled chip and fallback`,
    );
  }
  assert.equal(
    (about.match(/<div className="about-row">/g) ?? []).length,
    3,
    "only the three engine rows are static; link rows are buttons",
  );
});

test("the third-party license name and explanation sentence are preserved", () => {
  assert.match(about, /label="开源许可"/);
  assert.match(
    about,
    /<p className="about-note">\s*发行包中的第三方组件各有独立许可证，详见仓库说明。\s*<\/p>/,
  );
  const licenseRow = about.indexOf('label="开源许可"');
  const noteAt = about.indexOf('<p className="about-note">');
  assert.ok(
    licenseRow > 0 && noteAt > licenseRow,
    "the explanation footnote renders after the license row (below the groups)",
  );
});

test("about CSS keeps the compact row metrics, states and 16px text column", () => {
  assert.equal(lastValue(cssBlock(".about-wrap"), "gap"), "12px");
  assert.equal(lastValue(cssBlock(".about-ghost"), "gap"), "14px");
  const row = cssBlock(".about-row");
  assert.equal(lastValue(row, "min-height"), "40px", "rows keep the 40px hit target");
  assert.equal(lastValue(row, "padding"), "0 16px");
  assert.equal(lastValue(row, "border-radius"), "var(--r-md)");
  assert.equal(lastValue(row, "gap"), "8px");
  const link = cssBlock(".about-link");
  assert.equal(lastValue(link, "cursor"), "pointer");
  assert.equal(lastValue(link, "transition"), "background-color var(--micro-ms) var(--ease)");
  assert.equal(lastValue(cssBlock(".about-link:hover"), "background"), "var(--hover)");
  assert.equal(lastValue(cssBlock(".about-link:active"), "background"), "var(--active)");
  const focus = cssBlock(".about-link:focus-visible");
  assert.equal(
    lastValue(focus, "outline"),
    "2px solid var(--blue)",
    "the focus rule's effective outline must be the visible ring, not a later outline:none",
  );
  assert.equal(lastValue(focus, "outline-offset"), "-2px");
  assert.equal(lastValue(cssBlock(".about-cap"), "padding"), "0 16px 4px");
  assert.equal(lastValue(cssBlock(".about-val"), "color"), "var(--blue-ink)");
  assert.equal(lastValue(cssBlock(".about-ext"), "width"), "12px");
  assert.equal(lastValue(cssBlock(".about-ext"), "height"), "12px");
  const chip = cssBlock(".about-chip");
  assert.equal(lastValue(chip, "background"), "var(--hover)");
  assert.equal(lastValue(chip, "color"), "var(--ink-2)");
  const note = cssBlock(".about-note");
  assert.equal(lastValue(note, "padding"), "0 16px");
  assert.equal(lastValue(note, "color"), "var(--ink-2)");
});

test("update progress stays above a bounded, keyboard-scrollable notes region", () => {
  const blockStart = about.indexOf('<div className="set-row update-block">');
  const hintAt = about.indexOf("{copy.hint ?", blockStart);
  assert.ok(blockStart > 0 && hintAt > blockStart);
  const statusArea = about.slice(blockStart, hintAt);
  assert.match(statusArea, /className="update-top"/);
  assert.match(
    statusArea,
    /status\?\.phase === "downloading" && status\.progress !== null/,
  );
  assert.match(statusArea, /<div className="progress">/);
  const notesAt = about.indexOf('<div className="update-notes">', hintAt);
  assert.ok(notesAt > hintAt, "notes block follows the status and progress area");
  assert.match(
    about,
    /<div\s+className="update-notes-scroll"\s+role="region"\s+aria-label="更新说明"\s+tabIndex=\{0\}\s*>\s*<p className="update-notes-text">\{status\.notes\}<\/p>\s*<\/div>/,
    "long release notes scroll inside a bounded, focusable region",
  );
  assert.equal(
    about.indexOf('<div className="progress">', notesAt),
    -1,
    "the progress bar must not sit below the notes block",
  );
  const notesScroll = cssBlock(".update-notes-scroll");
  assert.equal(lastValue(notesScroll, "max-height"), "152px");
  assert.equal(lastValue(notesScroll, "overflow-y"), "auto");
  assert.equal(lastValue(notesScroll, "overscroll-behavior"), "contain");
  const notesScrollFocus = cssBlock(".update-notes-scroll:focus-visible");
  assert.match(lastValue(notesScrollFocus, "outline") ?? "", /var\(--blue\)/);
});

test("update card CSS uses the settings card materials and tokens", () => {
  assert.equal(
    lastValue(cssBlock(".mcard .set-row.update-block"), "flex-direction"),
    "column",
  );
  assert.equal(
    lastValue(cssBlock(".mcard .set-row.update-block"), "align-items"),
    "stretch",
  );
  assert.equal(lastValue(cssBlock(".update-top"), "justify-content"), "space-between");
  const notes = cssBlock(".update-notes");
  assert.equal(lastValue(notes, "background"), "var(--neutral-60)");
  assert.equal(lastValue(notes, "border-radius"), "var(--r-md)");
  assert.equal(lastValue(cssBlock(".update-notes-text"), "white-space"), "pre-line");
  assert.equal(lastValue(cssBlock(".update-notes-link"), "color"), "var(--blue-ink)");
  assert.equal(lastValue(cssBlock(".set-row.update-block .progress"), "margin-top"), "0");
});

test("settings cards use the deepseek-light hairline material, not a filled slab", () => {
  const mcard = cssBlock(".mcard");
  assert.equal(
    lastValue(mcard, "background"),
    "var(--modal-bg)",
    "the card shares the modal panel fill",
  );
  assert.equal(
    lastValue(mcard, "border"),
    "0.5px solid var(--border-l4)",
    "the card is defined by a hairline border-l4 stroke",
  );
  assert.equal(lastValue(mcard, "border-radius"), "var(--r-xl)");
  assert.equal(lastValue(mcard, "padding"), "0 16px");
  assert.equal(
    lastValue(cssBlock(".set-row"), "border-bottom"),
    "0.5px solid var(--border-l2)",
    "row separators are 0.5px hairlines, not 1px rules",
  );
  assert.equal(
    lastValue(cssBlock(".preset-chip"), "box-shadow"),
    "inset 0 0 0 0.5px var(--border-l4)",
    "white-on-white in-card chips keep the same hairline as the card and inputs",
  );
});

test("About CSS drops the old card layout and keeps the tighter section rhythm", () => {
  assert.equal(lastValue(cssBlock(".m-section.about-section"), "gap"), "14px");
  assert.equal(
    lastValue(cssBlock(".about-head"), "padding"),
    "0 0 0 8px",
    "the drawn brand mark lands at ~15.7px, matching the 16px row text column",
  );
  const mark = cssBlock(".about-head .brand-mark");
  assert.equal(lastValue(mark, "width"), "36px");
  assert.equal(lastValue(mark, "height"), "36px");
  for (const legacy of [
    ".about-hero",
    ".about-links",
    ".link-card",
    ".ver-pill",
    ".set-group",
    ".mcard .about-hero",
  ]) {
    assert.equal(
      pages.includes(legacy),
      false,
      `legacy About CSS must stay removed (${legacy})`,
    );
  }
  assert.match(
    pages,
    /@media \(prefers-reduced-motion: reduce\) \{\s*\.about-link \{\s*transition: none;/,
    "the hover transition must be disabled under reduced motion",
  );
});
