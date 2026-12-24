import { useEffect, useRef, type RefObject } from "react";
import { isImeComposing } from "./bilibiliScroll";

/** Move focus into an open modal panel, keep Tab cycling inside it and route
 * Escape to `onEscape` while the modal is open (only the topmost entry does),
 * and restore focus to the previously focused element when the modal closes. */
const FOCUSABLE_SELECTOR = [
  "a[href]",
  "button:not([disabled])",
  "input:not([disabled])",
  "select:not([disabled])",
  "textarea:not([disabled])",
  "summary",
  "[tabindex]:not([tabindex='-1'])",
].join(",");

// Open modals share one capture-phase document listener each; the module-level
// stack makes only the topmost entry trap Tab and restore its opener, so a
// nested ConfirmDialog/LogoutConfirmDialog does not fight the settings modal
// underneath and closing it returns focus to the outer panel's control.
const modalStack: symbol[] = [];
const modalPanels = new Map<symbol, HTMLElement | null>();

/** True when `panel` owns the topmost open modal. Escape handlers and nested
 * dialogs use this so only the top layer consumes the key. */
export function isTopModal(panel: HTMLElement | null): boolean {
  if (!panel) {
    return false;
  }
  const top = modalStack[modalStack.length - 1];
  return top !== undefined && modalPanels.get(top) === panel;
}

export function useModalFocus(
  open: boolean,
  panelRef: RefObject<HTMLElement | null>,
  opener?: HTMLElement | null,
  onEscape?: () => void,
) {
  const previousRef = useRef<HTMLElement | null>(null);
  const restoreTokenRef = useRef(0);
  // The capture listener is installed once per open; read the latest callback
  // through a ref so changing callbacks (busy toggles) never tear down the
  // effect and its focus restore.
  const onEscapeRef = useRef(onEscape);
  onEscapeRef.current = onEscape;

  useEffect(() => {
    if (!open) {
      return;
    }
    restoreTokenRef.current += 1;
    const restoreToken = restoreTokenRef.current;
    const entry = Symbol("modal");
    modalPanels.set(entry, panelRef.current);
    modalStack.push(entry);
    const isTop = () => modalStack[modalStack.length - 1] === entry;
    const active =
      document.activeElement instanceof HTMLElement
        ? document.activeElement
        : null;
    // An explicit opener comes from the click that opened the dialog: the
    // same commit may make .app inert, which blurs the trigger before this
    // passive effect runs. Without one (nested dialogs, confirmations) fall
    // back to the focused element — StrictMode re-runs effects without
    // unmounting the DOM, so the second setup sees the panel itself already
    // focused and must keep the opener captured by the first setup.
    if (opener && opener.isConnected) {
      previousRef.current = opener;
    } else if (active && !panelRef.current?.contains(active)) {
      previousRef.current = active;
    }
    panelRef.current?.focus();
    // Tab is trapped inside the modal while it is open: a modal is a focus
    // boundary — letting focus escape behind the backdrop leaves keyboard
    // users operating an invisible page. The listener rides on document in
    // the capture phase: a busy dialog disables the focused button and the
    // browser drops focus onto body; worse, the dialog backdrops stop
    // keydown propagation while it bubbles up through React's portal
    // delegation on document.body, so a bubbling document listener would
    // never see the event at all. Focus outside the panel (body, or the
    // tabIndex=-1 panel itself) counts as index -1, so Tab pulls it back to
    // the first control and Shift+Tab to the last. Both ends wrap.
    const onKeyDown = (e: KeyboardEvent) => {
      if (!isTop()) {
        return;
      }
      // A key that cancels an IME candidate belongs to the input, not the
      // dialog: WebKit reports that Escape with keyCode 229 after
      // compositionend (isComposing false), and closing here would discard
      // the uncommitted text.
      if (isImeComposing(e)) {
        return;
      }
      // Escape rides on this document capture listener rather than each
      // portal's React onKeyDown: a focused control that disables or unmounts
      // drops focus to document.body, where the event no longer flows through
      // the portal's React tree. Only the top modal consumes it; a callback
      // that declines while busy still consumes so a nested dialog underneath
      // stays open.
      if (e.key === "Escape") {
        const handler = onEscapeRef.current;
        if (handler) {
          e.preventDefault();
          e.stopPropagation();
          handler();
        }
        return;
      }
      if (e.key !== "Tab") {
        return;
      }
      const panel = panelRef.current as HTMLElement | null;
      if (!panel) {
        return;
      }
      const focusables = Array.from(
        panel.querySelectorAll<HTMLElement>(FOCUSABLE_SELECTOR),
      ).filter((el) => el.offsetParent !== null);
      if (focusables.length === 0) {
        // A busy modal can have every control disabled; pin focus on the
        // panel itself instead of letting Tab traverse the hidden page.
        panel.focus();
        e.preventDefault();
        return;
      }
      const current = document.activeElement;
      const index =
        current instanceof HTMLElement && panel.contains(current)
          ? focusables.indexOf(current)
          : -1;
      const next = e.shiftKey
        ? focusables[(index <= 0 ? focusables.length : index) - 1]
        : focusables[(index + 1) % focusables.length];
      next.focus();
      e.preventDefault();
    };
    // Capture phase only: bubbling Tab is stopped at the backdrop before it
    // can reach a document-level bubble listener.
    document.addEventListener("keydown", onKeyDown, true);
    return () => {
      document.removeEventListener("keydown", onKeyDown, true);
      const wasTop = isTop();
      const index = modalStack.indexOf(entry);
      if (index !== -1) {
        modalStack.splice(index, 1);
      }
      modalPanels.delete(entry);
      const previous = previousRef.current;
      // Only the topmost modal hands focus back: a nested dialog closing
      // returns to the control inside the outer modal, while an outer modal
      // unmounting with a child open must not steal focus for a removed node.
      if (wasTop && previous && previous.isConnected) {
        // Restore after the closing commit: .app drops inert in that same
        // commit, and calling focus() inside an inert subtree fails
        // silently. The token also keeps StrictMode's simulated mount
        // cleanup from restoring focus while the modal is still open.
        queueMicrotask(() => {
          if (restoreTokenRef.current !== restoreToken) {
            return;
          }
          // A tab switch can also have hidden the trigger (hidden+inert home
          // subtree) while the dialog was open; restoring focus there would
          // fail silently and leave it on body.
          if (
            previous.isConnected &&
            previous.offsetParent !== null &&
            !previous.closest("[inert]")
          ) {
            previous.focus();
          }
        });
      }
    };
  }, [open, panelRef, opener]);
}
