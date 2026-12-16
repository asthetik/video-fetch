import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { parseFragment } from "parse5";
import { join } from "node:path";

// Pins the production CSP against the HTML that ships with it. The
// anti-FOUC script must stay external: an inline copy would need
// 'unsafe-inline' (or a byte-exact hash that vite's html re-indentation
// breaks — source and dist bytes were measured to differ on whitespace
// alone), and the dev websocket must live in devCsp, never in csp.

const root = join(import.meta.dirname, "..", "..");
const html = readFileSync(join(root, "index.html"), "utf8");
const conf = JSON.parse(
  readFileSync(join(root, "src-tauri", "tauri.conf.json"), "utf8"),
);
const csp: string = conf.app.security.csp;
const devCsp: string = conf.app.security.devCsp;

function directive(source: string, name: string): string {
  const m = source.match(new RegExp(`${name} ([^;]+)`));
  assert.ok(m, `${name} directive missing`);
  return m[1];
}

/**
 * Every inline (no real `src` attribute) script body in `source`, parsed by
 * the reference HTML parser: hand-rolled regexes and a hand-rolled
 * tokenizer each lost to quoted `>`, mispaired quotes, comments,
 * Unicode-whitespace attribute tricks and self-closing forms — the browser
 * semantics parse5 implements are the only stable oracle.
 */
function inlineScriptBodies(source: string): string[] {
  interface Node {
    nodeName: string;
    namespaceURI?: string;
    attrs?: { name: string }[];
    childNodes?: Node[];
    /** A <template>'s children live here, not in childNodes. */
    content?: Node;
    value?: string;
  }
  const HTML_NS = "http://www.w3.org/1999/xhtml";
  const bodies: string[] = [];
  const walk = (node: Node) => {
    if (node.nodeName === "script") {
      // Only an HTML script loads a src attribute: an SVG <script src> is
      // inert markup and its body executes regardless, so it never excuses.
      const htmlScript = node.namespaceURI === HTML_NS;
      const hasSrc =
        htmlScript && (node.attrs ?? []).some((attr) => attr.name === "src");
      const text = (node.childNodes ?? [])
        .map((child) => child.value ?? "")
        .join("");
      if (!hasSrc && text.trim() !== "") {
        bodies.push(text);
      }
    }
    for (const child of node.childNodes ?? []) walk(child);
    if (node.content) walk(node.content);
  };
  walk(parseFragment(source) as unknown as Node);
  return bodies;
}

test("index.html keeps no inline script body (anti-FOUC lives in an external sync script)", () => {
  // Every script tag either loads an external source or has an empty body.
  // A single-line `<script>x</script>` slipped past the old newline-anchored
  // regex while still requiring unsafe-inline (or a hash) at runtime.
  const bodies = inlineScriptBodies(html);
  assert.deepEqual(
    bodies,
    [],
    `an inline script body would need unsafe-inline or a fragile hash: ${bodies[0]?.slice(0, 40)}…`,
  );
  assert.ok(
    (html.match(/<script\b/gi) ?? []).length > 0,
    "index.html must still carry its external scripts",
  );
  assert.match(
    html,
    /<script src="\/anti-fouc\.js"><\/script>/,
    "the anti-FOUC script must load synchronously before React mounts",
  );
});

