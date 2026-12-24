import { useCallback, useEffect, useRef, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { toast } from "sonner";
import { api } from "../lib/tauri";
import { toErrorMessage } from "../lib/asyncAction";
import { createListenerBag } from "../lib/listenerBag";
import { UPDATE_STATUS_EVENT } from "../lib/updateUi";
import type { InstallOutcome, UpdateStatus } from "../types";

export interface UpdateController {
  /** Latest snapshot; null until the first status fetch resolves. */
  status: UpdateStatus | null;
  /** Manual check; failures toast and also land in `status.errorKind`. */
  check: () => Promise<void>;
  /** Start the background download (no-op while already downloading). */
  download: () => Promise<void>;
  /** Cancel an in-flight download or drop a ready package. */
  discard: () => Promise<void>;
  /** Request install and restart; resolves with the backend's gate outcome. */
  install: (force: boolean) => Promise<InstallOutcome>;
  /** Re-fetch the snapshot (used to refresh `activeJobs` while prompting). */
  refresh: () => Promise<void>;
}

/**
 * Update state for the whole app: one fetch on mount, then the backend's
 * `update://status` events drive the state. Responses that resolve after a
 * newer event captured a fresher snapshot are dropped.
 */
export function useUpdateStatus(): UpdateController {
  const [status, setStatus] = useState<UpdateStatus | null>(null);
  // Snapshots carry a backend revision taken under the state lock; events
  // and IPC responses can arrive out of order across worker threads, so an
  // older snapshot must never roll the UI back.
  const lastRevisionRef = useRef(-1);
  const applyStatus = useCallback((next: UpdateStatus) => {
    if (next.revision < lastRevisionRef.current) {
      return;
    }
    lastRevisionRef.current = next.revision;
    setStatus(next);
  }, []);

  const refresh = useCallback(async () => {
    try {
      const next = await api.getUpdateStatus();
      applyStatus(next);
    } catch {
      // Best-effort: the card keeps its current copy and events still land.
    }
  }, [applyStatus]);

  useEffect(() => {
    let cancelled = false;
    const bag = createListenerBag();
    listen<UpdateStatus>(UPDATE_STATUS_EVENT, (event) => {
      if (cancelled) return;
      applyStatus(event.payload);
    })
      .then((unlisten) => bag.track(unlisten))
      .catch((err) => {
        console.error("监听更新状态失败:", err);
      });
    void refresh();
    return () => {
      cancelled = true;
      bag.dispose();
    };
  }, [applyStatus, refresh]);

  const runAndApply = useCallback(
    async (call: () => Promise<UpdateStatus>) => {
      const next = await call();
      applyStatus(next);
    },
    [applyStatus],
  );

  const check = useCallback(async () => {
    try {
      await runAndApply(() => api.checkUpdate());
    } catch (err) {
      toast.error("检查更新失败", { description: toErrorMessage(err) });
      void refresh();
    }
  }, [refresh, runAndApply]);

  const download = useCallback(async () => {
    try {
      await runAndApply(() => api.startUpdateDownload());
    } catch (err) {
      toast.error("下载更新失败", { description: toErrorMessage(err) });
      void refresh();
    }
  }, [refresh, runAndApply]);

  const discard = useCallback(async () => {
    try {
      await runAndApply(() => api.discardUpdate());
    } catch (err) {
      toast.error("取消更新失败", { description: toErrorMessage(err) });
      void refresh();
    }
  }, [refresh, runAndApply]);

  const install = useCallback(
    (force: boolean) => api.installUpdate(force),
    [],
  );

  return { status, check, download, discard, install, refresh };
}
