import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { test } from "node:test";
import { isSearchSubmitKey } from "./bilibiliScroll.ts";

// Node tests cannot mount React, so the batch feedback, focus hand-off and
// retry wiring of the collection panels is pinned in source.
const SRC = join(import.meta.dirname, "..");
const collections = readFileSync(
  join(SRC, "components", "BilibiliCollectionsView.tsx"),
  "utf8",
);
const space = readFileSync(join(SRC, "components", "SpaceListView.tsx"), "utf8");
const youtube = readFileSync(
  join(SRC, "components", "YoutubeVideoPanel.tsx"),
  "utf8",
);
const playlists = readFileSync(
  join(SRC, "components", "YoutubePlaylistsPanel.tsx"),
  "utf8",
);

test("space search submits Enter only outside an IME composition", () => {
  // WebKit reports the composition-confirming Enter as key "Enter" with
  // keyCode 229; without the guard it searches the raw composition and
  // claims the Bilibili resolve bucket away from the in-flight page. The
  // decision is the shared helper's, so the wiring test runs it on the
  // composing keydowns the handler receives.
  assert.match(
    space,
    /import \{ isFocusInBatchBar, isSearchSubmitKey \} from "\.\.\/lib\/bilibiliScroll";/,
  );
  const handler = /onKeyDown=\{\(e\) => \{[\s\S]*?\}\}/.exec(space)?.[0] ?? "";
  assert.ok(handler, "space search key handler present");
  assert.match(
    handler,
    /if \(isSearchSubmitKey\(e\.nativeEvent\)\) \{\s*submitSearch\(e\.currentTarget\.value\);\s*\}/,
  );
  assert.doesNotMatch(space, /e\.key === "Enter"/, "no submit path bypasses the helper");
  assert.equal(
    isSearchSubmitKey({ key: "Enter", isComposing: true, keyCode: 13 }),
    false,
    "an Enter inside a composition is ignored",
  );
  assert.equal(
    isSearchSubmitKey({ key: "Enter", isComposing: false, keyCode: 229 }),
    false,
    "WebKit's composition-confirming Enter (keyCode 229) is ignored",
  );
  assert.equal(
    isSearchSubmitKey({ key: "Enter", isComposing: false, keyCode: 13 }),
    true,
    "a plain Enter submits",
  );
});

test("SpaceListView keeps batch enqueue failures out of the list error", () => {
  const submit =
    /async function handleBatchSubmit[\s\S]*?\n  \}/.exec(space)?.[0] ?? "";
  assert.ok(submit, "handleBatchSubmit present");
  assert.match(submit, /setEnqueueError\(null\);/, "a resubmit clears the old enqueue error");
  assert.match(
    submit,
    /\} catch \(err\) \{\s*setEnqueueError\(toErrorMessage\(err\)\);\s*\}/,
    "an enqueue rejection must not land in the list error",
  );
  assert.doesNotMatch(submit, /setError\(/);
  assert.match(
    space,
    /const \[enqueueError, setEnqueueError\] = useState<string \| null>\(null\);/,
  );
  assert.match(
    space,
    /setSummary\(null\);\s*setFailedItems\(\[\]\);\s*setEnqueueError\(null\);\s*setMoreError\(null\);/,
    "a filter change resets the enqueue error with the other batch feedback",
  );
  // The alert carries no retry button: that button re-issues the last list
  // request, not the enqueue; the kept selection's enqueue button is the retry path.
  const block = /\{enqueueError && \([\s\S]*?\n      \)\}/.exec(space)?.[0] ?? "";
  assert.ok(block, "enqueue error block present");
  assert.match(
    block,
    /<p className="url-hint error" role="alert" ref=\{enqueueErrorRef\}>\s*\{enqueueError\}\s*<\/p>/,
  );
  assert.doesNotMatch(block, /重试|retryFailedRequest/);
  assert.equal(
    (space.match(/retryFailedRequest/g) ?? []).length,
    3,
    "the helper definition plus the two list retries only",
  );
  assert.match(
    space,
    /useEffect\(\(\) => \{\s*enqueueErrorRef\.current\?\.scrollIntoView\(\{ block: "nearest" \}\);\s*\}, \[enqueueError\]\);/,
    "the enqueue error only scrolls into view: it renders after the in-flow sticky bar, which can never cover it",
  );
  // `bottom`-sticky displaces a bar upward only, so a message that follows the
  // bar in flow sits below it whether the bar is stuck or in place; the
  // workbench is the one view whose error precedes its bar.
  for (const [name, src] of [
    ["space list", space],
    ["youtube panel", youtube],
  ] as const) {
    assert.match(
      src,
      /className="space-batch-bar"[\s\S]*?className="space-batch-actions"[\s\S]*?下载已选[\s\S]*?<\/>\s*\)\}\s*\{enqueueError && \(/,
      `${name}: the enqueue error renders after the batch bar in flow`,
    );
  }
});

