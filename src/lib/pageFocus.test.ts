import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import {
  endsPendingFocus,
  focusDroppedByListChange,
  focusInGroupChildren,
  focusLeftMenu,
  groupExpandFallback,
  interactionOutsideShell,
  menuPressKeepsFocus,
  nextPendingFocus,
  pageFocusTarget,
  planRowFocus,
  settledRequestTakesFocus,
  swappedPageFocusTarget,
} from "./pageFocus.ts";

const read = (rel: string) =>
  readFileSync(join(import.meta.dirname, "..", rel), "utf8");

// Stubs expose only the DOM surface the picker touches: tabIndex (read and
// written), the tabindex attribute, the inert-ancestor query and the
// heading query on the shell.
function stubElement(extra: Record<string, unknown> = {}) {
  const state = { tabIndex: 0 };
  return {
    state,
    el: {
      get tabIndex() {
        return state.tabIndex;
      },
      set tabIndex(value: number) {
        state.tabIndex = value;
      },
      hasAttribute: () => false,
      closest: () => null,
      ...extra,
    },
  };
}

function stubHeading(inertAncestor: object | null, hasTabindex = false) {
  const stub = stubElement({
    hasAttribute: (name: string) => name === "tabindex" && hasTabindex,
    closest: (selector: string) =>
      selector === "[inert]" ? inertAncestor : null,
  });
  stub.state.tabIndex = 0;
  return stub;
}

function stubShell(headings: object[]) {
  return stubElement({
    querySelectorAll: (selector: string) =>
      selector === "h1, h2" ? headings : [],
  });
}

const asShell = (stub: ReturnType<typeof stubElement>) =>
  stub.el as unknown as HTMLElement;

test("a global page lands on its first heading outside every inert subtree", () => {
  // On the history page the source section stays mounted but inert, and its
  // result cards carry h2 titles of their own: they must be skipped.
  const cardTitle = stubHeading({ inert: "" });
  const historyTitle = stubHeading(null);
  const shell = stubShell([cardTitle.el, historyTitle.el]);
  const target = pageFocusTarget(asShell(shell), "history");
  assert.equal(target, historyTitle.el);
  assert.equal(historyTitle.state.tabIndex, -1, "the title joins no Tab order but accepts focus");
  assert.equal(cardTitle.state.tabIndex, 0, "an inert card title is left alone");
  assert.equal(shell.state.tabIndex, 0);

  const logsTitle = stubHeading(null);
  assert.equal(
    pageFocusTarget(asShell(stubShell([logsTitle.el])), "logs"),
    logsTitle.el,
  );
});

test("a title the page already made focusable keeps its own tabindex", () => {
  const title = stubHeading(null, true);
  title.state.tabIndex = -1;
  assert.equal(pageFocusTarget(asShell(stubShell([title.el])), "history"), title.el);
  assert.equal(title.state.tabIndex, -1);
});

test("a source page lands on the shell as the page landmark", () => {
  // The composer has no page title; its cards' h2s are content, so the
  // shell takes focus without consulting headings at all.
  const cardTitle = stubHeading(null);
  const shell = stubShell([cardTitle.el]);
  assert.equal(pageFocusTarget(asShell(shell), "bilibili"), shell.el);
  assert.equal(pageFocusTarget(asShell(shell), "youtube"), shell.el);
  assert.equal(cardTitle.state.tabIndex, 0, "a card title never becomes the focus target");
});

test("a global page without any title falls back to the shell", () => {
  const shell = stubShell([]);
  assert.equal(pageFocusTarget(asShell(shell), "logs"), shell.el);
});

const pageTransition = read("components/PageTransition.tsx");
const app = read("App.tsx");
const shellCss = read("styles/shell.css");

