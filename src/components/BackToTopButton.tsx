import { useEffect, useRef, useState } from "react";
import { ArrowUpToLine } from "lucide-react";
import {
  BACK_TOP_EDGE_OFFSET_PX,
  UPDATE_PROMPT_CHANGE_EVENT,
  backTopBottomPx,
  batchBarFor,
  promptCardFor,
  shouldShowBackTop,
} from "../lib/backTop";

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
 * Visibility follows the scroller's offset. While the sticky batch bar or the
 * update-ready prompt card shares the button's corner, the button lifts above
 * whichever visible obstruction measures higher — both real positions depend
 * on wrapping, scroller padding and warning lines, so a fixed offset would
 * overlap them. A bar scrolled off the viewport falls back to the default
 * corner, and lifts never push the button past the viewport top. The prompt
 * card can mount or resize while this effect runs, so a window event and the
 * shared ResizeObserver re-measure it.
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
    let prompt: HTMLElement | null = null;
    let observer: ResizeObserver | null = null;
    const update = () => {
      const bar = batchBarFor(button);
      const nextPrompt = promptCardFor();
      if (nextPrompt !== prompt) {
        if (prompt) observer?.unobserve(prompt);
        prompt = nextPrompt;
        if (prompt) observer?.observe(prompt);
      }
      const bottom = backTopBottomPx(window.innerHeight, [
        bar?.getBoundingClientRect(),
        prompt?.getBoundingClientRect(),
      ]);
      button.style.bottom =
        bottom > BACK_TOP_EDGE_OFFSET_PX ? `${bottom}px` : "";
      const nextVisible = shouldShowBackTop(scroller.scrollTop);
      if (!nextVisible && document.activeElement === button) {
        focusViewHeading(button);
      }
      setVisible(nextVisible);
    };
    if (typeof ResizeObserver !== "undefined") {
      observer = new ResizeObserver(update);
    }
    update();
    scroller.addEventListener("scroll", update, { passive: true });
    window.addEventListener("resize", update);
    window.addEventListener(UPDATE_PROMPT_CHANGE_EVENT, update);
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
      window.removeEventListener(UPDATE_PROMPT_CHANGE_EVENT, update);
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
