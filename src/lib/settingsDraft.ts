import type { AppSettings } from "../types";

/** Merge a partial settings edit into the latest draft. The settings modal
 * keeps one draft across all sections, so every patch must build on the
 * current value rather than a snapshot captured when the section rendered. */
export function mergeSettingsPatch(
  current: AppSettings,
  partial: Partial<AppSettings>,
): AppSettings {
  return { ...current, ...partial };
}

/**
 * `snapshot` with every value of the refused write `written` that it still
 * carries restored to `saved`, or null when it carries none.
 *
 * A refused snapshot must not stay the draft nor leave in a later write: every
 * later patch would merge onto the refused value and be refused again, while
 * the fields show a value that is not in effect. Only the fields the refused
 * write changed are restored, and only where `snapshot` still shows the
 * refused value: a field edited since that write went out keeps its newer
 * value, so an edit made while the write was pending is settled by its own
 * write instead of being rolled back with the refused one.
 */
export function snapshotAfterRefusedWrite(
  snapshot: AppSettings,
  written: AppSettings,
  saved: AppSettings,
): AppSettings | null {
  const restored: AppSettings = { ...snapshot };
  // Indexed writes need the field union; `restored` keeps every field.
  const fields: Record<keyof AppSettings, AppSettings[keyof AppSettings]> = restored;
  let refused = false;
  for (const key of Object.keys(written) as (keyof AppSettings)[]) {
    if (written[key] !== saved[key] && snapshot[key] === written[key]) {
      fields[key] = saved[key];
      refused = true;
    }
  }
  return refused ? restored : null;
}
