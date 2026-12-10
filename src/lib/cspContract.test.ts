import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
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

test("index.html keeps no inline script body (anti-FOUC lives in an external sync script)", () => {
  // Every script tag either loads an external source or has an empty body.
  // A single-line `<script>x</script>` slipped past the old newline-anchored
  // regex while still requiring unsafe-inline (or a hash) at runtime.
  const tags = html.matchAll(/<script\b([^>]*)>([\s\S]*?)<\/script>/gi);
  let seen = 0;
  for (const [, attrs, body] of tags) {
    seen += 1;
    // An attribute name boundary, not \b: `\bsrc=` also matches data-src.
    // Quoted values are blanked first so `data-x=" src="` cannot pose as a
    // real src attribute.
    const bare = attrs.replace(/"[^"]*"|'[^']*'/g, '""');
    if (/(?:^|\s)src\s*=/i.test(bare)) {
      continue;
    }
    assert.equal(
      body.trim(),
      "",
      `an inline script body would need unsafe-inline or a fragile hash: <script${attrs}>${body.slice(0, 40)}…`,
    );
  }
  // An unclosed tag never matches the pair regex; count the openers so it
  // cannot slip past silently.
  const opens = (html.match(/<script\b/gi) ?? []).length;
  assert.equal(seen, opens, "every <script> tag must be closed; a malformed tag would escape this scan");
  assert.ok(seen > 0, "index.html must still carry its external scripts");
  assert.match(
    html,
    /<script src="\/anti-fouc\.js"><\/script>/,
    "the anti-FOUC script must load synchronously before React mounts",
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

test("production img-src is allowlisted to the bilibili image CDN", () => {
  const imgSrc = directive(csp, "img-src");
  assert.match(imgSrc, /https:\/\/\*\.hdslb\.com/);
  assert.doesNotMatch(
    imgSrc,
    /(^|\s)https:(\s|$)/,
    "a bare https: token re-opens every image host",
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
