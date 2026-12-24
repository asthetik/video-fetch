/**
 * Maximum number of rows whose record-only delete can be undone. Mirrors
 * `RecentDeletedJobs::CAP` in `src-tauri/src/commands.rs`: the backend
 * graveyard evicts the oldest entries beyond this count, so a larger bulk
 * delete must not promise an undo that would come back partial. The cap is a
 * total over the 60 s graveyard window: two separate large deletes inside the
 * same window can still evict part of the earlier one, which the undo toast
 * reports as a partial restore.
 */
export const HISTORY_UNDO_CAP = 100;
