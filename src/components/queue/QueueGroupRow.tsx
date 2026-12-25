import { useRef } from "react";
import { motion, usePresence } from "motion/react";
import { ChevronDown, Pause, Play, Trash2, X } from "lucide-react";
import { formatBytes } from "../../lib/format";
import { focusInGroupChildren } from "../../lib/pageFocus";
import { isActiveStatus } from "../../lib/queueJobs";
import type { QueueGroupTask } from "../../lib/queueGroups";
import { IconButton } from "../IconButton";
import { QueueItemRow, type QueueRowActions } from "./QueueItemRow";
import { formatSpeed, groupChipText, roundPct } from "./queueFormat";

export interface QueueGroupActions {
  onPause: (group: QueueGroupTask) => void;
  onResume: (group: QueueGroupTask) => void;
  onCancel: (group: QueueGroupTask) => void;
  onDelete: (group: QueueGroupTask) => void;
}

interface QueueGroupRowProps {
  group: QueueGroupTask;
  expanded: boolean;
  onToggle: (groupId: string) => void;
  groupActions: QueueGroupActions;
  actions: QueueRowActions;
  busy: boolean;
}

/**
 * Parent row for a backend batch: aggregate progress/bytes, batched actions
 * (pause/resume/cancel/delete children in order), and an expandable list of
 * unfinished children. Completed children live in the done footer instead.
 */
export function QueueGroupRow({
  group,
  expanded,
  onToggle,
  groupActions,
  actions,
  busy,
}: QueueGroupRowProps) {
  const children = group.jobs.filter((job) => job.status !== "done");
  const hasRunningLike = group.jobs.some(
    (job) => job.status === "pending" || job.status === "running",
  );
  const hasPaused = group.jobs.some((job) => job.status === "paused");
  const hasActive = group.jobs.some((job) => isActiveStatus(job.status));
  const childrenId = `q-children-${group.id.replace(/[^a-zA-Z0-9_-]/g, "-")}`;
  const speed = formatSpeed(group.speed);
  const showProgress =
    group.status === "running" ||
    group.status === "pending" ||
    group.status === "paused";
  const hasBytes = group.totalBytes != null && group.downloadedBytes != null;
  const [isPresent] = usePresence();
  const expandRef = useRef<HTMLButtonElement>(null);
  return (
    <motion.div
      layout
      initial={{ opacity: 0, y: -6 }}
      animate={{ opacity: 1, y: 0 }}
      exit={{ opacity: 0, y: -6 }}
      transition={{ duration: 0.15 }}
      className="q-group"
      data-status={group.status}
      data-row-key={group.id}
      data-exiting={isPresent ? undefined : "true"}
      // The copy AnimatePresence keeps on screen while the row exits is
      // about to unmount: inert keeps its buttons from taking a click or
      // focus that would drop to the page body when the node goes, and
      // pointer-events covers WebKit before Safari 15.5, which ignores inert.
      inert={isPresent ? undefined : true}
      style={isPresent ? undefined : { pointerEvents: "none" }}
    >
      <div className="q-group-head">
        <button
          ref={expandRef}
          type="button"
          className="icon-btn q-expand"
          data-action="expand-group"
          aria-expanded={expanded}
          aria-controls={children.length > 0 ? childrenId : undefined}
          aria-label={`${expanded ? "收起分组" : "展开分组"}：${group.title}`}
          title={expanded ? "收起分组" : "展开分组"}
          onClick={() => {
            // Collapsing hides the child rows under `hidden`; a child that
            // still holds focus (a pointer press on this button does not move
            // focus in WebKit) would drop to the page body, so it moves here
            // before the rows disappear. The child may sit in the exit copy a
            // section move leaves behind, whose rows go with it: that focus
            // moves here too.
            if (expanded && focusInGroupChildren(document.activeElement, group.id)) {
              expandRef.current?.focus({ preventScroll: true });
            }
            onToggle(group.id);
          }}
        >
          <ChevronDown size={14} strokeWidth={2} />
        </button>
        <div className="q-group-main">
          <div className="q-title" title={group.title}>
            <span className="q-title-text">{group.title}</span>
            {group.multiPage && (
              <span className="p-badge">{group.total} P</span>
            )}
          </div>
          {showProgress && (
            <div className="progress">
              <span style={{ width: `${roundPct(group.progress)}%` }} />
            </div>
          )}
          <div className="q-meta">
            <span className={`q-chip ${group.status}`}>
              {groupChipText(group)}
            </span>
            {group.failedCount > 0 && (
              <span className="q-err">失败 {group.failedCount} 项</span>
            )}
          </div>
        </div>
        <div className="q-nums">
          {speed && <span className="speed">{speed}</span>}
          {hasBytes ? (
            <span className="bytes">
              {formatBytes(group.downloadedBytes ?? 0)} /{" "}
              {formatBytes(group.totalBytes ?? 0)}
            </span>
          ) : (
            <span className="bytes">
              {group.doneCount} / {group.total} 项完成
            </span>
          )}
        </div>
        <div className="q-actions">
          {hasRunningLike && (
            <IconButton
              icon={Pause}
              label="暂停分组"
              action="pause-group"
              disabled={busy}
              onClick={() => groupActions.onPause(group)}
            />
          )}
          {hasPaused && (
            <IconButton
              icon={Play}
              label="继续分组"
              action="resume-group"
              disabled={busy}
              onClick={() => groupActions.onResume(group)}
            />
          )}
          {hasActive && (
            <IconButton
              icon={X}
              label="取消分组"
              action="cancel-group"
              disabled={busy}
              onClick={() => groupActions.onCancel(group)}
            />
          )}
          <IconButton
            icon={Trash2}
            label="删除分组"
            danger
            disabled={busy}
            onClick={() => groupActions.onDelete(group)}
          />
        </div>
      </div>
      {children.length > 0 && (
        <div
          className="q-children"
          id={childrenId}
          role="group"
          aria-label={group.title}
          hidden={!expanded}
        >
          {children.map((job) => (
            <QueueItemRow
              key={job.id}
              job={job}
              variant="child"
              actions={actions}
              busy={busy}
            />
          ))}
        </div>
      )}
    </motion.div>
  );
}