test("the inline-script scan is not fooled by hostile attribute shapes", () => {
  // Fixtures, not just the live page: each shape beat an earlier generation
  // of this scan. Browser semantics (parse5) decide, not string matching.
  for (const decoy of [
    // A quoted ` src=` posing as a real attribute.
    '<script data-x=" src=">evil()</script>',
    // `>` inside a quoted value.
    '<script data-x=" src=>">evil()</script>',
    // An even but mispaired quote count.
    '<script data-y=a"b data-x=" src=>">evil()</script>',
    // A comment whose `-->` un-comments the real inline script.
    '<!--<script src=x><!-- --><script>evil()</script>-->',
    // Unicode whitespace inside an unquoted value and after `src`: the
    // browser reads `data=x\vsrc` / `src\u2028evil`, never a bare src.
    '<script data=x\vsrc>evil()</script>',
    '<script src\u2028evil>evil()</script>',
    // Self-closing forms: script is not a void element; the body executes.
    '<script/>evil()</script>',
    // <template> content lives under `content`, not childNodes.
    '<template><script>evil()</script></template>',
    // An SVG <script src> is inert markup: the body executes regardless.
    '<svg><script src="x">evil()</script></svg>',
  ]) {
    const bodies = inlineScriptBodies(decoy);
    assert.equal(bodies.length, 1, `one inline body through: ${JSON.stringify(decoy)}`);
    assert.ok(
      bodies[0].includes("evil()"),
      `the inline call must stay visible through: ${JSON.stringify(decoy)} (got ${bodies[0]})`,
    );
  }
  // The real external shape stays clean through the same scanner.
  assert.deepEqual(inlineScriptBodies('<script src="/ok.js"></script>'), []);
  // An external script with a body is not an inline body — the src check is
  // what keeps that distinction honest.
  assert.deepEqual(
    inlineScriptBodies('<script src="/ok.js">fallback()</script>'),
    [],
    "an external script's body must not be reported as inline",
  );
});

test("the external anti-FOUC script exists and still resolves the theme", () => {
  const js = readFileSync(join(root, "public", "anti-fouc.js"), "utf8");
  assert.match(js, /videofetch\.theme/);
  assert.match(js, /prefers-color-scheme/);
});

test("production script-src has no unsafe-inline", () => {
  const scriptSrc = directive(csp, "script-src");
  assert.doesNotMatch(scriptSrc, /unsafe-inline/);
});

test("style-src keeps unsafe-inline for the toast library's runtime stylesheet", () => {
  // Removing it was proposed (this app's own source has no <style> tags and
  // sets React inline styles through CSSOM, which CSP does not police), but
  // sonner's __insertCSS appends a <style> element to <head> at runtime —
  // under style-src 'self' every toast would render unstyled. Verified
  // against node_modules/sonner/dist/index.mjs; revisit this pin (and the
  // directive) only if sonner stops injecting its stylesheet.
  const styleSrc = directive(csp, "style-src");
  assert.match(
    styleSrc,
    /(?:^|\s)'unsafe-inline'(?:\s|$)/,
    "removing unsafe-inline from style-src breaks the toast library's runtime stylesheet",
  );
  // A nonce/hash source makes browsers ignore 'unsafe-inline' wholesale —
  // the directive would read as permissive while the injected stylesheet is
  // blocked.
  assert.doesNotMatch(
    styleSrc,
    /'(?:nonce|sha256|sha384|sha512)-/,
    "a nonce/hash in style-src would disable 'unsafe-inline' and break the toasts",
  );
});

test("production connect-src drops the dev websocket", () => {
  const connectSrc = directive(csp, "connect-src");
  assert.doesNotMatch(connectSrc, /ws:\/\//);
});

test("production img-src is allowlisted to the Bilibili and YouTube image CDNs", () => {
  const imgSrc = directive(csp, "img-src");
  assert.match(imgSrc, /https:\/\/\*\.hdslb\.com/);
  assert.match(imgSrc, /https:\/\/\*\.ytimg\.com/);
  assert.match(imgSrc, /https:\/\/img\.youtube\.com/);
  assert.doesNotMatch(
    imgSrc,
    /(^|\s)https:(\s|$)/,
    "a bare https: token re-opens every image host",
  );
  assert.deepEqual(
    imgSrc.split(/\s+/).sort(),
    [
      "'self'",
      "data:",
      "https://*.hdslb.com",
      "https://*.ytimg.com",
      "https://img.youtube.com",
    ].sort(),
    "img-src must stay the exact CDN allowlist (no unreviewed hosts)",
  );
});

test("dev CSP is the production CSP plus only the HMR websocket", () => {
  assert.match(devCsp, /ws:\/\/localhost:\*/);
  assert.equal(
    devCsp.replace(/\s*ws:\/\/localhost:\*/g, ""),
    csp,
    "devCsp must not relax anything except the websocket",
  );
});
