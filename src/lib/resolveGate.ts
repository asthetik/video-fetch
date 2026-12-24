/**
 * Dedup gate for UrlBar's auto-resolve.
 *
 * Auto-resolve fires shortly after typing stops; blur/refocus churn (e.g.
 * focus leaving the input for the quality select) re-enters the same path
 * with an unchanged value. The gate skips those repeats by remembering the
 * URL of the last resolve that *succeeded*. A failed resolve is never
 * remembered: re-pasting the same link after an error must schedule a fresh
 * attempt instead of dead-ending the input. Clearing the input drops the
 * memory so the same link can resolve again.
 */

export interface ResolveGate {
  /** URL of the last resolve that succeeded ("" = none). */
  lastResolved: string;
}

export const EMPTY_RESOLVE_GATE: ResolveGate = { lastResolved: "" };

/**
 * Classify a (possibly unchanged) input value: whether to schedule a resolve
 * and which gate to keep afterwards. Empty input resets the gate; an
 * unchanged value equal to `lastResolved` or to the URL already resolving
 * (when `pendingUrl` is supplied) is skipped; anything else schedules and
 * leaves the gate for the outcome to update. A resolve still in flight for
 * the same URL must not be restarted: its partial result is already on screen.
 */
export function gateInputChange(
  gate: ResolveGate,
  nextUrl: string,
  pendingUrl: string | null = null,
): { schedule: boolean; gate: ResolveGate } {
  const trimmed = nextUrl.trim();
  if (!trimmed) {
    // Input cleared: drop the memory so a re-paste of the same URL works.
    return { schedule: false, gate: EMPTY_RESOLVE_GATE };
  }
  if (trimmed === gate.lastResolved || trimmed === pendingUrl) {
    return { schedule: false, gate };
  }
  // Do not remember the URL here: writing it before the outcome is known is
  // what used to turn a failed resolve into a dead-end input. Only
  // gateResolveOutcome() after a successful resolve may write it.
  return { schedule: true, gate };
}

/**
 * Record a resolve outcome: only a successful resolve is remembered, a
 * failure leaves the gate untouched (it never plants the failed URL).
 */
export function gateResolveOutcome(
  gate: ResolveGate,
  url: string,
  succeeded: boolean,
): ResolveGate {
  return succeeded ? { lastResolved: url.trim() } : gate;
}

/** What a skipped schedule must do about the screen. */
export type GateSkipAction = "none" | "rerun" | "discard";

/**
 * `gateInputChange` refused to schedule: the input is now empty or back to the
 * last successfully resolved URL. A resolve for another URL may still be in
 * flight — its result must not land on the card, and its outcome must not
 * overwrite the gate — and a failed or superseded attempt may have cleared
 * the remembered URL's card, in which case skipping would leave the input
 * with nothing displayed.
 *
 * - `none`: the display already matches (focus-churn skip), or the URL is the
 *   one currently resolving.
 * - `rerun`: resolve the remembered URL again; the parent bumps its request
 *   id, which discards the other attempt.
 * - `discard`: the input was cleared while a resolve is in flight; drop it
 *   without starting a new one.
 */
export function gateSkipAction(
  nextUrl: string,
  pendingUrl: string | null,
  resultShown: boolean,
): GateSkipAction {
  const trimmed = nextUrl.trim();
  if (!trimmed) {
    return pendingUrl === null ? "none" : "discard";
  }
  if (pendingUrl === trimmed) {
    return "none";
  }
  return resultShown ? "none" : "rerun";
}

/**
 * Whether a cancel-signal bump should clear an already scheduled debounce.
 * The timer records the signal value observed when it was scheduled; a newer
 * signal cancels only timers scheduled before it, so a cancel followed by an
 * edit (which schedules under the new signal) keeps its timer alive.
 */
export function shouldCancelPendingDebounce(
  scheduledSignal: number | undefined,
  cancelSignal: number,
): boolean {
  return scheduledSignal !== cancelSignal;
}
