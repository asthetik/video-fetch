import { BACK_TOP_BUTTON_HEIGHT_PX, BATCH_BAR_GAP_PX } from "./backTop.ts";

/** Rendered height of a batch bar that fits its CSS spacer (`.bili-batch-spacer`). */
export const BATCH_BAR_SPACER_PX = 57;

/**
 * Bottom offset (px) a bottom-right toast needs above the update prompt so it
 * clears the tallest batch bar on screen, the gap where the back-to-top
 * button parks above the bar, the lifted button and a gap of its own. The
 * heights are the rendered bars' boxes: a wrapped limit notice makes a bar
 * taller than its spacer, and a bar in a hidden source panel reports 0 and is
 * ignored. With no bar on screen the reserve for the spacer height keeps the
 * corner clear for a bar that mounts later.
 */
export function toastCornerReserve(barHeights: readonly number[]): number {
  const tallest = barHeights.reduce((max, height) => (height > max ? height : max), 0);
  const bar = tallest > 0 ? Math.ceil(tallest) : BATCH_BAR_SPACER_PX;
  return bar + BATCH_BAR_GAP_PX + BACK_TOP_BUTTON_HEIGHT_PX + BATCH_BAR_GAP_PX;
}
