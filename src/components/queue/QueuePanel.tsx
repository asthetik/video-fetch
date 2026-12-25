import { Fragment, useEffect, useLayoutEffect, useRef, useState } from "react";
import { AnimatePresence } from "motion/react";
import type { DownloadJob } from "../../types";
import { groupExpandFallback } from "../../lib/pageFocus";
import { showDoneToggle, focusRestoreRows, type QueueTask, type RowFocusRecord } from "../../lib/queueGroups";
import { QueueDoneFooter } from "./QueueDoneFooter";
import { QueueGroupRow, type QueueGroupActions } from "./QueueGroupRow";
import { QueueItemRow, type QueueRowActions } from "./QueueItemRow";

/**
 * `RowFocusRecord` plus the key of the group root the row sits in (the row
 * itself for a group; null for a top-level row). A detached node cannot say
 * which group it belonged to either, so it is resolved while the control is
 * still attached.
 */
type PanelRowFocusRecord = RowFocusRecord & { groupKey: string | null };

interface QueuePanelProps {
  active: QueueTask[];
  failed: QueueTask[];
  failedTotal: number;
  doneJobs: DownloadJob[];
  recentDone: DownloadJob[];
  recentDoneFirst: boolean;
  actions: QueueRowActions;
  groupActions: QueueGroupActions;
  onOpenHistory: () => void;
  busy: boolean;
}

/**
 * The bordered queue panel: active tasks (groups and singles), the idle
 * recent-completions preview, recent failed tasks, and the sticky completed
 * footer, separated by 1px hairline borders. While idle, the preview sits
 * above the failed section exactly when its newest completion is newer than
 * the newest failure, and hides once the completed list expands. The folded
 * summary offers its expand toggle only when the idle preview does not
 * already show every completed row. Group collapse and completed-list
 * expansion are local state: active groups start open, and the completed list
 * refolds when its footer unmounts with an empty done list.
 */
