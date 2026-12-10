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

/** Attribute names of a tag's attribute segment, quote-aware. */
function attributeNames(attrs: string): string[] {
  const names: string[] = [];
  let i = 0;
  while (i < attrs.length) {
    while (i < attrs.length && /\s/.test(attrs[i])) i += 1;
    if (i >= attrs.length) break;
    const start = i;
    while (i < attrs.length && !/[\s=/>]/.test(attrs[i])) i += 1;
    const name = attrs.slice(start, i).toLowerCase();
    while (i < attrs.length && /\s/.test(attrs[i])) i += 1;
    if (attrs[i] === "=") {
      i += 1;
      while (i < attrs.length && /\s/.test(attrs[i])) i += 1;
      const quote = attrs[i];
      if (quote === '"' || quote === "'") {
        i += 1;
        while (i < attrs.length && attrs[i] !== quote) i += 1;
        i += 1;
      } else {
        while (i < attrs.length && !/\s/.test(attrs[i])) i += 1;
      }
    }
    if (name) names.push(name);
  }
  return names;
}

/**
 * Every inline (no real `src` attribute) script body in `source`, via a
 * character-level scan: regex attribute parsing kept losing to quoted `>`,
 * mispaired quotes and disguised ` src=` values, so the tag and its
 * attributes are tokenized with a quote state machine instead. A malformed
 * document (unclosed tag or element) throws — fail closed.
 */
function inlineScriptBodies(source: string): string[] {
  const bodies: string[] = [];
  const lower = source.toLowerCase();
  let i = 0;
  for (;;) {
    const open = lower.indexOf("<script", i);
    if (open < 0) break;
    let j = open + "<script".length;
    let quote: string | null = null;
    while (j < source.length) {
      const c = source[j];
      if (quote) {
        if (c === quote) quote = null;
      } else if (c === '"' || c === "'") {
        quote = c;
      } else if (c === ">") {
        break;
      }
      j += 1;
    }
    assert.ok(quote === null && j < source.length, "unterminated <script tag");
    const attrs = source.slice(open + "<script".length, j);
    const close = lower.indexOf("</script", j + 1);
    assert.ok(close >= 0, "unclosed <script> element");
    const body = source.slice(j + 1, close);
    if (!attributeNames(attrs).includes("src") && body.trim() !== "") {
      bodies.push(body);
    }
    i = close + "</script".length;
  }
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
  // Fixtures, not just the live page: each shape beat an earlier regex
  // generation of this scan.
  for (const decoy of [
    // A quoted ` src=` posing as a real attribute.
    '<script data-x=" src=">evil()</script>',
    // `>` inside a quoted value.
    '<script data-x=" src=>">evil()</script>',
    // An even but mispaired quote count.
    '<script data-y=a"b data-x=" src=>">evil()</script>',
  ]) {
    const bodies = inlineScriptBodies(decoy);
    assert.equal(bodies.length, 1, `one inline body through: ${decoy}`);
    assert.ok(
      bodies[0].includes("evil()"),
      `the inline call must stay visible through: ${decoy} (got ${bodies[0]})`,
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
  // A malformed document fails closed instead of scanning vacuously.
  assert.throws(() => inlineScriptBodies("<script>unclosed"));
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
