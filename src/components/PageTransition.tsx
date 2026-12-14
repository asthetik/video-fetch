// src/components/PageTransition.tsx
import { Fragment, useEffect, useState, type ReactNode } from "react";
import { motion, useReducedMotion } from "motion/react";

export type SourceId = "bilibili";
export type GlobalPage = "history" | "logs" | "settings" | "about";
export type AppPage = SourceId | GlobalPage;

/** Source pages rendered by PageTransition, in sidebar order. */
export const SOURCE_IDS: readonly SourceId[] = ["bilibili"];

export function isSourcePage(page: AppPage): page is SourceId {
  return (SOURCE_IDS as readonly string[]).includes(page);
}

const EXIT_S = 0.15;
const ENTER_S = 0.2;

interface PageTransitionProps {
  page: AppPage;
  /**
   * Source subtrees keyed by source id. Every rendered source stays mounted
   * across page switches; the active flag tells it whether it is on screen
   * and it is responsible for its own hidden/inert state.
   */
  sources: Partial<Record<SourceId, (active: boolean) => ReactNode>>;
  /** Renders the currently displayed non-source page. */
  children: (page: GlobalPage) => ReactNode;
}

/**
 * Container-level two-phase page transition (fade out -> swap -> fade in).
 * Source pages stay mounted; the active flag tells each whether it is the
 * displayed source. Global pages render conditionally from `displayed`.
 */
export function PageTransition({ page, sources, children }: PageTransitionProps) {
  const [displayed, setDisplayed] = useState<AppPage>(page);
  const [visible, setVisible] = useState(true);
  const reduced = useReducedMotion();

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
      {SOURCE_IDS.map((id) => {
        const render = sources[id];
        if (!render) {
          return null;
        }
        return <Fragment key={id}>{render(displayed === id)}</Fragment>;
      })}
      {!isSourcePage(displayed) && children(displayed)}
    </motion.div>
  );
}
