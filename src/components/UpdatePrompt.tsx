import { useLayoutEffect, useRef } from "react";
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
  const cardRef = useRef<HTMLDivElement>(null);
  const visible = status !== null && promptVisible(status, dismissedVersion);
  // Runs in a layout effect so the card's first painted frame already lifts
  // the bottom-anchored controls (batch bars, logs jump button) that read
  // `--update-prompt-offset`; a passive effect runs after paint and lets
  // them overlap the card for one frame. The mount/unmount event is sent
  // from the same effect: React has committed the card DOM by then (on
  // cleanup it has already removed the card), so listeners re-measure
  // against what they can query.
  useLayoutEffect(() => {
    if (!visible) {
      return;
    }
    const root = document.documentElement;
    const card = cardRef.current;
    const publishOffset = () => {
      const height = card
        ? Math.ceil(card.getBoundingClientRect().height)
        : 0;
      // The card sits 16px off the bottom edge; bottom-anchored controls add
      // this offset to their own bottom so a 12px gap clears the whole card.
      root.style.setProperty("--update-prompt-offset", `${height + 28}px`);
    };
    publishOffset();
    const observer =
      typeof ResizeObserver !== "undefined"
        ? new ResizeObserver(publishOffset)
        : null;
    if (card) {
      observer?.observe(card);
    }
    window.dispatchEvent(
      new CustomEvent<boolean>(UPDATE_PROMPT_CHANGE_EVENT, { detail: true }),
    );
    return () => {
      observer?.disconnect();
      root.style.removeProperty("--update-prompt-offset");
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
      ref={cardRef}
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
