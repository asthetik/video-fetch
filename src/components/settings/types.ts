import type { AppSettings } from "../../types";

export type SettingsSection =
  | "look"
  | "download"
  | "naming"
  | "login"
  | "about";

export interface SettingsModalState {
  open: boolean;
  section: SettingsSection;
}

export interface SettingsPatchOptions {
  debounce?: boolean;
}

export type SettingsPatch = (
  partial: Partial<AppSettings>,
  options?: SettingsPatchOptions,
) => void;
