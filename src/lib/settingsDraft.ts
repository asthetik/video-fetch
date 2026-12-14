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
