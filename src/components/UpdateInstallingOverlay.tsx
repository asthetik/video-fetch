import { useEffect, useRef } from "react";
import { Loader2 } from "lucide-react";
import { restorableFocusTarget } from "../lib/updateUi";

interface UpdateInstallingOverlayProps {
  visible: boolean;
}

/** Full-window overlay while the installer takes over and the app restarts. */
export function UpdateInstallingOverlay({
  visible,
}: UpdateInstallingOverlayProps) {
  const cardRef = useRef<HTMLDivElement>(null);
  // Move focus onto the alert dialog so keyboard users cannot tab back into
  // the (inert) app and screen readers announce the pending restart. A
  // document-level Tab trap keeps focus on the dialog even after a click off
  // the card. On a failed install the overlay unmounts: hand focus back to
  // the opener when it is still focusable, or to the sidebar 关于 entry when
  // the prompt or dialog that opened it unmounted.
  useEffect(() => {
    if (!visible) {
      return;
    }
    const previous =
      document.activeElement instanceof HTMLElement
        ? document.activeElement
        : null;
    cardRef.current?.focus();
    const keepFocus = (event: KeyboardEvent) => {
      // No tabbable controls live in the overlay: keep Tab on the dialog so
      // focus cannot escape to toasts or browser chrome mid-install.
      if (event.key === "Tab") {
        event.preventDefault();
        cardRef.current?.focus();
      }
    };
    document.addEventListener("keydown", keepFocus, true);
    return () => {
      document.removeEventListener("keydown", keepFocus, true);
      restorableFocusTarget(previous, document, () =>
        document.querySelector<HTMLElement>('[data-nav="about"]'),
      )?.focus();
    };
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
