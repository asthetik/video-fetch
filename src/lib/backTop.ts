/** Scroller distance past which the floating back-to-top button appears. */
export const BACK_TOP_THRESHOLD_PX = 300;
/** Gap kept between the button and an obstruction (batch bar, prompt card). */
export const BATCH_BAR_GAP_PX = 12;
/** Default distance from the viewport's bottom-right corner. */
export const BACK_TOP_EDGE_OFFSET_PX = 16;
/**
 * Rendered height of the `.back-top` button (`btn-sm` line box, vertical
 * padding and border) kept inside the viewport when lifting above an
 * obstruction near the top edge.
 */
export const BACK_TOP_BUTTON_HEIGHT_PX = 30;
/** Minimum gap kept between the lifted button and the viewport's top edge. */
export const BACK_TOP_TOP_MARGIN_PX = 12;
/** Window event fired when the update-ready prompt card mounts or unmounts. */
export const UPDATE_PROMPT_CHANGE_EVENT = "videofetch:update-prompt-changed";

/** Whether a `.main` scroll offset is deep enough to offer back-to-top. */
export function shouldShowBackTop(scrollTop: number): boolean {
  return scrollTop > BACK_TOP_THRESHOLD_PX;
}

/**
 * Sticky batch bar belonging to the view that owns `button`. Each view kind
 * resolves only its own bar class so a nested list block cannot hand the
 * workbench the wrong bar.
 */
export function batchBarFor(button: Element): HTMLElement | null {
  const scope = button.closest(".bilibili-workbench, .space-list-block");
  if (!scope) {
    return null;
  }
  return scope.querySelector<HTMLElement>(
    scope.matches(".bilibili-workbench")
      ? ".bili-batch-bar"
      : ".space-batch-bar",
  );
}

/** The mounted update-ready prompt card, which shares the button's corner. */
export function promptCardFor(root: ParentNode = document): HTMLElement | null {
  return root.querySelector<HTMLElement>(".update-prompt");
}

/** Viewport-relative box of an element that can occupy the button's corner. */
export interface BackTopObstruction {
  readonly top: number;
  readonly height: number;
}

/**
 * Fixed-position `bottom` (px) that parks the button above every visible
 * obstruction sharing its corner (sticky batch bar, update prompt card).
 * Obstructions above the viewport (`top < 0`), zero-height boxes, and lifts
 * that would push the button past its top margin are skipped so the button
 * falls back to the default corner offset instead of leaving the viewport.
 */
export function backTopBottomPx(
  viewportHeight: number,
  obstructions: readonly (BackTopObstruction | null | undefined)[],
): number {
  const maxBottom = Math.max(
    BACK_TOP_EDGE_OFFSET_PX,
    Math.round(
      viewportHeight - BACK_TOP_BUTTON_HEIGHT_PX - BACK_TOP_TOP_MARGIN_PX,
    ),
  );
  let bottom = BACK_TOP_EDGE_OFFSET_PX;
  for (const rect of obstructions) {
    if (!rect || rect.height <= 0 || rect.top < 0) continue;
    const lifted = Math.round(viewportHeight - rect.top + BATCH_BAR_GAP_PX);
    if (lifted > maxBottom) continue;
    bottom = Math.max(bottom, lifted);
  }
  return bottom;
}

/**
 * Fixed-position `bottom` (px) for a sticky batch bar whose top edge is
 * `barTop`. While the bar is on screen the offset parks the button
 * `BATCH_BAR_GAP_PX` above it, measured rather than hard-coded; a bar scrolled
 * off the top, below the viewport, or too high to lift above leaves the
 * button at the default corner offset.
 */
export function liftedBottomPx(viewportHeight: number, barTop: number): number {
  return backTopBottomPx(viewportHeight, [{ top: barTop, height: 1 }]);
}
