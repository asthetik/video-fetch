export interface WorkbenchScrollGeometry {
  scrollTop: number;
  mainTop: number;
  mainClientTop: number;
  workbenchTop: number;
  workbenchBottom: number;
  headTop: number;
}

export interface WorkbenchGeometryInput {
  scrollTop: number;
  mainTop: number;
  mainClientTop: number;
  workbenchTop: number;
  workbenchBottom: number;
  headTop: number;
  pageShellTop: number | null;
}

/** The source page shell translates vertically during PageTransition. Its
 * transform shifts every child rect equally, so subtracting it before
 * comparing geometry keeps the sticky-header measurement stable mid-animation. */
export function pageShellTransformOffset(
  mainTop: number,
  mainClientTop: number,
  scrollTop: number,
  pageShellTop: number | null,
): number {
  if (pageShellTop === null) return 0;
  const contentOrigin = mainTop + mainClientTop - scrollTop;
  return pageShellTop - contentOrigin;
}

export function computeWorkbenchGeometry(
  input: WorkbenchGeometryInput,
): WorkbenchScrollGeometry {
  const transformOffset = pageShellTransformOffset(
    input.mainTop,
    input.mainClientTop,
    input.scrollTop,
    input.pageShellTop,
  );
  return {
    scrollTop: input.scrollTop,
    mainTop: input.mainTop,
    mainClientTop: input.mainClientTop,
    workbenchTop: input.workbenchTop - transformOffset,
    workbenchBottom: input.workbenchBottom - transformOffset,
    headTop: input.headTop - transformOffset,
  };
}

/** Distance past the workbench top before the sticky header is considered
 * scrolled-past and the back-to-top control appears. At exact alignment the
 * workbench is already "at the top", so the control stays hidden. */
export const WORKBENCH_STUCK_OFFSET_PX = 4;
export const WORKBENCH_STUCK_MIN_VISIBLE_PX = 80;

export function workbenchOffsetTop(
  mainTop: number,
  workbenchTop: number,
  scrollTop: number,
): number {
  return workbenchTop - mainTop + scrollTop;
}

export function isWorkbenchHeadStuck(
  geometry: WorkbenchScrollGeometry,
): boolean {
  // Compare against the scrollport's content edge, not the border box: a
  // future hairline border on .main must not break the pinned-header check.
  const scrollEdge = geometry.mainTop + geometry.mainClientTop;
  const offsetTop = workbenchOffsetTop(
    scrollEdge,
    geometry.workbenchTop,
    geometry.scrollTop,
  );
  return (
    geometry.scrollTop > offsetTop + WORKBENCH_STUCK_OFFSET_PX &&
    geometry.headTop <= scrollEdge + 1 &&
    geometry.headTop >= scrollEdge - 1 &&
    geometry.workbenchBottom > scrollEdge + WORKBENCH_STUCK_MIN_VISIBLE_PX
  );
}

export interface EscapeCloseContext {
  key: string;
  defaultPrevented: boolean;
  isComposing: boolean;
  collectionsActive: boolean;
  dialogOpen: boolean;
  appInert: boolean;
  blockedTarget: boolean;
}

/** WebKit fires the confirming keydown after compositionend, leaving
 * `isComposing` false while `keyCode` remains the IME sentinel 229. */
export function isImeComposing(
  event: Pick<KeyboardEvent, "isComposing" | "keyCode">,
): boolean {
  return event.isComposing || event.keyCode === 229;
}

export function shouldCloseWorkbenchOnEscape(
  context: EscapeCloseContext,
): boolean {
  return (
    context.key === "Escape" &&
    !context.defaultPrevented &&
    !context.isComposing &&
    context.collectionsActive &&
    !context.dialogOpen &&
    !context.appInert &&
    !context.blockedTarget
  );
}

const NON_TEXT_INPUT_TYPES = new Set([
  "checkbox",
  "radio",
  "button",
  "submit",
  "reset",
  "image",
  "file",
  "range",
  "color",
]);

/** Only text-entry inputs keep Esc from closing the workbench; checkboxes,
 * radios, and buttons are pointer/keyboard controls that should not trap it. */
export function inputTypeBlocksEscape(type: string | null | undefined): boolean {
  const normalized = (type ?? "").trim().toLowerCase() || "text";
  return !NON_TEXT_INPUT_TYPES.has(normalized);
}

export function isEscapeBlockedTarget(target: EventTarget | null): boolean {
  if (typeof Element === "undefined" || !(target instanceof Element)) {
    return false;
  }
  const input = target.closest("input");
  if (input && inputTypeBlocksEscape(input.getAttribute("type"))) {
    return true;
  }
  if (target.closest("textarea, select")) {
    return true;
  }
  if (target.closest('[role="dialog"][aria-modal="true"]')) {
    return true;
  }
  const editable = target.closest("[contenteditable]");
  if (!editable) {
    return false;
  }
  const value = (editable.getAttribute("contenteditable") ?? "")
    .trim()
    .toLowerCase();
  return value !== "false";
}

export interface ScrollToTarget {
  scrollTop: number;
  scrollTo?: (options: { top: number; behavior: ScrollBehavior }) => void;
}

export function scrollElementToTop(
  target: ScrollToTarget,
  top: number,
  smooth: boolean,
  reducedMotion: boolean,
): void {
  const nextTop = Math.max(0, top);
  if (!smooth || reducedMotion || typeof target.scrollTo !== "function") {
    target.scrollTop = nextTop;
    return;
  }
  target.scrollTo({ top: nextTop, behavior: "smooth" });
}

export function prefersReducedMotion(): boolean {
  return (
    typeof window !== "undefined" &&
    typeof window.matchMedia === "function" &&
    window.matchMedia("(prefers-reduced-motion: reduce)").matches
  );
}