test("the swapped-in page takes focus in the swap's own layout effect", () => {
  // The shell is the fallback target, so it must accept programmatic focus.
  assert.match(
    pageTransition,
    /<motion\.div\s+ref=\{shellRef\}\s+className="page-shell"\s+tabIndex=\{-1\}/,
  );
  assert.match(
    pageTransition,
    /useLayoutEffect\(\(\) => \{\s*const newRequest = seenFocusRequestRef\.current !== focusRequest;\s*seenFocusRequestRef\.current = focusRequest;\s*pendingFocusRef\.current = nextPendingFocus\(\s*pendingFocusRef\.current,\s*page,\s*displayed,\s*newRequest,?\s*\);\s*\}, \[focusRequest, page, displayed\]\);/,
    "the pending request is re-evaluated in every commit that changes the page or the displayed page: a new request arms its page, a target that moved on drops it",
  );
  assert.match(
    pageTransition,
    /useLayoutEffect\(\(\) => \{\s*const target = swappedPageFocusTarget\(\s*pendingFocusRef\.current,\s*displayed,\s*shellRef\.current,\s*document\.activeElement,\s*document\.body,?\s*\);\s*pendingFocusRef\.current = null;\s*target\?\.focus\(\{ preventScroll: true \}\);\s*\}, \[displayed\]\);/,
    "the request is consumed in a layout effect on the displayed change, before the first paint: focus only when the swap dropped it, dropped once any page came in",
  );
  assert.ok(
    pageTransition.indexOf("main.scrollTop = target;") <
      pageTransition.lastIndexOf("target?.focus({ preventScroll: true })"),
    "focus must follow the scroll restore so preventScroll never fights it",
  );
  // The container draws no ring: the heading target does, and the shell's
  // next Tab lands on the page's first control with its own ring.
  assert.match(shellCss, /\.page-shell:focus-visible \{\s*outline: none;\s*\}/);
});

test("in-page links request focus while sidebar navigation keeps it on the nav button", () => {
  assert.match(
    app,
    /const openPageWithFocus = useCallback\(\(next: AppPage\) => \{\s*setFocusRequest\(\(n\) => n \+ 1\);\s*setPage\(next\);\s*\}, \[\]\);/,
    "the request counter must bump in the same batch as the page change",
  );
  assert.match(app, /focusRequest=\{focusRequest\}/);
  assert.match(app, /onOpenHistory=\{\(\) => openPageWithFocus\("history"\)\}/);
  assert.match(
    app,
    /onGoHome=\{\(\) => openPageWithFocus\(lastSourceRef\.current\)\}/,
  );
  // Sidebar rows keep their own focus after the swap: no request for them.
  assert.match(app, /onNavigate=\{setPage\}/);
  assert.doesNotMatch(app, /onNavigate=\{openPageWithFocus\}/);
});

test("a pending focus request is armed by its own commit and dropped when the target moves on", () => {
  // The history link from the queue footer: the request and the page change land in
  // one commit, displayed still the source page.
  assert.equal(nextPendingFocus(null, "history", "bilibili", true), "history");
  assert.equal(
    nextPendingFocus("logs", "history", "bilibili", true),
    "history",
    "a newer request retargets an older pending one",
  );
  assert.equal(
    nextPendingFocus(null, "history", "history", true),
    null,
    "a link to the page already displayed swaps nothing, so nothing is armed",
  );
  assert.equal(
    nextPendingFocus("history", "history", "history", true),
    "history",
    "a repeated request keeps the transition already heading to that page",
  );
  // The swap commit: displayed catches up with the requested page.
  assert.equal(nextPendingFocus("history", "history", "history", false), "history");
  // Within the exit fade the user clicks the sidebar back to the displayed
  // source, or on to a third page: the request must not survive to fire on
  // a later sidebar entry into history.
  assert.equal(nextPendingFocus("history", "bilibili", "bilibili", false), null);
  assert.equal(nextPendingFocus("history", "logs", "bilibili", false), null);
  assert.equal(nextPendingFocus(null, "logs", "bilibili", false), null);
});

