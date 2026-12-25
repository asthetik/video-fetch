// src/components/PageTransition.tsx
import {
  Fragment,
  createContext,
  useCallback,
  useContext,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
  type ReactNode,
} from "react";
import { motion, useReducedMotion } from "motion/react";
import {
  interactionOutsideShell,
  nextPendingFocus,
  swappedPageFocusTarget,
} from "../lib/pageFocus";
import {
  SOURCE_IDS,
  isSourcePage,
  type EnabledSourceId,
  type SourceId,
} from "../lib/sources";

export { SOURCE_IDS, isSourcePage };
export type { SourceId };
export type GlobalPage = "history" | "logs";
export type AppPage = EnabledSourceId | GlobalPage;

const EXIT_S = 0.15;
const ENTER_S = 0.2;

const PAGE_CONTENT_READY_NOOP = () => {};

const PageContentReadyContext = createContext<(() => void) | null>(null);

/**
 * Signal that the displayed page finished the async content commit it mounts
 * with (e.g. HistoryPage's list), so a saved scroll offset clamped by the
 * first short frame can be applied. No-op outside the page transition.
 */
export function usePageContentReady(): () => void {
  return useContext(PageContentReadyContext) ?? PAGE_CONTENT_READY_NOOP;
}

interface PageTransitionProps {
  page: AppPage;
  /**
   * Increments when the navigation came from an in-page link whose trigger
   * unmounts or turns inert with the swap (which drops focus to body): the
   * swapped-in page then takes focus before its first paint. Left unchanged
   * by sidebar navigation, where focus stays on the nav button.
   */
  focusRequest?: number;
  /**
   * Source subtrees keyed by source id. Every rendered source stays mounted
   * across page switches; the active flag tells it whether it is on screen
   * and it is responsible for its own hidden/inert state.
   */
  sources: Partial<
    Record<EnabledSourceId, (active: boolean, otherSourceActive: boolean) => ReactNode>
  >;
  /**
   * Shared source-page footer rendered once inside the shared `.stack` (the
   * download queue lives here so multiple mounted source panels never mount
   * duplicate queue instances / listeners). Receives whether a source page is
   * currently displayed so its dialogs can gate on active.
   */
  sourceFooter?: (activeSource: SourceId | null) => ReactNode;
  /** Renders the currently displayed non-source page. */
  children: (page: GlobalPage) => ReactNode;
}

/**
 * Container-level two-phase page transition (fade out -> swap -> fade in).
 * Source pages stay mounted inside one shared source page; the active flag
 * tells each whether it is the displayed source. Global pages render
 * conditionally from `displayed`. Each page remembers its own `.main`
 * scroll offset across switches (the shared scroller would otherwise hand
 * the previous page's offset to the next one).
 */