export function QueuePanel({
  active,
  failed,
  failedTotal,
  doneJobs,
  recentDone,
  recentDoneFirst,
  actions,
  groupActions,
  onOpenHistory,
  busy,
}: QueuePanelProps) {
  const [collapsedGroups, setCollapsedGroups] = useState<Set<string>>(
    () => new Set(),
  );
  const [doneExpanded, setDoneExpanded] = useState(false);
  const doneToggleVisible = showDoneToggle(doneExpanded, {
    doneJobs,
    recentDone,
  });
  useEffect(() => {
    if (doneJobs.length === 0) {
      setDoneExpanded(false);
    }
  }, [doneJobs.length]);
  const listRef = useRef<HTMLDivElement>(null);
  // Reordering the idle sections moves DOM nodes, which blurs focus. Track
  // the element that last held focus inside the list and restore it when an
  // order flip drops focus to the page body; any pointer press clears the
  // record (focus capture re-records it when a control takes focus) so a
  // deliberate click on blank space never leaves a stale restore target.
  const lastFocusedRef = useRef<Element | null>(null);
  // The row restore below needs more than the element: a pause or retry
  // detaches it, and a detached node cannot say which row or group it
  // belonged to, so the row key, the group key, the control's action and the
  // row order are resolved here while it is still attached.
  const rowFocusRef = useRef<PanelRowFocusRecord | null>(null);
  const previousOrderRef = useRef(recentDoneFirst);

  function recordRowFocus(target: Element) {
    lastFocusedRef.current = target;
    const row = target.closest<HTMLElement>("[data-row-key]");
    rowFocusRef.current =
      row === null
        ? null
        : {
            el: target,
            rowKey: row.getAttribute("data-row-key") ?? "",
            groupKey:
              row.closest<HTMLElement>(".q-group")?.getAttribute("data-row-key") ??
              null,
            action:
              target
                .closest<HTMLElement>("[data-action]")
                ?.getAttribute("data-action") ?? null,
            rowKeys: Array.from(
              listRef.current?.querySelectorAll("[data-row-key]") ?? [],
              (node) => node.getAttribute("data-row-key") ?? "",
            ),
          };
  }

  function forgetRowFocus() {
    lastFocusedRef.current = null;
    rowFocusRef.current = null;
  }

  useEffect(() => {
    const clearOnPress = () => {
      forgetRowFocus();
    };
    // Focus moves during the press's default action (after pointerdown), or
    // not at all when the already-focused control is pressed again; the
    // pointer's release is the first event guaranteed to see the final
    // activeElement. A click on blank space leaves it on the body, so
    // nothing is recorded.
    const recordOnRelease = () => {
      const focused = document.activeElement;
      if (focused !== null && listRef.current?.contains(focused)) {
        recordRowFocus(focused);
      }
    };
    document.addEventListener("pointerdown", clearOnPress);
    document.addEventListener("pointerup", recordOnRelease);
    return () => {
      document.removeEventListener("pointerdown", clearOnPress);
      document.removeEventListener("pointerup", recordOnRelease);
    };
  }, []);
  useLayoutEffect(() => {
    if (previousOrderRef.current === recentDoneFirst) {
      return;
    }
    previousOrderRef.current = recentDoneFirst;
    const el = lastFocusedRef.current;
    if (el === null || !listRef.current?.contains(el)) {
      return;
    }
    const focusLost =
      document.activeElement === null ||
      document.activeElement === document.body ||
      document.activeElement === document.documentElement;
    if (focusLost) {
      (el as HTMLElement).focus({ preventScroll: true });
    }
  }, [recentDoneFirst]);

  // Acting on a focused row (pause, retry, cancel, delete) swaps its buttons
  // in place, moves it to another section, or removes it; the node that held
  // focus is detached or keeps it only through its exit animation, and then
  // drops it to the page body. Resolve the destination from the record taken
  // at focus time: the live row with the same key gets the same action, or its
  // first enabled action when the new status no longer offers that control; a
  // row that left hands focus to the row that sat below it, or the one above
  // when it was last. The effect runs after commits that change which rows
  // render, not after every render, and only when focus fell to the page body
  // or the recorded row is exiting; an exiting node is never a destination,
  // so the old and the new copy of a moved row cannot trade focus back and
  // forth.
  useLayoutEffect(() => {
    const record = rowFocusRef.current;
    const list = listRef.current;
    if (record === null || list === null) return;
    // Removing or moving the focused node leaves the body active while the
    // document keeps focus; leaving for the browser chrome or another window
    // must not pull focus back.
    if (!document.hasFocus()) return;
    const active = document.activeElement;
    const focusLost =
      active === null ||
      active === document.body ||
      active === document.documentElement;
    // The exit end fires no commit: hand off while the dying node is mounted.
    const inExitingRow = record.el.closest("[data-exiting]") !== null;
    if (!focusLost && !inExitingRow) return;
    // Child rows of a collapsed group stay mounted under `hidden`; they take
    // no focus, so they are neither a twin nor a neighbour.
    const nodes = Array.from(
      list.querySelectorAll<HTMLElement>("[data-row-key]"),
      (node) => ({
        key: node.getAttribute("data-row-key") ?? "",
        exiting: node.hasAttribute("data-exiting"),
        node,
      }),
    ).filter((row) => row.node.closest("[hidden]") === null);
    const live = new Map(
      nodes
        .filter((row) => !row.exiting)
        .map((row) => [row.key, row.node] as const),
    );
    // A child whose live twin is no destination (collapsed under `hidden`,
    // removed, or on its way out) lands on its group's expand button before
    // any neighbour: a failed group's first action button is delete.
    const groupKey = groupExpandFallback(record, live);
    if (groupKey !== null) {
      const expand = live.get(groupKey)?.querySelector<HTMLElement>(".q-expand");
      if (expand != null) {
        expand.focus({ preventScroll: true });
        if (document.activeElement === expand) return;
      }
    }
    for (const key of focusRestoreRows(record, nodes)) {
      const row = live.get(key);
      if (row === undefined) continue;
      for (const target of [
        record.el.isConnected && row.contains(record.el)
          ? record.el
          : null,
        record.action === null
          ? null
          : row.querySelector<HTMLElement>(
              `[data-action="${record.action}"]:not([disabled])`,
            ),
        row.querySelector<HTMLElement>(".q-actions button:not([disabled])"),
      ]) {
        if (target === null) continue;
        (target as HTMLElement).focus({ preventScroll: true });
        // A hidden candidate takes no focus: fall through to the next one.
        if (document.activeElement === target) return;
      }
    }
  }, [
    active,
    failed,
    doneJobs,
    recentDone,
    recentDoneFirst,
    doneExpanded,
    collapsedGroups,
    busy,
  ]);

  function toggleGroup(groupId: string) {
    setCollapsedGroups((prev) => {
      const next = new Set(prev);
      if (next.has(groupId)) {
        next.delete(groupId);
      } else {
        next.add(groupId);
      }
      return next;
    });
  }

  function renderTask(task: QueueTask) {
    if (task.kind === "group") {
      return (
        <QueueGroupRow
          key={task.id}
          group={task}
          expanded={!collapsedGroups.has(task.id)}
          onToggle={toggleGroup}
          groupActions={groupActions}
          actions={actions}
          busy={busy}
        />
      );
    }
    return (
      <QueueItemRow
        key={task.id}
        job={task.job}
        actions={actions}
        busy={busy}
      />
    );
  }

  const failedSection =
    failed.length > 0 ? (
      <>
        <div className="queue-section-heading">
          <p className="queue-section-label">最近失败</p>
          <button
            type="button"
            className="btn-text queue-section-link"
            onClick={onOpenHistory}
          >
            共 {failedTotal} 条 · 在历史查看
          </button>
        </div>
        <AnimatePresence initial={false}>
          {failed.map(renderTask)}
        </AnimatePresence>
      </>
    ) : null;

  const recentDonePreview =
    !doneExpanded && recentDone.length > 0 ? (
      <div
        className="done-recent"
        id="queue-done-preview"
        role="group"
        aria-labelledby="queue-recent-label"
      >
        <div className="queue-section-heading">
          <p className="queue-section-label" id="queue-recent-label">
            最近完成
          </p>
        </div>
        {recentDone.map((job) => (
          <QueueItemRow
            key={job.id}
            job={job}
            actions={actions}
            busy={busy}
          />
        ))}
      </div>
    ) : null;

  // Keyed fragments keep both sections mounted when the order flips; a plain
  // conditional would remount them and drop keyboard focus mid-interaction.
  const idleSections = recentDoneFirst
    ? [
        <Fragment key="recent-done">{recentDonePreview}</Fragment>,
        <Fragment key="recent-failed">{failedSection}</Fragment>,
      ]
    : [
        <Fragment key="recent-failed">{failedSection}</Fragment>,
        <Fragment key="recent-done">{recentDonePreview}</Fragment>,
      ];

  return (
    <div
      className="q-list"
      ref={listRef}
      onFocusCapture={(event) => {
        if (event.target instanceof Element) recordRowFocus(event.target);
      }}
      onBlurCapture={(event) => {
        if (
          event.relatedTarget instanceof Node &&
          !listRef.current?.contains(event.relatedTarget)
        ) {
          forgetRowFocus();
        }
      }}
    >
      <AnimatePresence initial={false}>{active.map(renderTask)}</AnimatePresence>
      {idleSections}
      {doneJobs.length > 0 && (
        <QueueDoneFooter
          doneJobs={doneJobs}
          expanded={doneExpanded}
          showToggle={doneToggleVisible}
          onToggle={() => setDoneExpanded((value) => !value)}
          busy={busy}
          actions={actions}
        />
      )}
    </div>
  );
}
