import { isSourcePage } from "./sources.ts";

/**
 * Element that takes focus after an in-page navigation swapped `displayed`
 * into the page shell, so focus never falls to `<body>` when the trigger
 * unmounts or turns inert. A global page (history, logs) lands on its own
 * title: the first h1/h2 outside every inert subtree, made programmatically
 * focusable when the page does not do it itself, so screen readers announce
 * the page. A source page has no page title (its headings are result
 * cards), so the shell takes focus as the page landmark; Tab then continues
 * from the page's first control instead of restarting at the sidebar.
 */
export function pageFocusTarget(
  shell: HTMLElement,
  displayed: string,
): HTMLElement {
  if (isSourcePage(displayed)) {
    return shell;
  }
  const title = Array.from(shell.querySelectorAll<HTMLElement>("h1, h2")).find(
    (el) => el.closest("[inert]") === null,
  );
  if (!title) {
    return shell;
  }
  if (!title.hasAttribute("tabindex")) {
    title.tabIndex = -1;
  }
  return title;
}

/**
 * Pending focus request after the commit that last changed `page` or
 * `displayed`. Only a new request arms the page it navigates to, and only
 * when a swap follows (a link to the page already displayed swaps nothing,
 * so its trigger keeps focus). Without a new request, a request pending for
 * another page is dropped: the target moved on before the swap (a sidebar
 * click during the exit fade cancelled or retargeted the transition), and
 * the request must not fire on a later entry into the page it named.
 */
export function nextPendingFocus<Page extends string>(
  pending: Page | null,
  page: Page,
  displayed: Page,
  newRequest: boolean,
): Page | null {
  if (newRequest) {
    return page === displayed ? pending : page;
  }
  return pending !== null && pending !== page ? null : pending;
}

/**
 * Element to focus in the swap commit of a pending request, or null when
 * focus must stay where it is. The request exists because the trigger's
 * removal drops focus to `<body>`; focus the user moved out of the shell
 * during the exit fade (Tab, a pointer press on the sidebar) is that
 * user's choice and wins. Focus on body, on a node the swap disconnected,
 * or inside the leaving page means the swap owns the drop and the incoming
 * page takes it.
 */
export function swappedPageFocusTarget(
  pending: string | null,
  displayed: string,
  shell: HTMLElement | null,
  active: Element | null,
  body: Element | null,
): HTMLElement | null {
  if (shell === null || pending === null || pending !== displayed) {
    return null;
  }
  if (
    active !== null &&
    active.isConnected &&
    active !== body &&
    !shell.contains(active)
  ) {
    return null;
  }
  return pageFocusTarget(shell, displayed);
}

/**
 * Whether a pointer or key press during a pending focus request is the user
 * taking over: it lands outside the page shell (the sidebar, the prompt
 * card). WebKit does not focus a button on pointer click, so `activeElement`
 * cannot tell that press from the drop the swap owns; the press itself must
 * drop the request. A press inside the leaving page goes with the swap, so
 * the request stands. A missing target or shell protects nothing and counts
 * as outside.
 */
export function interactionOutsideShell(
  target: EventTarget | null,
  shell: HTMLElement | null,
): boolean {
  if (target === null || shell === null) {
    return true;
  }
  return !shell.contains(target as Node);
}

/**
 * Whether a `focusout` on a menu wrapper means focus left it. The event's
 * relatedTarget is the element taking focus; null means focus left the
 * document (a window switch) or the engine reports no target for a
 * programmatic move, neither of which is a Tab out — the outside-press and
 * Escape handlers close the menu for those.
 */
export function focusLeftMenu(
  wrapper: Node,
  relatedTarget: EventTarget | null,
): boolean {
  return relatedTarget !== null && !wrapper.contains(relatedTarget as Node);
}

/**
 * Whether a pointer press inside an open menu must keep focus where it is.
 * A press on anything but an item (the menu's padding, a separator) would
 * blur the focused item onto `<body>` or the nearest focusable ancestor,
 * which the wrapper's blur handler reads as focus leaving and closes the
 * menu before the click lands. Item presses keep the default so the pressed
 * item takes focus.
 */