export function PageTransition({
  page,
  focusRequest = 0,
  sources,
  sourceFooter,
  children,
}: PageTransitionProps) {
  const [displayed, setDisplayed] = useState<AppPage>(page);
  const [visible, setVisible] = useState(true);
  const reduced = useReducedMotion();
  const shellRef = useRef<HTMLDivElement>(null);
  const savedScrollRef = useRef(new Map<AppPage, number>());
  // A target the incoming page's first frame cannot satisfy: its content is
  // still shorter than the saved offset (e.g. HistoryPage's loading state), so
  // the browser clamped scrollTop. The target stays pending until the page
  // reports its content ready instead of being lost.
  const pendingScrollRef = useRef<{ page: AppPage; top: number } | null>(null);
  // The page a focus request navigates to; the swap may follow after the
  // exit fade, so the request waits here until that page is displayed.
  const pendingFocusRef = useRef<AppPage | null>(null);
  const seenFocusRequestRef = useRef(focusRequest);
  const sourceDisplayed = isSourcePage(displayed);
  const activeSource: SourceId | null = sourceDisplayed ? displayed : null;

  const captureScroll = useCallback((forPage: AppPage) => {
    const main = shellRef.current?.closest<HTMLElement>(".main");
    if (!main) {
      return;
    }
    // The page never reached its pending offset; keep that memory instead of
    // overwriting it with the clamped frame.
    if (pendingScrollRef.current?.page === forPage) {
      return;
    }
    savedScrollRef.current.set(forPage, main.scrollTop);
  }, []);

  // Child layout effects (collections workbench restore) run before this
  // parent effect, so the incoming page's top-level offset settles last and
  // before paint. A target beyond the first frame's scroll range stays
  // pending: the page reports readiness through usePageContentReady once its
  // async content commits, and the offset is applied before that paint.
  useLayoutEffect(() => {
    const main = shellRef.current?.closest<HTMLElement>(".main");
    if (!main) {
      return;
    }
    const target = savedScrollRef.current.get(displayed) ?? 0;
    pendingScrollRef.current = null;
    main.scrollTop = target;
    // Only the global pages (history/logs) report content readiness; a
    // source page never signals, so arming a pending restore there would
    // freeze its captured offset instead of ever applying it.
    if (
      target > 0 &&
      !sourceDisplayed &&
      main.scrollHeight - main.clientHeight < target
    ) {
      pendingScrollRef.current = { page: displayed, top: target };
    }
  }, [displayed, sourceDisplayed]);

  // Only the commit that carries a new request arms it; a target that moves
  // on before the swap (a sidebar click during the exit fade) drops it, so
  // it never fires on a later entry into the page it named. See
  // nextPendingFocus.
  useLayoutEffect(() => {
    const newRequest = seenFocusRequestRef.current !== focusRequest;
    seenFocusRequestRef.current = focusRequest;
    pendingFocusRef.current = nextPendingFocus(
      pendingFocusRef.current,
      page,
      displayed,
      newRequest,
    );
  }, [focusRequest, page, displayed]);
  // Runs in the swap's own commit, so the swapped-in page is focused before
  // its first paint and after the scroll restore above (preventScroll keeps
  // that offset). The request is consumed once any page is displayed, and
  // only moves focus the swap itself dropped: focus the user moved out of
  // the shell during the exit fade stays put.
  useLayoutEffect(() => {
    const target = swappedPageFocusTarget(
      pendingFocusRef.current,
      displayed,
      shellRef.current,
      document.activeElement,
      document.body,
    );
    pendingFocusRef.current = null;
    target?.focus({ preventScroll: true });
  }, [displayed]);

  // WebKit does not focus a button on pointer click, so activeElement cannot
  // tell a sidebar press during the exit fade from the drop the swap owns.
  // While a request is pending, a pointer or key press outside the shell is
  // the user taking over and drops it. This effect re-runs on every commit
  // that arms or consumes the request (same deps as the two above), so the
  // listeners never outlive it.
  useEffect(() => {
    if (pendingFocusRef.current === null) {
      return;
    }
    const onInteract = (event: Event) => {
      if (interactionOutsideShell(event.target, shellRef.current)) {
        pendingFocusRef.current = null;
      }
    };
    document.addEventListener("pointerdown", onInteract, true);
    document.addEventListener("keydown", onInteract, true);
    return () => {
      document.removeEventListener("pointerdown", onInteract, true);
      document.removeEventListener("keydown", onInteract, true);
    };
  }, [page, displayed, focusRequest]);

  const contentReady = useCallback(() => {
    const pending = pendingScrollRef.current;
    if (!pending || pending.page !== displayed) {
      return;
    }
    const main = shellRef.current?.closest<HTMLElement>(".main");
    pendingScrollRef.current = null;
    if (main) {
      main.scrollTop = pending.top;
    }
  }, [displayed]);

  useEffect(() => {
    if (reduced) {
      if (displayed !== page) {
        captureScroll(displayed);
        setDisplayed(page);
      }
      setVisible(true);
      return;
    }
    if (page !== displayed && visible) {
      setVisible(false);
    }
  }, [page, displayed, visible, reduced, captureScroll]);

  return (
    <motion.div
      ref={shellRef}
      className="page-shell"
      tabIndex={-1}
      initial={false}
      animate={{ opacity: visible ? 1 : 0 }}
      transition={{
        duration: visible ? ENTER_S : EXIT_S,
        ease: visible ? "easeOut" : "easeIn",
      }}
      onAnimationComplete={() => {
        if (!visible) {
          captureScroll(displayed);
          if (displayed !== page) {
            setDisplayed(page);
          }
          setVisible(true);
        }
      }}
    >
      <section
        className={`page page-source${sourceDisplayed ? " active" : ""}`}
        aria-hidden={sourceDisplayed ? undefined : true}
        {...(sourceDisplayed ? {} : { inert: true })}
      >
        <div className="stack">
          {SOURCE_IDS.map((id) => {
            const render = sources[id];
            if (!render) {
              return null;
            }
            const active = displayed === id;
            return (
              <div
                key={id}
                id={`page-${id}`}
                className={`source-panel${active ? " active" : ""}`}
                aria-hidden={active ? undefined : true}
                {...(active ? {} : { inert: true })}
              >
                <Fragment>{render(active, sourceDisplayed && displayed !== id)}</Fragment>
              </div>
            );
          })}
          {sourceFooter?.(activeSource)}
        </div>
      </section>
      {!sourceDisplayed && (
        <PageContentReadyContext.Provider value={contentReady}>
          {children(displayed)}
        </PageContentReadyContext.Provider>
      )}
    </motion.div>
  );
}
