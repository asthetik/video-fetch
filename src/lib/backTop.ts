/** Scroller distance past which the floating back-to-top button appears. */
export const BACK_TOP_THRESHOLD_PX = 300;
/** Gap kept between the button and a sticky batch bar beneath it. */
export const BATCH_BAR_GAP_PX = 12;
/** Default distance from the viewport's bottom-right corner. */
export const BACK_TOP_EDGE_OFFSET_PX = 16;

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

/**
 * Fixed-position `bottom` (px) that parks the button `BATCH_BAR_GAP_PX`
 * above a sticky batch bar's measured top edge. The bar's height and top edge
 * vary with wrapping and scroller padding, so the offset is measured rather
 * than hard-coded; the result never drops below the default corner offset.
 */
export function liftedBottomPx(viewportHeight: number, barTop: number): number {
  return Math.max(
    BACK_TOP_EDGE_OFFSET_PX,
    Math.round(viewportHeight - barTop + BATCH_BAR_GAP_PX),
  );
}
