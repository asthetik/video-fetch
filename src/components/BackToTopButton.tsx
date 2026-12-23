import { useEffect, useRef, useState } from "react";
import { ArrowUpToLine } from "lucide-react";

/** Scroller distance past which the floating button appears. */
export const BACK_TOP_THRESHOLD_PX = 300;
/** Gap kept between the button and a sticky batch bar beneath it. */
const BATCH_BAR_GAP_PX = 12;
const EDGE_OFFSET_PX = 16;

/**
 * Floating「回到顶部」button for a scrolling `.main` view, using the same
 * button anatomy as the logs page's「回到底部」. It resolves the scroller from
 * its own DOM ancestry (`closest(".main")`), so it must be rendered inside the
 * source view; inactive source pages hide it through their ancestor.
 *
 * Visibility follows the scroller's offset. When the sticky batch bar is on
 * screen, the button lifts above the bar's measured top edge — the bar's real
 * position depends on the scroller's bottom padding and any wrapping, so a
 * fixed offset would overlap it.
 */
export function BackToTopButton({
  active = true,
  lifted = false,
}: {
  active?: boolean;
  lifted?: boolean;
}) {
  const buttonRef = useRef<HTMLButtonElement>(null);
  const [visible, setVisible] = useState(false);

  useEffect(() => {
    if (!active) {
      setVisible(false);
      return;
    }
    const button = buttonRef.current;
    const scroller = button?.closest<HTMLElement>(".main");
    if (!button || !scroller) {
      return;
    }
    const update = () => {
      const bar = button
        .closest(".space-list-block")
        ?.querySelector<HTMLElement>(".space-batch-bar");
      if (bar) {
        const barTop = bar.getBoundingClientRect().top;
        button.style.bottom = `${Math.max(
          EDGE_OFFSET_PX,
          Math.round(window.innerHeight - barTop + BATCH_BAR_GAP_PX),
        )}px`;
      } else {
        button.style.bottom = "";
      }
      setVisible(scroller.scrollTop > BACK_TOP_THRESHOLD_PX);
    };
    update();
    scroller.addEventListener("scroll", update, { passive: true });
    window.addEventListener("resize", update);
    const observer =
      typeof ResizeObserver !== "undefined" ? new ResizeObserver(update) : null;
    observer?.observe(scroller);
    return () => {
      scroller.removeEventListener("scroll", update);
      window.removeEventListener("resize", update);
      observer?.disconnect();
    };
  }, [active, lifted]);

  function scrollToTop() {
    const scroller = buttonRef.current?.closest<HTMLElement>(".main");
    if (!scroller) {
      return;
    }
    const reduce =
      window.matchMedia?.("(prefers-reduced-motion: reduce)").matches ?? false;
    scroller.scrollTo({ top: 0, behavior: reduce ? "auto" : "smooth" });
  }

  return (
    <button
      ref={buttonRef}
      type="button"
      className={`btn btn-sm back-top${lifted ? " lifted" : ""}`}
      data-action="youtube-back-top"
      aria-label="回到顶部"
      hidden={!visible}
      onClick={scrollToTop}
    >
      <ArrowUpToLine size={14} strokeWidth={2} aria-hidden="true" />
      回到顶部
    </button>
  );
}
