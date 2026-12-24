import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join } from "node:path";

// The home page used to show two down-arrow buttons above the result: the
// composer's blue resolve button read as a second download control, and
// submitting it while a card was shown blanked the card and its chosen format
// because handleSubmit bypassed the dedup gate. Resolution stays automatic
// after the input settles, with Enter as the immediate manual trigger, so the
// card's 下载 button is the single download action and the composer keeps no
// button of its own.

const SRC = join(import.meta.dirname, "..");
const read = (rel: string) =>
  readFileSync(join(SRC, rel), "utf8")
    .replace(/\/\*[\s\S]*?\*\//g, "")
    .replace(/^\s*\/\/.*$/gm, "");

const urlBar = read("components/UrlBar.tsx");
const videoCard = read("components/VideoCard.tsx");

test("the composer exposes no resolve button competing with 下载", () => {
  assert.doesNotMatch(urlBar, /data-action="resolve"/);
  assert.doesNotMatch(urlBar, /send-btn/);
  assert.doesNotMatch(read("styles/shell.css"), /\.send-btn\b/);
});

test("the card keeps the primary 下载 button", () => {
  assert.match(
    videoCard,
    /data-action="download"[\s\S]{0,80}?className="btn btn-primary btn-download"/,
  );
});

test("Enter in the URL input submits immediately, skipping IME composition", () => {
  assert.match(
    urlBar,
    /import \{ isImeComposing \} from "\.\.\/lib\/bilibiliScroll";/,
    "Enter must reuse the shared IME guard so WebKit's keyCode 229 confirm is skipped too",
  );
  assert.match(
    urlBar,
    /onKeyDown=\{\(e\) => \{[\s\S]*?e\.key === "Enter" && !isImeComposing\(e\.nativeEvent\)[\s\S]*?e\.preventDefault\(\);[\s\S]*?handleSubmit\(\);/,
  );
});

test("Enter reuses the dedup gate instead of re-resolving the shown result", () => {
  const submit = /function handleSubmit\(\) \{([\s\S]*?)\n  \}/.exec(urlBar)?.[1] ?? "";
  assert.match(
    submit,
    /gateInputChange\(\s*gateRef\.current,\s*trimmed,\s*pendingRef\.current,?\s*\)/,
    "the pending URL must reach the gate so Enter cannot restart its in-flight resolve",
  );
  assert.match(submit, /handleSkippedSchedule\(trimmed\)/);
});

test("in-flight resolves keep a visible status hint without the button", () => {
  assert.match(
    urlBar,
    /\{loading && \(\s*<p className="url-hint" role="status">\s*正在解析链接…/,
  );
});

test("the card refresh control reports busy while refreshing", () => {
  assert.match(read("components/IconButton.tsx"), /aria-busy=\{busy \|\| undefined\}/);
  assert.match(videoCard, /busy=\{refreshing\}/);
  assert.match(
    read("styles/components.css"),
    /\.icon-btn\.busy svg\s*\{[^}]*animation:/,
  );
});