// A focusable node stub for the hand-off predicate: only isConnected (and
// for the shell, contains) matter here.
function stubNode(isConnected: boolean, extra: Record<string, unknown> = {}) {
  return { isConnected, ...extra } as unknown as HTMLElement;
}

test("the swapped-in page takes focus only when the swap itself dropped it", () => {
  const title = stubElement();
  const trigger = stubNode(true);
  const sidebarButton = stubNode(true);
  const shell = stubElement({
    querySelectorAll: (selector: string) =>
      selector === "h1, h2" ? [title.el] : [],
    contains: (node: object) => node === trigger,
  });
  const body = stubNode(true);
  const target = (active: HTMLElement | null) =>
    swappedPageFocusTarget("history", "history", shell.el as HTMLElement, active, body);

  // The trigger unmounted with the swap (focus on body) or is a node the
  // swap disconnected: the incoming page takes focus.
  assert.equal(target(body), title.el);
  assert.equal(target(null), title.el);
  assert.equal(target(stubNode(false)), title.el);
  // Still focused on the leaving page's trigger (an inert panel blur is not
  // immediate in every engine): the swap owns that drop too.
  assert.equal(target(trigger), title.el);
  // The user pressed Tab to the sidebar during the exit fade (a pointer
  // click that leaves focus on a non-WebKit engine's button reads the same;
  // WebKit's unfocused click is covered by the interaction predicate below).
  assert.equal(target(sidebarButton), null);
  // Nothing pending, or a request for another page than the one displayed.
  assert.equal(
    swappedPageFocusTarget(null, "history", shell.el as HTMLElement, body, body),
    null,
  );
  assert.equal(
    swappedPageFocusTarget("history", "logs", shell.el as HTMLElement, body, body),
    null,
  );
  assert.equal(swappedPageFocusTarget("history", "history", null, body, body), null);
});

// WebKit does not focus a button on pointer click. A sidebar click during the
// exit fade therefore leaves activeElement where it was (body for a mouse
// user), which the swap cannot tell from the drop it owns: judged by focus
// alone, the pending request still fires. The press itself is the signal.
test("a sidebar click that moves no focus still drops the pending request", () => {
  const title = stubElement();
  const trigger = stubNode(true);
  const sidebarButton = stubNode(true);
  const body = stubNode(true);
  const shell = stubElement({
    querySelectorAll: (selector: string) =>
      selector === "h1, h2" ? [title.el] : [],
    contains: (node: object) => node === trigger,
  });
  const target = (pending: string | null) =>
    swappedPageFocusTarget(pending, "history", shell.el as HTMLElement, body, body);
  assert.equal(
    target("history"),
    title.el,
    "focus on body is the swap's own drop when the request stands",
  );
  // The press on the sidebar is outside the shell: it wins, the request is
  // dropped, and the swap leaves focus alone.
  assert.equal(interactionOutsideShell(sidebarButton, shell.el as HTMLElement), true);
  assert.equal(target(null), null);
  // A press inside the leaving page (its composer, a card) goes with the
  // swap: the request stands.
  assert.equal(interactionOutsideShell(trigger, shell.el as HTMLElement), false);
  assert.equal(target("history"), title.el);
  // Key presses take the same route: a keydown on body (nothing focused) or
  // on a sidebar button is outside; one in the leaving page's input is not.
  assert.equal(interactionOutsideShell(body, shell.el as HTMLElement), true);
  assert.equal(interactionOutsideShell(null, shell.el as HTMLElement), true);
  assert.equal(interactionOutsideShell(sidebarButton, null), true);
});

