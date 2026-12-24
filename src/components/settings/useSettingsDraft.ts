import { useCallback, useEffect, useRef, useState } from "react";
import { toast } from "sonner";
import { api } from "../../lib/tauri";
import {
  toErrorMessage,
  toLoadState,
  type LoadState,
} from "../../lib/asyncAction";
import { mergeSettingsPatch } from "../../lib/settingsDraft";
import { validateFilenameTemplate } from "../../lib/namingTemplate";
import type { AppSettings } from "../../types";
import type { SettingsPatch, SettingsPatchOptions } from "./types";

const AUTOSAVE_DEBOUNCE_MS = 400;

// All settings writes go through one module-level promise tail. The modal
// body unmounts on close; its flush save and the next open's getSettings can
// otherwise race, and two overlapping saveSettings calls could land out of
// order with the older snapshot winning.
let settingsWriteTail: Promise<void> = Promise.resolve();

/** Resolves once every queued settings write — including the unmount flush —
 * has settled. Surfaces mirroring settings read after this. */
export function whenSettingsWritesSettled(): Promise<void> {
  return settingsWriteTail;
}

export interface SettingsDraftController {
  state: LoadState<AppSettings>;
  saveDirNotice: string | null;
  patch: SettingsPatch;
  reload: () => Promise<void>;
}

/** Single settings draft shared by every section of the settings modal.
 * Instantiated once in SettingsModal so switching sections neither flushes the
 * pending debounce nor lets two sections overwrite each other's edits. */
export function useSettingsDraft(): SettingsDraftController {
  const [settingsState, setSettingsState] = useState<LoadState<AppSettings>>({
    status: "loading",
  });
  const settings = settingsState.status === "ready" ? settingsState.data : null;
  // Session notice from the backend: set when the configured save directory
  // was unusable at startup and downloads fell back to app data. Mirrors the
  // startup toast in App.tsx, which is easy to miss; the row hint below stays
  // up for the whole session so the condition stays discoverable.
  const [saveDirNotice, setSaveDirNotice] = useState<string | null>(null);

  const debounceTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const pendingSettingsRef = useRef<AppSettings | null>(null);
  const draftRef = useRef<AppSettings | null>(null);
  const loadSeqRef = useRef(0);
  const mountedRef = useRef(true);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  const persist = useCallback((next: AppSettings): Promise<void> => {
    const write = settingsWriteTail.then(() => api.saveSettings(next));
    settingsWriteTail = write.catch((err) => {
      toast.error(`无法保存设置：${toErrorMessage(err)}`);
    });
    return settingsWriteTail;
  }, []);

  const loadSettings = useCallback(async () => {
    const seq = ++loadSeqRef.current;
    setSettingsState({ status: "loading" });
    // Wait for the previous modal session's flush (if any) so this load
    // cannot read a stale snapshot and let the next patch clobber the edit.
    await settingsWriteTail;
    if (seq !== loadSeqRef.current || !mountedRef.current) {
      return;
    }
    const next = await toLoadState(() => api.getSettings());
    if (seq !== loadSeqRef.current || !mountedRef.current) {
      return;
    }
    if (next.status === "ready") {
      draftRef.current = next.data;
    } else {
      draftRef.current = null;
    }
    setSettingsState(next);
  }, []);

  useEffect(() => {
    void loadSettings();
  }, [loadSettings]);

  useEffect(() => {
    // Re-derived on every save-dir change: the backend gates the notice on
    // the session fallback still being active, so picking a working
    // directory clears the hint instead of leaving it claiming app-data for
    // the rest of the session.
    let cancelled = false;
    api
      .getSaveDirNotice()
      .then((notice) => {
        if (!cancelled) {
          setSaveDirNotice(notice);
        }
      })
      .catch(() => {
        // A notice read failure must never break the settings modal; the row
        // just shows no hint.
      });
    return () => {
      cancelled = true;
    };
  }, [settings?.save_dir]);

  useEffect(() => {
    return () => {
      if (debounceTimerRef.current !== null) {
        clearTimeout(debounceTimerRef.current);
        debounceTimerRef.current = null;
      }
      const pending = pendingSettingsRef.current;
      if (pending) {
        pendingSettingsRef.current = null;
        // Queue the flush behind any persist still in the tail: firing it
        // eagerly could let an older write land after it and win.
        const flush = settingsWriteTail.then(() => api.saveSettings(pending));
        settingsWriteTail = flush.catch((err) => {
          // Unmount: cannot setState, but the toast is app-global and the
          // user must know the last change did not persist.
          toast.error(`无法保存设置：${toErrorMessage(err)}`);
        });
      }
    };
  }, []);

  function patch(partial: Partial<AppSettings>, options?: SettingsPatchOptions) {
    if (
      partial.filename_template !== undefined &&
      validateFilenameTemplate(partial.filename_template) !== null
    ) {
      // Invalid intermediate templates must stay out of the draft and the
      // save queue: save_settings rejects them and toasts on every pause.
      return;
    }
    const current = draftRef.current;
    if (!current) {
      return;
    }
    const next = mergeSettingsPatch(current, partial);
    draftRef.current = next;
    setSettingsState({ status: "ready", data: next });
    pendingSettingsRef.current = next;
    if (options?.debounce) {
      if (debounceTimerRef.current !== null) {
        clearTimeout(debounceTimerRef.current);
      }
      debounceTimerRef.current = setTimeout(() => {
        debounceTimerRef.current = null;
        const latest = pendingSettingsRef.current;
        if (latest) {
          pendingSettingsRef.current = null;
          void persist(latest);
        }
      }, AUTOSAVE_DEBOUNCE_MS);
    } else {
      if (debounceTimerRef.current !== null) {
        clearTimeout(debounceTimerRef.current);
        debounceTimerRef.current = null;
      }
      pendingSettingsRef.current = null;
      void persist(next);
    }
  }

  return {
    state: settingsState,
    saveDirNotice,
    patch,
    reload: loadSettings,
  };
}
