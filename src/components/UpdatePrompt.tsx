import { useEffect } from "react";
import { Download } from "lucide-react";
import { UPDATE_PROMPT_CHANGE_EVENT } from "../lib/backTop";
import { promptJobsWarning, promptVisible } from "../lib/updateUi";
import type { UpdateStatus } from "../types";

interface UpdatePromptProps {
  status: UpdateStatus | null;
  dismissedVersion: string | null;
  /** A modal owns the interaction layer (its mask already covers the card). */
  suppressed?: boolean;
  onLater: (version: string) => void;
  onInstall: (opener: HTMLElement) => void;
}

/**
 * Bottom-right "ready to install" card: shown once a verified package sits in
 * memory, until the user installs or dismisses this version.
 */
export function UpdatePrompt({
  status,
  dismissedVersion,
  suppressed = false,
  onLater,
  onInstall,
}: UpdatePromptProps) {
  const visible = status !== null && promptVisible(status, dismissedVersion);
  // Announced after commit so listeners re-measure while the card is in the
  // DOM (mount) and after it left (cleanup), matching what they can query.
  useEffect(() => {
    if (!visible) {
      return;
    }
    window.dispatchEvent(
      new CustomEvent<boolean>(UPDATE_PROMPT_CHANGE_EVENT, { detail: true }),
    );
    return () => {
      window.dispatchEvent(
        new CustomEvent<boolean>(UPDATE_PROMPT_CHANGE_EVENT, { detail: false }),
      );
    };
  }, [visible]);
  if (!status || !visible) {
    return null;
  }
  const version = status.availableVersion ?? "";
  const jobsWarning = promptJobsWarning(status.activeJobs);
  return (
    <div
      className="update-prompt"
      role="status"
      aria-live="polite"
      inert={suppressed || undefined}
      aria-hidden={suppressed || undefined}
    >
      <div className="up-head">
        <Download
          className="up-icon"
          size={16}
          strokeWidth={2}
          aria-hidden="true"
        />
        <div className="up-text">
          <div className="up-title">新版本 v{version} 已下载</div>
          <div className="up-body">重启应用以完成更新。</div>
          {jobsWarning ? <div className="up-warn">{jobsWarning}</div> : null}
        </div>
      </div>
      <div className="up-actions">
        <button
          type="button"
          className="btn btn-outline"
          onClick={() => onLater(version)}
        >
          稍后
        </button>
        <button
          type="button"
          className="btn btn-primary"
          onClick={(event) => onInstall(event.currentTarget)}
        >
          重启并安装
        </button>
      </div>
    </div>
  );
}