test("the interaction listeners are armed only while a request is pending and removed on cleanup", () => {
  const effect =
    /useEffect\(\(\) => \{\s*if \(pendingFocusRef\.current === null\) \{\s*return;\s*\}([\s\S]*?)\n  \}, \[page, displayed, focusRequest\]\);/.exec(
      pageTransition,
    )?.[1] ?? "";
  assert.ok(effect, "PageTransition must watch for interaction while a request is pending");
  assert.match(
    effect,
    /if \(interactionOutsideShell\(event\.target, shellRef\.current\)\) \{\s*pendingFocusRef\.current = null;\s*\}/,
    "a press outside the shell must drop the request through the pure predicate",
  );
  assert.match(
    effect,
    /document\.addEventListener\("pointerdown", onInteract, true\);\s*document\.addEventListener\("keydown", onInteract, true\);/,
    "pointer and key presses must both be watched",
  );
  assert.match(
    effect,
    /return \(\) => \{\s*document\.removeEventListener\("pointerdown", onInteract, true\);\s*document\.removeEventListener\("keydown", onInteract, true\);\s*\};/,
    "the cleanup must remove both listeners",
  );
  // The swap commit consumes the request in a layout effect, which runs
  // before this passive effect re-runs and finds nothing pending.
  assert.ok(
    pageTransition.indexOf("pendingFocusRef.current = null;\n    target?.focus({ preventScroll: true });") <
      pageTransition.lastIndexOf("useEffect(() => {\n    if (pendingFocusRef.current === null) {"),
    "the request must be consumed by the swap layout effect before the listener effect re-runs",
  );
});

test("a menu blur closes it only for a focus move that names an outside target", () => {
  const item = {};
  const outside = {};
  const wrapper = { contains: (node: object | null) => node === item };
  assert.equal(focusLeftMenu(wrapper as unknown as Node, item), false);
  assert.equal(focusLeftMenu(wrapper as unknown as Node, outside), true);
  // null: focus left the document (window switch) or the engine reports no
  // target for a programmatic move — never a Tab out.
  assert.equal(focusLeftMenu(wrapper as unknown as Node, null), false);
});

test("a pointer press keeps focus unless it lands on a menu item", () => {
  const item = { closest: (selector: string) => (selector === '[role="menuitem"]' ? {} : null) };
  const padding = { closest: () => null };
  assert.equal(menuPressKeepsFocus(padding as unknown as Element), true);
  assert.equal(menuPressKeepsFocus(null), true);
  assert.equal(menuPressKeepsFocus(item as unknown as Element), false);
});

test("the row focus hand-off picks the row after the removed run, else the one before", () => {
  // Row delete: the anchor goes with the removal, the following row takes
  // focus; at the list end the previous row does.
  assert.deepEqual(planRowFocus(["a", "b", "c"], "b", new Set(["b"])), {
    anchorId: "b",
    nextId: "c",
  });
  assert.deepEqual(planRowFocus(["a", "b", "c"], "c", new Set(["c"])), {
    anchorId: "c",
    nextId: "b",
  });
  assert.deepEqual(planRowFocus(["a"], "a", new Set(["a"])), {
    anchorId: "a",
    nextId: null,
  });
  // Row cancel: the row stays and swaps its controls, so the anchor is kept
  // for the commit to try first; the neighbour is only its fallback.
  assert.deepEqual(planRowFocus(["a", "b", "c"], "b", new Set(["b"])), {
    anchorId: "b",
    nextId: "c",
  });
  // A removal the DOM order does not know (the row left before arming)
  // leaves only the anchor.
  assert.deepEqual(planRowFocus(["a", "b"], "x", new Set(["x"])), {
    anchorId: "x",
    nextId: null,
  });
  // Selection delete removes non-adjacent rows: the first surviving row
  // after the run, skipping the other removed ones.
  assert.deepEqual(planRowFocus(["a", "b", "c", "d", "e"], "b", new Set(["b", "d"])), {
    anchorId: "b",
    nextId: "c",
  });
  assert.deepEqual(planRowFocus(["a", "b", "c"], "b", new Set(["b", "c"])), {
    anchorId: "b",
    nextId: "a",
  });
  assert.deepEqual(planRowFocus(["a", "b"], "a", new Set(["a", "b"])), {
    anchorId: "a",
    nextId: null,
  });
});

