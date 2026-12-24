/**
 * Maximum number of rows whose record-only delete can be undone. Mirrors
 * `RecentDeletedJobs::CAP` in `src-tauri/src/commands.rs`: the backend
 * graveyard evicts the oldest entries beyond this count, so a larger bulk
 * delete must not promise an undo that would come back partial.
 */
export const HISTORY_UNDO_CAP = 100;