test("清空选择 hands focus from the unmounting batch bar to the list head", () => {
  for (const [name, src, clear] of [
    ["space list", space, "clearSelection();"],
    ["youtube panel", youtube, "updateSelected(new Map(), false);"],
    ["collections workbench", collections, "clearSelection();"],
  ] as const) {
    assert.match(
      src,
      new RegExp(
        `function clearSelectionFromBar\\(\\) \\{\\s*if \\(isFocusInBatchBar\\(document\\.activeElement\\)\\) \\{\\s*selectAllRef\\.current\\?\\.focus\\(\\{ preventScroll: true \\}\\);\\s*\\}\\s*${clear.replace(/[.()]/g, "\\$&")}\\s*\\}`,
      ),
      `${name}: the list head's select-all takes the bar's focus before the clear unmounts it`,
    );
    const bar = /-batch-bar"[\s\S]*?下载已选/.exec(src)?.[0] ?? "";
    assert.ok(bar, `${name}: batch bar present`);
    assert.match(bar, /onClick=\{clearSelectionFromBar\}/);
    assert.doesNotMatch(
      bar,
      /onClick=\{clearSelection\}|onClick=\{\(\) => updateSelected\(new Map\(\), false\)\}/,
      `${name}: the bar must not clear without the hand-off`,
    );
  }
});

test("pasted playlist heading hides the zero count until the first page settles", () => {
  const branch =
    /\) : headerTitle \|\| showCount \? \([\s\S]*?\) : null\}/.exec(youtube)?.[0] ??
    "";
  assert.ok(branch, "the playlist branch is gated like the channel headers");
  assert.match(
    branch,
    /<h2 className="page-title" tabIndex=\{-1\} ref=\{titleRef\}>\s*\{\[headerTitle, showCount \? countLabel : ""\]\s*\.filter\(Boolean\)\s*\.join\(" · "\)\}\s*<\/h2>/,
    "the count joins the heading only after a page loaded",
  );
  assert.doesNotMatch(
    youtube,
    /\{headerTitle \? `\$\{headerTitle\} · ` : ""\}\s*\{countLabel\}/,
    "the playlist heading must not render 已加载 0 个视频 unconditionally",
  );
});

test("a successful batch enqueue hands focus from the unmounting batch bar to the summary", () => {
  for (const [name, src] of [
    ["collections workbench", collections],
    ["space list", space],
    ["youtube panel", youtube],
  ] as const) {
    assert.match(
      src,
      /const pendingFocus = pendingSummaryFocusRef\.current;\s*pendingSummaryFocusRef\.current = false;\s*if \(!summary\) return;\s*summaryRef\.current\?\.scrollIntoView\(\{ block: "nearest" \}\);[\s\S]{0,160}?if \(pendingFocus\) summaryRef\.current\?\.focus\(\{ preventScroll: true \}\);/,
      `${name}: the committed summary takes the armed focus`,
    );
    assert.match(
      src,
      /<p className="url-hint" role="status" tabIndex=\{-1\} ref=\{summaryRef\}>/,
      `${name}: the summary is programmatically focusable`,
    );
  }
  // The arm happens before the clear unmounts the bar, and only when focus
  // actually sits in the bar the clear is about to remove.
  assert.match(
    youtube,
    /if \(isFocusInBatchBar\(document\.activeElement\)\) \{\s*pendingSummaryFocusRef\.current = true;\s*\}\s*updateSelected\(new Map\(\), false\);/,
  );
  assert.match(
    space,
    /if \(isFocusInBatchBar\(document\.activeElement\)\) \{\s*pendingSummaryFocusRef\.current = true;\s*\}\s*clearSelection\(\);/,
  );
  assert.match(
    collections,
    /updateSelected\(next, false\);[\s\S]{0,240}?if \(next\.size === 0 && isFocusInBatchBar\(document\.activeElement\)\) \{\s*pendingSummaryFocusRef\.current = true;\s*\}/,
    "leftover picks keep the bar mounted, so only a full clear hands focus off",
  );
});