test("focus moves on only when the list change dropped it to body", () => {
  const body = stubNode(true);
  const sidebarButton = stubNode(true);
  assert.equal(focusDroppedByListChange(body, body), true);
  assert.equal(focusDroppedByListChange(null, body), true);
  assert.equal(focusDroppedByListChange(stubNode(false), body), true);
  assert.equal(focusDroppedByListChange(sidebarButton, body), false);
});

test("collapsing hands over focus from the children of either copy of the group", () => {
  // A focused control stub: its nearest `.q-children` ancestor and that
  // container's group root, as the live root or the exit copy renders them.
  const groupRoot = (key: string) => ({
    getAttribute: (name: string) => (name === "data-row-key" ? key : null),
  });
  const control = (key: string | null) =>
    ({
      closest: (selector: string) =>
        selector !== ".q-children" || key === null
          ? null
          : {
              closest: (inner: string) =>
                inner === "[data-row-key]" ? groupRoot(key) : null,
            },
    }) as unknown as Element;
  assert.equal(focusInGroupChildren(control("g"), "g"), true);
  assert.equal(focusInGroupChildren(control("other"), "g"), false, "a child of another group is left alone");
  assert.equal(focusInGroupChildren(control(null), "g"), false, "a control of the group head keeps its place");
  assert.equal(focusInGroupChildren(null, "g"), false);
});

test("a child's focus falls back to its group's expand button only without a live twin", () => {
  // The group moved to the failed section and was collapsed during the exit:
  // the live child is hidden, the exit copy is on its way out, the group
  // root is live: the group comes before any neighbour.
  assert.equal(groupExpandFallback({ rowKey: "c2", groupKey: "g" }, new Set(["g"])), "g");
  // A live twin (a button swap, a section move) keeps the first place.
  assert.equal(groupExpandFallback({ rowKey: "c2", groupKey: "g" }, new Set(["g", "c2"])), null);
  // The group left with its child: only the neighbours remain.
  assert.equal(groupExpandFallback({ rowKey: "c2", groupKey: "g" }, new Set()), null);
  assert.equal(groupExpandFallback({ rowKey: "c2", groupKey: "g" }, new Set(["c2"])), null, "a live twin without the group needs no fallback");
  // A top-level row has no group to fall back to.
  assert.equal(groupExpandFallback({ rowKey: "s1", groupKey: null }, new Set(["s1"])), null);
  assert.equal(groupExpandFallback({ rowKey: "s1", groupKey: null }, new Set()), null);
  // The group's own expand button record is a twin of the live root, not a
  // fallback: the same-action lookup finds the live button.
  assert.equal(groupExpandFallback({ rowKey: "g", groupKey: "g" }, new Set(["g"])), null);
});

test("a pending retry focus ends on any interaction or a focus loss and is then never taken", () => {
  // The modelled request: the retry arms the hand-off; each event that
  // reaches the listener either ends it or leaves it armed.
  const pendingAfter = (events: string[]) =>
    events.reduce((pending, type) => pending && !endsPendingFocus(type), true);
  for (const type of ["pointerdown", "keydown", "blur"]) {
    assert.equal(endsPendingFocus(type), true, `${type} is the user moving on`);
  }
  assert.equal(endsPendingFocus("keyup"), false, "a key released after the retry press is no takeover");
  const body = stubNode(true);
  const root = stubNode(true);
  const sidebarButton = stubNode(true);
  // Nothing happened: focus sits on the body (the alert with the retry
  // button left) and the settled request takes it; the document element
  // counts as nothing focused too.
  assert.equal(settledRequestTakesFocus(pendingAfter([]), true, body, body, root), true);
  assert.equal(settledRequestTakesFocus(pendingAfter([]), true, null, body, root), true);
  assert.equal(settledRequestTakesFocus(pendingAfter([]), true, root, body, root), true);
  // A pointer press, a key press or a window switch during the request:
  // dropped, and the settled request leaves focus on the body.
  for (const events of [["pointerdown"], ["keydown"], ["blur"]]) {
    assert.equal(settledRequestTakesFocus(pendingAfter(events), true, body, body, root), false);
  }
  // The window lost focus and the blur never arrived: the document check holds.
  assert.equal(settledRequestTakesFocus(true, false, body, body, root), false);
  // The user moved focus elsewhere (Tab to the sidebar): that choice wins.
  assert.equal(settledRequestTakesFocus(true, true, sidebarButton, body, root), false);
  assert.equal(settledRequestTakesFocus(false, true, body, body, root), false, "nothing pending");
});

