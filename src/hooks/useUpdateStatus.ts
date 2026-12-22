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
  // Monotonic ticket: every applied event bumps it, so an IPC response that
  // was in flight when a newer event arrived cannot roll the state back.
  const ticketRef = useRef(0);

  const refresh = useCallback(async () => {
    const ticket = ++ticketRef.current;
    try {
      const next = await api.getUpdateStatus();
      if (ticket === ticketRef.current) {
        setStatus(next);
      }
    } catch {
      // Best-effort: the card keeps its current copy and events still land.
    }
  }, []);

  useEffect(() => {
    let cancelled = false;
    const bag = createListenerBag();
    listen<UpdateStatus>(UPDATE_STATUS_EVENT, (event) => {
      if (cancelled) return;
      ticketRef.current += 1;
      setStatus(event.payload);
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
  }, [refresh]);

  const runAndApply = useCallback(
    async (call: () => Promise<UpdateStatus>) => {
      const ticket = ++ticketRef.current;
      const next = await call();
      if (ticket === ticketRef.current) {
        setStatus(next);
      }
    },
    [],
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

  const install = useCallback(
    (force: boolean) => api.installUpdate(force),
    [],
  );

  return { status, check, download, install, refresh };
}