export function menuPressKeepsFocus(target: Element | null): boolean {
  return target === null || target.closest('[role="menuitem"]') === null;
}

/** Rows to try after the history list commit that removed a dialog's opener. */
export interface RowFocusHandoff {
  /** Row the dialog was opened from: still in the list when a cancel only swapped its controls. */
  readonly anchorId: string;
  /** First row after the removed ones in DOM order, else the last one before them; null when nothing is left. */
  readonly nextId: string | null;
}

/**
 * Rows to try after the list commit that removes `removedIds`: the anchor
 * row when it survives (a cancel keeps the row and swaps its controls),
 * else the first row after the removed ones in DOM order, else the last one
 * before them. The caller falls back to the page title when neither row is
 * in the list.
 */
export function planRowFocus(
  rowIds: readonly string[],
  anchorId: string,
  removedIds: ReadonlySet<string>,
): RowFocusHandoff {
  const first = rowIds.findIndex((id) => removedIds.has(id));
  if (first === -1) {
    return { anchorId, nextId: null };
  }
  const after = rowIds.slice(first + 1).find((id) => !removedIds.has(id));
  if (after !== undefined) {
    return { anchorId, nextId: after };
  }
  const before = rowIds.slice(0, first).reverse().find((id) => !removedIds.has(id));
  return { anchorId, nextId: before ?? null };
}

/**
 * Whether a list commit that removed the focused element must move focus
 * on: focus sits on `<body>`, on nothing, or on a node the commit
 * disconnected. Focus anywhere else means the user moved it after the
 * dialog closed, and that choice wins.
 */
export function focusDroppedByListChange(
  active: Element | null,
  body: Element | null,
): boolean {
  return active === null || active === body || !active.isConnected;
}

/**
 * Whether the focused element sits among the children of the group
 * `groupKey`, in whichever copy renders them: the live root, or the exit
 * copy a section move leaves behind for its animation. Collapsing hides both,
 * so the live copy's expand button takes that focus before they go.
 */
export function focusInGroupChildren(
  active: Element | null,
  groupKey: string,
): boolean {
  const group = active
    ?.closest<HTMLElement>(".q-children")
    ?.closest<HTMLElement>("[data-row-key]");
  return group?.getAttribute("data-row-key") === groupKey;
}

/**
 * Key of the group row whose expand button takes a child row's focus before
 * any neighbour, or null when there is none: only a record taken inside a
 * group whose root is still live, and only when the row's own live twin is
 * no destination (removed, hidden under the collapsed group, or on its way
 * out). A live twin keeps the first place, so a button swap or a section
 * move still lands on the same row.
 */
export function groupExpandFallback(
  record: { readonly rowKey: string; readonly groupKey: string | null },
  liveKeys: { has(key: string): boolean },
): string | null {
  const { groupKey } = record;
  if (groupKey === null || !liveKeys.has(groupKey)) {
    return null;
  }
  return liveKeys.has(record.rowKey) ? null : groupKey;
}

/**
 * Whether an event arriving while a focus hand-off is pending ends it: a
 * pointer or key press anywhere, or the document losing focus (a window
 * switch), is the user doing something else, and the request's completion
 * must not pull focus back afterwards.
 */
export function endsPendingFocus(eventType: string): boolean {
  return (
    eventType === "pointerdown" ||
    eventType === "keydown" ||
    eventType === "blur"
  );
}

/**
 * Whether a settled request still takes the focus its retry armed: the
 * hand-off is pending, the document holds focus (a window switch the blur
 * listener missed must not draw focus into an unfocused window), and focus
 * sits on nothing (the alert holding the retry button left), so nothing else
 * took it meanwhile.
 */
export function settledRequestTakesFocus(
  pending: boolean,
  documentFocused: boolean,
  active: Element | null,
  body: Element | null,
  root: Element | null,
): boolean {
  if (!pending || !documentFocused) {
    return false;
  }
  return active === null || active === body || active === root;
}