test("history row actions that remove their opener arm the focus hand-off", () => {
  const historyPage = read("pages/HistoryPage.tsx");
  const effect = /useLayoutEffect\(\(\) => \{\s*if \(!rowFocus\) \{\s*return;\s*\}([\s\S]*?)\n  \}, \[rowFocus\]\);/.exec(
    historyPage,
  )?.[1];
  assert.ok(effect, "HistoryPage must consume the row focus hand-off in a layout effect");
  assert.match(
    effect,
    /setRowFocus\(null\);\s*if \(!focusDroppedByListChange\(document\.activeElement, document\.body\)\) \{\s*return;\s*\}\s*const target =\s*rowActionButton\(rowFocus\.anchorId\) \?\?\s*rowActionButton\(rowFocus\.nextId\) \?\?\s*titleRef\.current;\s*target\?\.focus\(\);/,
    "focus goes to the anchor row's button, else the neighbour's, else the title, and only when the change dropped it",
  );
  // The ids are read from the DOM before the removal commit and handed to
  // the pure planner together with the rows that commit takes out.
  assert.match(
    historyPage,
    /function armRowFocus\(anchorId: string, removedIds: ReadonlySet<string>\) \{[\s\S]*?querySelectorAll<HTMLElement>\("\.h-row\[data-id\]"\)[\s\S]*?setRowFocus\(planRowFocus\(rowIds, anchorId, removedIds\)\);/,
  );
  assert.match(
    historyPage,
    /\.h-actions button:not\(\[disabled\]\)/,
    "the target is the row's first enabled action button",
  );
  const slice = (start: string, end: string) => {
    const from = historyPage.indexOf(start);
    assert.notEqual(from, -1, `missing marker: ${start}`);
    const to = historyPage.indexOf(end, from);
    assert.notEqual(to, -1, `missing end marker: ${end}`);
    return historyPage.slice(from, to);
  };
  const cancel = slice("async function handleCancel(", "async function handleRetry(");
  assert.match(
    cancel,
    /armRowFocus\(id, new Set\(\[id\]\)\);\s*setAllJobs\(/,
    "a cancel arms the hand-off in the same batch as the row update",
  );
  const singleDelete = slice("async function applyDelete(", "async function undoDelete(");
  assert.match(
    singleDelete,
    /armRowFocus\(job\.id, new Set\(\[job\.id\]\)\);\s*setAllJobs\(/,
    "a row delete arms the hand-off in the same batch as the removal",
  );
  const batchDelete = slice("async function applyDeleteBatch(", "async function applyDeleteSelected(");
  assert.match(
    batchDelete,
    /armRowFocus\(batchId, new Set\(\[\.\.\.ids, batchId\]\)\);\s*setAllJobs\(/,
    "a batch delete covers its header row too: it leaves with its last rows",
  );
  const selectedDelete = slice("async function applyDeleteSelected(", "function renderByLine(");
  assert.match(
    selectedDelete,
    /armRowFocus\(jobs\[0\]\.id, ids\);\s*setAllJobs\(/,
    "a selection delete arms the hand-off: the emptied sel-bar takes its button with it",
  );
  assert.match(historyPage, /<h2 className="history-title" ref=\{titleRef\} tabIndex=\{-1\}>/);
  assert.match(historyPage, /<div className="history-page" ref=\{rootRef\}>/);
});
