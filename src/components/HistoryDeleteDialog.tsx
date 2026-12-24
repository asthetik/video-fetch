import { createPortal } from "react-dom";
import { useId, useRef } from "react";
import { useModalFocus } from "../lib/useModalFocus";
import type { DeleteChoice } from "./DeleteConfirmDialog";

interface HistoryDeleteDialogProps {
  open: boolean;
  heading: string;
  desc: string;
  /** Folder line shown above the actions (batch delete only). */
  folderPath?: string | null;
  /** Label of the record-only action, e.g. "只删除记录". */
  recordLabel: string;
  /** When set, a danger action deletes the local files too. */
  fileLabel?: string | null;
  busy?: boolean;
  onChoose: (choice: DeleteChoice) => void;
}

/**
 * Closed-choice dialog for history batch and multi-select deletes. Mirrors
 * DeleteConfirmDialog: portal to document.body, focus trap, Escape/backdrop
 * cancel, and no Enter-to-confirm default (one choice is destructive file
 * deletion, so a stray Enter must not answer it).
 */
export function HistoryDeleteDialog({
  open,
  heading,
  desc,
  folderPath,
  recordLabel,
  fileLabel,
  busy = false,
  onChoose,
}: HistoryDeleteDialogProps) {
  const titleId = useId();
  const panelRef = useRef<HTMLDivElement>(null);
  useModalFocus(open, panelRef, undefined, () => {
    if (!busy) {
      onChoose("cancel");
    }
  });

  if (!open) {
    return null;
  }

  return createPortal(
    <div
      className="modal-backdrop"
      role="presentation"
      onClick={() => {
        if (!busy) {
          onChoose("cancel");
        }
      }}
    >
      <div
        className="modal"
        role="dialog"
        aria-modal="true"
        aria-labelledby={titleId}
        tabIndex={-1}
        ref={panelRef}
        onClick={(e) => e.stopPropagation()}
      >
        <h3 id={titleId}>{heading}</h3>
        <p className="modal-desc">{desc}</p>
        {folderPath && <p className="modal-path">{folderPath}</p>}
        <div className="modal-actions">
          <button
            type="button"
            className="btn"
            disabled={busy}
            onClick={() => onChoose("cancel")}
          >
            关闭
          </button>
          <button
            type="button"
            className="btn"
            disabled={busy}
            onClick={() => onChoose("record")}
          >
            {recordLabel}
          </button>
          {fileLabel && (
            <button
              type="button"
              className="btn btn-danger"
              disabled={busy}
              onClick={() => onChoose("record_and_file")}
            >
              {fileLabel}
            </button>
          )}
        </div>
      </div>
    </div>,
    document.body,
  );
}