test("workbench enqueue feedback scrolls clear of the sticky batch bar", () => {
  // The bar stays mounted on the error path (selection kept) and covers the
  // scrollport bottom edge scrollIntoView aligns the message to.
  assert.match(
    collections,
    /useEffect\(\(\) => \{\s*const el = enqueueErrorRef\.current;\s*if \(!el\) return;\s*el\.scrollIntoView\(\{ block: "nearest" \}\);[\s\S]{0,200}?revealAboveBatchBar\(el\);\s*\}, \[enqueueError\]\);/,
  );
  assert.match(
    collections,
    /if \(summaryRef\.current\) revealAboveBatchBar\(summaryRef\.current\);/,
    "the summary gets the same correction when leftover picks keep the bar",
  );
});

test("rail folder buttons expose the active collection to assistive tech", () => {
  assert.match(
    collections,
    /className=\{`bili-rail-item \$\{isWatch \? "active" : ""\}`\}\s*aria-current=\{isWatch \? "true" : undefined\}/,
  );
  assert.match(
    collections,
    /className=\{`bili-rail-item \$\{\s*activeTarget === folder\.id \? "active" : ""\s*\}`\}\s*aria-current=\{activeTarget === folder\.id \? "true" : undefined\}/,
  );
});

test("workbench retry rows hand focus to the heading before their alert unmounts", () => {
  assert.match(
    collections,
    /function focusTitleForRetry\(\) \{\s*titleRef\.current\?\.focus\(\{ preventScroll: true \}\);\s*\}/,
  );
  const retryLoad =
    /function retryLoad\(\) \{[\s\S]*?\n  \}/.exec(collections)?.[0] ?? "";
  assert.match(retryLoad, /^function retryLoad\(\) \{\s*focusTitleForRetry\(\);/);
  assert.match(
    collections,
    /function retryFolders\(\) \{\s*focusTitleForRetry\(\);\s*void loadFolders\(\);\s*\}/,
  );
  assert.match(collections, /onClick=\{retryFolders\}/);
  assert.doesNotMatch(collections, /onClick=\{\(\) => void loadFolders\(\)\}/);
  assert.equal(
    (collections.match(/onClick=\{retryLoad\}/g) ?? []).length,
    2,
    "the page and load-more retries both go through the focus hand-off",
  );
});

test("space list and YouTube retries hand focus to the heading before their alert unmounts", () => {
  // The space list heading is always rendered, so it takes focus at once.
  assert.match(
    space,
    /function retryFailedRequest\(\) \{\s*titleRef\.current\?\.focus\(\{ preventScroll: true \}\);\s*const failed = failedReqRef\.current;\s*void loadPage\(failed\.pn, failed\.append, keyword, order\);\s*\}/,
  );
  assert.match(
    space,
    /<h2 className="page-title" tabIndex=\{-1\} ref=\{titleRef\}>/,
    "the space list heading must accept the focus",
  );
  // The empty-state clear button unmounts with its message like a retry:
  // the search box it empties takes focus first.
  assert.match(
    space,
    /function clearSearch\(\) \{\s*searchInputRef\.current\?\.focus\(\{ preventScroll: true \}\);\s*setKeyword\(""\);\s*setSearchInput\(""\);\s*\}/,
  );
  assert.match(space, /<input\s+ref=\{searchInputRef\}\s+className="space-search"/);
  assert.match(space, /清除搜索/, "the clear button keeps its copy");
  const clearButton = space.slice(space.indexOf("清除搜索") - 260, space.indexOf("清除搜索"));
  assert.match(clearButton, /onClick=\{clearSearch\}/, "the clear button must not bypass the hand-off");
  for (const [name, src, headings] of [
    ["youtube panel", youtube, 3],
    ["playlists panel", playlists, 1],
  ] as const) {
    assert.match(
      src,
      /function retryFailedRequest\(\) \{\s*if \(titleRef\.current === null\) \{\s*pendingRetryFocusRef\.current = true;\s*\} else \{\s*titleRef\.current\.focus\(\{ preventScroll: true \}\);\s*\}\s*const failed = failedReqRef\.current;\s*void loadPage\(failed\.page, failed\.append\);\s*\}/,
      `${name}: the heading takes focus while rendered; a hidden heading arms the settled-request hand-off`,
    );
    // A first-page failure hides the heading (its count waits for a page):
    // the settled retry focuses its alert, or the heading on success, and
    // never pulls back focus the user already moved elsewhere, lost with
    // the window, or gave up by pressing or clicking anywhere meanwhile.
    assert.match(
      src,
      /import \{ endsPendingFocus, settledRequestTakesFocus \} from "\.\.\/lib\/pageFocus";/,
    );
    assert.match(
      src,
      /useLayoutEffect\(\(\) => \{\s*if \(loading\) return;\s*const takeFocus = settledRequestTakesFocus\(\s*pendingRetryFocusRef\.current,\s*document\.hasFocus\(\),\s*document\.activeElement,\s*document\.body,\s*document\.documentElement,?\s*\);\s*pendingRetryFocusRef\.current = false;\s*if \(takeFocus\) \{\s*\(error \? errorRef\.current : titleRef\.current\)\?\.focus\(\{\s*preventScroll: true,\s*\}\);\s*\}\s*\}, \[loading, error\]\);/,
      `${name}: only a pending hand-off, a focused document and focus on nothing moves it`,
    );
    const effect =
      /useEffect\(\(\) => \{\s*if \(!pendingRetryFocusRef\.current \|\| !loading\) return;([\s\S]*?)\n  \}, \[loading, error\]\);/.exec(
        src,
      )?.[1] ?? "";
    assert.ok(
      effect,
      `${name}: the interaction listeners must be armed only while the armed request is in flight`,
    );
    assert.match(
      effect,
      /const onInteract = \(event: Event\) => \{\s*if \(endsPendingFocus\(event\.type\)\) \{\s*pendingRetryFocusRef\.current = false;\s*\}\s*\};/,
      `${name}: an interaction ends the hand-off through the pure predicate`,
    );
    assert.match(
      effect,
      /document\.addEventListener\("pointerdown", onInteract, true\);\s*document\.addEventListener\("keydown", onInteract, true\);\s*window\.addEventListener\("blur", onInteract\);/,
      `${name}: pointer presses, key presses and the window losing focus must all be watched`,
    );
    assert.match(
      effect,
      /return \(\) => \{\s*document\.removeEventListener\("pointerdown", onInteract, true\);\s*document\.removeEventListener\("keydown", onInteract, true\);\s*window\.removeEventListener\("blur", onInteract\);\s*\};/,
      `${name}: the cleanup must remove all three listeners`,
    );
    // The settle consumes the hand-off in a layout effect, which runs before
    // the passive listener effect re-runs and finds nothing pending.
    assert.ok(
      src.indexOf("pendingRetryFocusRef.current = false;\n    if (takeFocus) {") <
        src.lastIndexOf("useEffect(() => {\n    if (!pendingRetryFocusRef.current || !loading) return;"),
      `${name}: the hand-off is consumed before the listeners are torn down`,
    );
    assert.match(
      src,
      /<p className="url-hint error" role="alert" tabIndex=\{-1\} ref=\{errorRef\}>/,
      `${name}: the first-page alert must accept the focus`,
    );
    assert.equal(
      (src.match(/<h2 className="page-title" tabIndex=\{-1\} ref=\{titleRef\}>/g) ?? [])
        .length,
      headings,
      `${name}: every heading variant carries the title ref`,
    );
  }
});
