// src/components/PageTransition.tsx
import { Fragment, useEffect, useState, type ReactNode } from "react";
import { motion, useReducedMotion } from "motion/react";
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

interface PageTransitionProps {
  page: AppPage;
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
 * conditionally from `displayed`.
 */
export function PageTransition({
  page,
  sources,
  sourceFooter,
  children,
}: PageTransitionProps) {
  const [displayed, setDisplayed] = useState<AppPage>(page);
  const [visible, setVisible] = useState(true);
  const reduced = useReducedMotion();
  const sourceDisplayed = isSourcePage(displayed);
  const activeSource: SourceId | null = sourceDisplayed ? displayed : null;

  useEffect(() => {
    if (reduced) {
      setDisplayed(page);
      setVisible(true);
      return;
    }
    if (page !== displayed && visible) {
      setVisible(false);
    }
  }, [page, displayed, visible, reduced]);

  return (
    <motion.div
      className="page-shell"
      initial={false}
      animate={{ opacity: visible ? 1 : 0, y: visible ? 0 : 4 }}
      transition={{
        duration: visible ? ENTER_S : EXIT_S,
        ease: visible ? "easeOut" : "easeIn",
      }}
      onAnimationComplete={() => {
        if (!visible) {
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
      {!sourceDisplayed && children(displayed)}
    </motion.div>
  );
}
