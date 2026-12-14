import type { ReactNode } from "react";
import type { LoadState } from "../../lib/asyncAction";
import type { AppSettings } from "../../types";

interface SettingsGateProps {
  state: LoadState<AppSettings>;
  onRetry: () => void;
  children: (settings: AppSettings) => ReactNode;
}

/** Renders settings-backed section content once the shared draft has loaded,
 * with the persistent retryable error state when loading failed. */
export function SettingsGate({ state, onRetry, children }: SettingsGateProps) {
  if (state.status === "error") {
    return (
      <div className="settings-load-error">
        <p className="url-hint error">设置加载失败：{state.message}</p>
        <button type="button" className="btn btn-outline" onClick={onRetry}>
          重试
        </button>
      </div>
    );
  }
  if (state.status !== "ready") {
    return <p className="queue-empty">加载设置中…</p>;
  }
  return <>{children(state.data)}</>;
}
