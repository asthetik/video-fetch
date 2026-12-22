import { useEffect, useRef } from "react";
import { Loader2 } from "lucide-react";

interface UpdateInstallingOverlayProps {
  visible: boolean;
}

/** Full-window overlay while the installer takes over and the app restarts. */
export function UpdateInstallingOverlay({
  visible,
}: UpdateInstallingOverlayProps) {
  const cardRef = useRef<HTMLDivElement>(null);
  // Move focus onto the alert dialog so keyboard users cannot tab back into
  // the (inert) app and screen readers announce the pending restart.
  useEffect(() => {
    if (visible) {
      cardRef.current?.focus();
    }
  }, [visible]);
  if (!visible) {
    return null;
  }
  return (
    <div className="update-installing">
      <div
        className="update-installing-card"
        role="alertdialog"
        aria-modal="true"
        aria-label="正在重启并安装更新"
        tabIndex={-1}
        ref={cardRef}
      >
        <Loader2
          className="update-spin update-installing-icon"
          size={26}
          strokeWidth={2}
          aria-hidden="true"
        />
        <div className="update-installing-title">正在重启并安装更新…</div>
        <div className="update-installing-desc">
          应用即将关闭，完成后会自动重新打开。
        </div>
      </div>
    </div>
  );
}
