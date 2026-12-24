import { useEffect, useRef, useState } from "react";
import { ArrowUpToLine } from "lucide-react";
import { batchBarFor, liftedBottomPx, shouldShowBackTop } from "../lib/backTop";

function focusViewHeading(button: HTMLButtonElement): void {
  const scope = button.closest<HTMLElement>(
    ".bilibili-workbench, .space-list-block",
  );
  const heading =
    scope?.querySelector<HTMLElement>(
      ".bili-wb-title, .space-header .page-title",
    ) ??
    scope?.querySelector<HTMLElement>(".page-title") ??
    scope;
  if (!heading) {
    return;
  }
  if (!heading.hasAttribute("tabindex")) {
    heading.tabIndex = -1;
  }
  heading.focus({ preventScroll: true });
}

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
 *
 * Hiding the button while it owns focus would drop focus to `<body>`; the
 * view's heading takes focus instead so keyboard users land at the top of the
 * list they returned to.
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
      const bar = batchBarFor(button);
      button.style.bottom = bar
        ? `${liftedBottomPx(window.innerHeight, bar.getBoundingClientRect().top)}px`
        : "";
      const nextVisible = shouldShowBackTop(scroller.scrollTop);
      if (!nextVisible && document.activeElement === button) {
        focusViewHeading(button);
      }
      setVisible(nextVisible);
    };
    update();
    scroller.addEventListener("scroll", update, { passive: true });
    window.addEventListener("resize", update);
    const observer =
      typeof ResizeObserver !== "undefined" ? new ResizeObserver(update) : null;
    observer?.observe(scroller);
    // The bar can grow or wrap while the button stays lifted (selecting more
    // items does not re-run this effect), so observe its box too.
    const bar = batchBarFor(button);
    if (bar) {
      observer?.observe(bar);
    }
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
      data-action="back-top"
      aria-label="回到顶部"
      hidden={!visible}
      onClick={scrollToTop}
    >
      <ArrowUpToLine size={14} strokeWidth={2} aria-hidden="true" />
      回到顶部
    </button>
  );
}
