use std::path::{Path, PathBuf};

use rusqlite::{Connection, OptionalExtension, params};

use crate::error::{AppError, AppResult};
use crate::models::{DownloadJob, JobConflict, JobStatus, OfflinePackage, VideoMeta};
use crate::resolve_cache;

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS jobs (
  id TEXT PRIMARY KEY,
  url TEXT NOT NULL,
  video_id TEXT NOT NULL,
  page_index INTEGER NOT NULL,
  format_id TEXT NOT NULL,
  audio_format TEXT,
  thumbnail_url TEXT,
  duration_secs INTEGER,
  file_size INTEGER,
  title TEXT NOT NULL,
  uploader TEXT,
  batch_id TEXT,
  platform TEXT NOT NULL DEFAULT 'bilibili',
  output_template TEXT NOT NULL,
  status TEXT NOT NULL,
  progress REAL NOT NULL DEFAULT 0,
  error TEXT,
  output_path TEXT,
  output_path_exact BLOB,
  package TEXT,
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS resolve_cache (
  cache_key TEXT PRIMARY KEY,
  meta_json TEXT NOT NULL,
  fetched_at INTEGER NOT NULL
);
"#;

/// Whether `table` currently has `column`, per SQLite's table_info pragma.
fn column_exists(conn: &Connection, table: &str, column: &str) -> AppResult<bool> {
    let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})"))?;
    let cols: Vec<String> = stmt
        .query_map([], |row| row.get(1))?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(cols.iter().any(|c| c == column))
}

/// Serialize the offline package manifest for the `jobs.package` column.
fn package_to_column(package: &Option<OfflinePackage>) -> Option<String> {
    package.as_ref().and_then(|p| serde_json::to_string(p).ok())
}

/// Parse `jobs.package`; a corrupt value degrades to None with a log line so
/// one bad row cannot fail every list_jobs call.
fn package_from_column(raw: Option<String>) -> Option<OfflinePackage> {
    let raw = raw?;
    match serde_json::from_str::<OfflinePackage>(&raw) {
        Ok(package) => Some(package),
        Err(e) => {
            tracing::warn!(target: "core", "db: jobs.package 解析失败，按无离线包处理: {e}");
            None
        }
    }
}

pub struct Db {
    conn: Connection,
}

/// One home for the user-facing "row vanished" message: get_job / update_job /
/// delete_job and download.rs's missing_job_err all speak it.
pub(crate) const MISSING_JOB_MESSAGE: &str = "该任务已不存在，请刷新列表";

/// The display string several recorded rows melt to names no single file;
/// open_path refuses rather than picking one of them.
pub(crate) const AMBIGUOUS_DISPLAY_PATH_MESSAGE: &str =
    "有多条记录对应这个文件名，无法确定要打开哪一个";

/// Whether a db-open failure is file corruption (recoverable by quarantine)
/// as opposed to permission/IO trouble (which a quarantine cannot help).
fn is_corruption(e: &AppError) -> bool {
    let AppError::Rusqlite(err) = e else {
        return false;
    };
    matches!(
        err,
        rusqlite::Error::SqliteFailure(code, _)
            if code.code == rusqlite::ffi::ErrorCode::NotADatabase
                || code.code == rusqlite::ffi::ErrorCode::DatabaseCorrupt
    )
}

/// How `Db::open_with_outcome` ended: opened as-is, or recovered from a
/// quarantined corrupt file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenOutcome {
    Opened,
    Recovered,
}

/// Leading exact format id of a YouTube selector chain (`299+.../...` → `299`).
fn youtube_format_key(format_id: &str) -> &str {
    let end = format_id.find(['+', '/']).unwrap_or(format_id.len());
    &format_id[..end]
}

fn youtube_selector_height(selector: &str) -> Option<u32> {
    const NEEDLE: &str = "height<=";
    let start = selector.find(NEEDLE)? + NEEDLE.len();
    let rest = &selector[start..];
    let end = rest
        .find(|ch: char| !ch.is_ascii_digit())
        .unwrap_or(rest.len());
    rest[..end].parse().ok()
}

/// Whether a stored/resolved YouTube selector and a requested one refer to
/// the same download unit. Exact leading ids still match; generic batch
/// selectors (`bestvideo[...]`) additionally match resolved selectors with
/// the same height cap; a generic audio selector matches exact audio ids of
/// the same container (audio_format equality is enforced by the SQL filter).
fn youtube_selectors_match(stored: &str, requested: &str, audio_format: Option<&str>) -> bool {
    let stored_key = youtube_format_key(stored);
    let requested_key = youtube_format_key(requested);
    if stored_key == requested_key {
        return true;
    }
    if audio_format.is_some() {
        return stored_key == "bestaudio" || requested_key == "bestaudio";
    }
    let is_generic = |key: &str| key.starts_with("bestvideo[");
    if is_generic(stored_key) || is_generic(requested_key) {
        return match (
            youtube_selector_height(stored),
            youtube_selector_height(requested),
        ) {
            (Some(a), Some(b)) => a == b,
            _ => false,
        };
    }
    false
}

impl Db {
    /// Open, classifying the outcome for the startup notice: opened as-is,
    /// or recovered from a quarantined corrupt file.
    /// Test/harness convenience: same as `open_with_outcome`, discarding the
    /// outcome. Production goes through `open_with_outcome` so a corrupt
    /// file is quarantined and the session notices. Compiled only for test
    /// builds — the only callers are the harness and in-crate tests.
    #[cfg(any(test, feature = "test-utils"))]
    #[cfg_attr(not(feature = "test-utils"), allow(dead_code))]
    pub fn open(path: &Path) -> AppResult<Self> {
        Self::open_with_outcome(path).map(|(db, _)| db)
    }

    pub fn open_with_outcome(path: &Path) -> AppResult<(Self, OpenOutcome)> {
        match Self::try_open(path) {
            Ok(db) => Ok((db, OpenOutcome::Opened)),
            Err(e) if is_corruption(&e) => {
                // Quarantine the corrupt file for forensics; a stale WAL/SHM
                // sidecar must go too, or replaying it into the fresh file
                // would corrupt it again.
                let bad = path.with_extension("bad");
                let _ = std::fs::rename(path, &bad);
                // OsString push, not display(): a non-UTF-8 path must keep
                // its bytes or the stale sidecar survives and re-poisons.
                let mut sidecar_wal = std::ffi::OsString::from(path.as_os_str());
                sidecar_wal.push("-wal");
                let mut sidecar_shm = std::ffi::OsString::from(path.as_os_str());
                sidecar_shm.push("-shm");
                let _ = std::fs::remove_file(&sidecar_wal);
                let _ = std::fs::remove_file(&sidecar_shm);
                tracing::warn!(
                    target: "core",
                    "db: 数据库文件损坏，已重置（原件保留为 {}）",
                    bad.display()
                );
                let db = Self::try_open(path)?;
                Ok((db, OpenOutcome::Recovered))
            }
            Err(e) => Err(e),
        }
    }

    fn try_open(path: &Path) -> AppResult<Self> {
        let conn = Connection::open(path)?;
        // WAL keeps every status write from paying the rollback journal's
        // create+fsync+delete cycle. synchronous=NORMAL trades the per-commit
        // fsync for a checkpoint-level one: a process crash loses nothing
        // (the WAL file is intact), while a power loss can drop the last
        // acknowledged commits — startup recovery reconciles row *states*,
        // but a lost delete or enqueue cannot be reconstructed. That is a
        // deliberate throughput trade-off, not a guarantee.
        //
        // Best-effort: switching the journal rewrites the database header, so
        // a read-only or full data directory (or a VFS without shared memory)
        // must not turn the setting into a startup failure — the app starts
        // either way, on SQLite's rollback journal when WAL is unavailable.
        if let Err(e) = conn.pragma_update(None, "journal_mode", "WAL") {
            tracing::warn!(target: "core", "db: 无法切换到 WAL，继续使用回滚日志: {e}");
        }
        if let Err(e) = conn.pragma_update(None, "synchronous", "NORMAL") {
            tracing::warn!(target: "core", "db: 无法设置 synchronous=NORMAL: {e}");
        }
        // A contended write lock (a second process, or our own WAL
        // checkpoint racing a launch) used to fail the very first statement
        // with SQLITE_BUSY, which surfaced as a startup failure. Wait for
        // the lock instead: every legitimate holder releases it in
        // milliseconds, and a genuinely stuck lock still errors out.
        conn.execute_batch(SCHEMA)?;
        // Lightweight migration for older databases. Fresh DBs already carry the
        // column from SCHEMA (a blind ALTER would fail with "duplicate column"),
        // but swallowing every error would also hide genuine failures (locked or
        // corrupt DB) that break every later statement referencing audio_format.
        // Check first and propagate unexpected errors.
        if !column_exists(&conn, "jobs", "audio_format")? {
            conn.execute("ALTER TABLE jobs ADD COLUMN audio_format TEXT", [])?;
            tracing::info!(target: "core", "db: 迁移 jobs 表（新增 audio_format）");
        }
        // History metadata columns (same idempotent pattern as audio_format).
        // Declared types must mirror SCHEMA so migrated DBs stay byte-compatible
        // with fresh ones; bare ALTER columns would carry no type affinity.
        let mut migrated: Vec<&str> = Vec::new();
        for (col, kind) in [
            ("thumbnail_url", "TEXT"),
            ("duration_secs", "INTEGER"),
            ("file_size", "INTEGER"),
            ("uploader", "TEXT"),
            ("output_path_exact", "BLOB"),
            ("batch_id", "TEXT"),
            ("package", "TEXT"),
        ] {
            if !column_exists(&conn, "jobs", col)? {
                conn.execute(&format!("ALTER TABLE jobs ADD COLUMN {col} {kind}"), [])?;
                migrated.push(col);
            }
        }
        // platform is NOT NULL, so the ALTER needs the same default as fresh
        // SCHEMA installs: every legacy row predates multi-platform support
        // and is a Bilibili job.
        if !column_exists(&conn, "jobs", "platform")? {
            conn.execute(
                "ALTER TABLE jobs ADD COLUMN platform TEXT NOT NULL DEFAULT 'bilibili'",
                [],
            )?;
            migrated.push("platform");
        }
        if !migrated.is_empty() {
            tracing::info!(target: "core", "db: 迁移 jobs 表（新增 {}）", migrated.join("、"));
        }
        // Created after the legacy-column migrations: an old database lacks
        // `platform` when SCHEMA runs, so this index cannot live inside it.
        conn.execute_batch(
            "DROP INDEX IF EXISTS idx_jobs_dedupe;
             CREATE INDEX IF NOT EXISTS idx_jobs_dedupe_platform
               ON jobs(platform, video_id, page_index, format_id, status);",
        )?;
        Self::purge_legacy_resolve_cache(&conn)?;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        Self::sweep_resolve_cache(&conn, now)?;
        Ok(Self { conn })
    }

    fn purge_legacy_resolve_cache(conn: &Connection) -> AppResult<()> {
        let mut stmt = conn.prepare("SELECT cache_key FROM resolve_cache")?;
        let keys: Vec<String> = stmt
            .query_map([], |row| row.get(0))?
            .collect::<Result<Vec<_>, _>>()?;
        drop(stmt);
        let mut removed = 0;
        for key in keys {
            if resolve_cache::is_legacy_cache_key(&key) {
                conn.execute(
                    "DELETE FROM resolve_cache WHERE cache_key = ?1",
                    params![key],
                )?;
                removed += 1;
            }
        }
        if removed > 0 {
            tracing::debug!(target: "core", "resolve_cache: 清理旧版缓存 {removed} 条");
        }
        Ok(())
    }

    /// B14: resolve_cache rows used to live forever — the 7-day TTL was only
    /// a read-time freshness check, and the only deletions were the startup
    /// legacy-key purge and the read-time corrupt-row removal. Sweep expired
    /// rows and cap the table at open, when nothing else touches it. Recency
    /// is `fetched_at` (every upsert refreshes it), so the cap trims
    /// LRU-by-write. `now` is a parameter, not an internal clock read: the
    /// exact TTL boundary is only observable with a fixed clock (see
    /// `the_ttl_boundary_is_strict`).
    fn sweep_resolve_cache(conn: &Connection, now: i64) -> AppResult<()> {
        let cutoff = now.saturating_sub(resolve_cache::RESOLVE_CACHE_TTL_SECS as i64);
        let expired = conn.execute(
            "DELETE FROM resolve_cache WHERE fetched_at < ?1",
            params![cutoff],
        )?;
        if expired > 0 {
            tracing::debug!(target: "core", "resolve_cache: 清理过期缓存 {expired} 条");
        }
        let cap = resolve_cache::RESOLVE_CACHE_MAX_ROWS as i64;
        let count: i64 = conn.query_row("SELECT COUNT(*) FROM resolve_cache", [], |r| r.get(0))?;
        if count > cap {
            conn.execute(
                "DELETE FROM resolve_cache WHERE cache_key IN (
                    SELECT cache_key FROM resolve_cache
                    ORDER BY fetched_at DESC, cache_key DESC
                    LIMIT -1 OFFSET ?1
                )",
                params![cap],
            )?;
            tracing::debug!(target: "core", "resolve_cache: 超容量修剪 {} 条", count - cap);
        }
        Ok(())
    }

    pub fn insert_job(&self, job: &DownloadJob) -> AppResult<()> {
        // Both timestamps survive a restore (the undo snapshot carries the
        // row); a fresh enqueue passes None and gets datetime('now') for
        // created_at and millisecond precision for updated_at.
        self.conn.execute(
            "INSERT INTO jobs (
                id, url, video_id, page_index, format_id, audio_format, title, uploader,
                output_template, batch_id, platform,
                status, progress, error, output_path, thumbnail_url, duration_secs, file_size,
                package, created_at, updated_at
            ) VALUES (
                ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18,
                ?19, COALESCE(?20, datetime('now')), COALESCE(?21, strftime('%Y-%m-%d %H:%M:%f', 'now'))
            )",
            params![
                job.id,
                job.url,
                job.video_id,
                job.page_index,
                job.format_id,
                job.audio_format,
                job.title,
                job.uploader,
                job.output_template,
                job.batch_id,
                job.platform,
                status_to_str(&job.status),
                job.progress,
                job.error,
                job.output_path,
                job.thumbnail_url,
                job.duration_secs.map(|v| v as i64),
                job.file_size.map(|v| v as i64),
                package_to_column(&job.package),
                job.created_at,
                job.updated_at,
            ],
        )?;
        Ok(())
    }

    /// Re-insert a graveyard row and its exact-bytes record in one
    /// transaction: a failure or crash between the two writes would leave a
    /// row without the record its non-UTF-8 output needs, and a retried undo
    /// would then hit the primary key instead of finishing the restore.
    pub fn insert_job_restored(
        &self,
        job: &DownloadJob,
        output_path_exact: Option<&[u8]>,
    ) -> AppResult<()> {
        // Unchecked because the connection is only reachable through the
        // caller's db lock; the two writes below run inside the transaction.
        let tx = self.conn.unchecked_transaction()?;
        self.insert_job(job)?;
        if let Some(bytes) = output_path_exact {
            self.restore_output_path_exact(&job.id, bytes)?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn update_job(&self, job: &DownloadJob) -> AppResult<()> {
        let updated = self.conn.execute(
            "UPDATE jobs SET
                url = ?2,
                video_id = ?3,
                page_index = ?4,
                format_id = ?5,
                title = ?6,
                uploader = ?7,
                output_template = ?8,
                status = ?9,
                progress = ?10,
                error = ?11,
                output_path = ?12,
                audio_format = ?13,
                thumbnail_url = ?14,
                duration_secs = ?15,
                file_size = ?16,
                package = ?17,
                updated_at = strftime('%Y-%m-%d %H:%M:%f', 'now')
            WHERE id = ?1",
            params![
                job.id,
                job.url,
                job.video_id,
                job.page_index,
                job.format_id,
                job.title,
                job.uploader,
                job.output_template,
                status_to_str(&job.status),
                job.progress,
                job.error,
                job.output_path,
                job.audio_format,
                job.thumbnail_url,
                job.duration_secs.map(|v| v as i64),
                job.file_size.map(|v| v as i64),
                package_to_column(&job.package),
            ],
        )?;
        if updated == 0 {
            return Err(AppError::Message(MISSING_JOB_MESSAGE.into()));
        }
        Ok(())
    }

    /// Write just the offline package column: a backfill happens long after
    /// the row finished and must not move its completion time (updated_at).
    pub fn set_job_package(&self, id: &str, package: &Option<OfflinePackage>) -> AppResult<()> {
        let updated = self.conn.execute(
            "UPDATE jobs SET package = ?2 WHERE id = ?1",
            params![id, package_to_column(package)],
        )?;
        if updated == 0 {
            return Err(AppError::Message(MISSING_JOB_MESSAGE.into()));
        }
        Ok(())
    }

    /// B13: the progress tick's single write — one narrow UPDATE whose WHERE
    /// clause carries the guard the old read-modify-write performed
    /// (`status IN ('pending', 'running')`), replacing the per-tick full-row
    /// SELECT + full-row UPDATE under the db lock. `false` means the row is
    /// gone, terminal, or no longer runnable (pause/cancel landed): the tick
    /// must not resurrect it. A pending row is promoted to running, the same
    /// thing the old tick write did.
    pub fn update_job_progress(&self, id: &str, progress: f64) -> AppResult<bool> {
        let updated = self.conn.execute(
            "UPDATE jobs SET
                progress = ?2,
                status = ?3,
                updated_at = strftime('%Y-%m-%d %H:%M:%f', 'now')
            WHERE id = ?1 AND status IN ('pending', 'running')",
            params![id, progress, status_to_str(&JobStatus::Running)],
        )?;
        Ok(updated > 0)
    }

    pub fn list_jobs(&self) -> AppResult<Vec<DownloadJob>> {
        let mut stmt = self.conn.prepare(
            "SELECT
                id, url, video_id, page_index, format_id, title, output_template,
                status, progress, error, output_path, audio_format,
                thumbnail_url, duration_secs, file_size, created_at, uploader,
                batch_id, platform, updated_at, package
            FROM jobs
            ORDER BY created_at DESC, id DESC",
        )?;
        let rows = stmt.query_map([], |row| {
            let status_str: String = row.get(7)?;
            Ok(DownloadJob {
                id: row.get(0)?,
                url: row.get(1)?,
                video_id: row.get(2)?,
                page_index: row.get::<_, i64>(3)? as u32,
                format_id: row.get(4)?,
                title: row.get(5)?,
                output_template: row.get(6)?,
                status: status_from_str(&status_str)?,
                progress: row.get(8)?,
                error: row.get(9)?,
                output_path: row.get(10)?,
                audio_format: row.get(11)?,
                thumbnail_url: row.get(12)?,
                duration_secs: row.get::<_, Option<i64>>(13)?.map(|v| v as u64),
                file_size: row.get::<_, Option<i64>>(14)?.map(|v| v as u64),
                created_at: row.get(15)?,
                uploader: row.get::<_, Option<String>>(16)?.unwrap_or_default(),
                batch_id: row.get(17)?,
                platform: row.get(18)?,
                updated_at: row.get(19)?,
                package: package_from_column(row.get(20)?),
            })
        })?;
        rows.collect::<Result<Vec<_>, _>>().map_err(AppError::from)
    }

    pub fn get_job(&self, id: &str) -> AppResult<DownloadJob> {
        self.find_job(id)?
            .ok_or_else(|| AppError::Message(MISSING_JOB_MESSAGE.into()))
    }

    /// Like `get_job`, but a missing row is `None` instead of an error — the
    /// pause/resume paths map it to a Chinese message for concurrent deletes.
    pub fn find_job(&self, id: &str) -> AppResult<Option<DownloadJob>> {
        let mut stmt = self.conn.prepare(
            "SELECT
                id, url, video_id, page_index, format_id, title, output_template,
                status, progress, error, output_path, audio_format,
                thumbnail_url, duration_secs, file_size, created_at, uploader,
                batch_id, platform, updated_at, package
            FROM jobs
            WHERE id = ?1",
        )?;
        let job = stmt
            .query_row(params![id], |row| {
                let status_str: String = row.get(7)?;
                Ok(DownloadJob {
                    id: row.get(0)?,
                    url: row.get(1)?,
                    video_id: row.get(2)?,
                    page_index: row.get::<_, i64>(3)? as u32,
                    format_id: row.get(4)?,
                    title: row.get(5)?,
                    output_template: row.get(6)?,
                    status: status_from_str(&status_str)?,
                    progress: row.get(8)?,
                    error: row.get(9)?,
                    output_path: row.get(10)?,
                    audio_format: row.get(11)?,
                    thumbnail_url: row.get(12)?,
                    duration_secs: row.get::<_, Option<i64>>(13)?.map(|v| v as u64),
                    file_size: row.get::<_, Option<i64>>(14)?.map(|v| v as u64),
                    created_at: row.get(15)?,
                    uploader: row.get::<_, Option<String>>(16)?.unwrap_or_default(),
                    batch_id: row.get(17)?,
                    platform: row.get(18)?,
                    updated_at: row.get(19)?,
                    package: package_from_column(row.get(20)?),
                })
            })
            .optional()?;
        Ok(job)
    }

    /// Prefer active (pending/running) over done when both exist.
    ///
    /// YouTube's `format_id` is a backend-built selector chain (e.g.
    /// `299+bestaudio[ext=m4a]/299+bestaudio/...`); its fallback tail can
    /// change between resolves while the chosen stream stays the same. Exact
    /// rows compare the leading format id; generic batch selectors also match
    /// a single-video row at the same height cap (or `bestaudio` by container)
    /// via `youtube_selectors_match`.
    pub fn find_job_conflict(
        &self,
        platform: &str,
        video_id: &str,
        page_index: u32,
        format_id: &str,
        audio_format: Option<&str>,
    ) -> AppResult<JobConflict> {
        let status: Option<String> = if platform == "youtube" {
            let mut stmt = self.conn.prepare(
                "SELECT status, format_id FROM jobs
                 WHERE platform = ?1 AND video_id = ?2 AND page_index = ?3
                   AND audio_format IS ?4
                   AND status IN ('pending', 'running', 'done')
                 ORDER BY CASE status
                   WHEN 'running' THEN 0
                   WHEN 'pending' THEN 1
                   WHEN 'done' THEN 2
                 END",
            )?;
            let rows = stmt.query_map(
                params![platform, video_id, page_index, audio_format],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )?;
            let mut matched = None;
            for row in rows {
                let (status, stored) = row?;
                if youtube_selectors_match(&stored, format_id, audio_format) {
                    matched = Some(status);
                    break;
                }
            }
            matched
        } else {
            self.conn
                .query_row(
                    "SELECT status FROM jobs
                     WHERE platform = ?1 AND video_id = ?2 AND page_index = ?3
                       AND format_id = ?4 AND audio_format IS ?5
                       AND status IN ('pending', 'running', 'done')
                     ORDER BY CASE status
                       WHEN 'running' THEN 0
                       WHEN 'pending' THEN 1
                       WHEN 'done' THEN 2
                     END
                     LIMIT 1",
                    params![platform, video_id, page_index, format_id, audio_format],
                    |row| row.get(0),
                )
                .optional()?
        };

        Ok(match status.as_deref() {
            Some("pending") | Some("running") => JobConflict::Active,
            Some("done") => JobConflict::Done,
            _ => JobConflict::None,
        })
    }

    /// Any pending/running/paused job for this video page of the same media
    /// kind: video requests only conflict with other video jobs, audio
    /// requests only with other audio jobs. A paused job still holds the
    /// active slot until it is resumed or cancelled.
    pub fn has_active_job(
        &self,
        platform: &str,
        video_id: &str,
        page_index: u32,
        audio_format: Option<&str>,
    ) -> AppResult<bool> {
        let count: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM jobs
             WHERE platform = ?1 AND video_id = ?2 AND page_index = ?3
               AND audio_format IS ?4
               AND status IN ('pending', 'running', 'paused')",
            params![platform, video_id, page_index, audio_format],
            |row| row.get(0),
        )?;
        Ok(count > 0)
    }

    /// Running + pending rows across every platform: the count the update
    /// install gate reads on every status emit and poll, so it is a SQL
    /// aggregate and never decodes the job history. Paused rows are not
    /// counted — they survive a restart as paused and remain resumable.
    pub fn count_active_jobs(&self) -> AppResult<u32> {
        let count: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM jobs WHERE status IN ('pending', 'running')",
            [],
            |row| row.get(0),
        )?;
        Ok(count as u32)
    }

    /// Output paths from completed jobs for this video page (any format),
    /// each resolved through the row's exact-bytes record when it has one:
    /// a display string that melted non-UTF-8 bytes names no file on disk.
    pub fn find_done_output_paths(
        &self,
        platform: &str,
        video_id: &str,
        page_index: u32,
    ) -> AppResult<Vec<PathBuf>> {
        let mut stmt = self.conn.prepare(
            "SELECT output_path, output_path_exact FROM jobs
             WHERE platform = ?1 AND video_id = ?2 AND page_index = ?3
               AND status = 'done'
               AND output_path IS NOT NULL AND output_path != ''",
        )?;
        let rows = stmt.query_map(params![platform, video_id, page_index], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, Option<Vec<u8>>>(1)?))
        })?;
        let mut paths = Vec::new();
        for row in rows {
            let (display, exact) = row?;
            paths.push(match exact {
                Some(bytes) => crate::fsutil::path_from_record_bytes(&bytes),
                None => PathBuf::from(display),
            });
        }
        Ok(paths)
    }

    /// Record the exact OS-encoded bytes of a delivered path whose display
    /// string (the only form the webview can carry) cannot represent it.
    /// `None` clears a stale record when a retry lands on a UTF-8 path. The
    /// write stamps `updated_at`: it is part of landing the row.
    pub fn set_output_path_exact(&self, id: &str, bytes: Option<&[u8]>) -> AppResult<()> {
        self.write_output_path_exact(id, bytes, true)
    }

    /// Write back the exact-bytes record of a row re-inserted from the undo
    /// graveyard. The record predates the delete, so the write keeps
    /// `updated_at`: the queue orders done rows by it, and an undone
    /// completion must stay at its original place.
    pub fn restore_output_path_exact(&self, id: &str, bytes: &[u8]) -> AppResult<()> {
        self.write_output_path_exact(id, Some(bytes), false)
    }

    fn write_output_path_exact(
        &self,
        id: &str,
        bytes: Option<&[u8]>,
        stamp_updated_at: bool,
    ) -> AppResult<()> {
        let sql = if stamp_updated_at {
            "UPDATE jobs SET output_path_exact = ?2, updated_at = strftime('%Y-%m-%d %H:%M:%f', 'now') WHERE id = ?1"
        } else {
            "UPDATE jobs SET output_path_exact = ?2 WHERE id = ?1"
        };
        let updated = self.conn.execute(sql, params![id, bytes])?;
        if updated == 0 {
            return Err(AppError::Message(MISSING_JOB_MESSAGE.into()));
        }
        Ok(())
    }

    /// The exact bytes recorded for THIS row. Delete must resolve by id, not
    /// by the melted display string: two different invalid names can melt to
    /// the same display, and a display-keyed lookup could then delete the
    /// other row's file.
    pub fn exact_output_path_for_job(&self, id: &str) -> AppResult<Option<Vec<u8>>> {
        let mut stmt = self.conn.prepare(
            "SELECT output_path_exact FROM jobs
             WHERE id = ?1 AND output_path_exact IS NOT NULL",
        )?;
        let bytes = stmt
            .query_row(params![id], |row| row.get::<_, Vec<u8>>(0))
            .optional()?;
        Ok(bytes)
    }

    /// The exact bytes recorded for a row whose display path equals
    /// `display`, when one was recorded. Two invalid names melt to one
    /// display string; recorded rows sharing it but not the bytes are an
    /// error — the display names no single file, and either answer would
    /// open another row's product. Rows sharing the bytes (one file
    /// delivered twice) resolve to it.
    pub fn exact_output_path_for(&self, display: &str) -> AppResult<Option<Vec<u8>>> {
        let mut stmt = self.conn.prepare(
            "SELECT DISTINCT output_path_exact FROM jobs
             WHERE output_path = ?1 AND output_path_exact IS NOT NULL
             LIMIT 2",
        )?;
        let mut rows = stmt.query_map(params![display], |row| row.get::<_, Vec<u8>>(0))?;
        let first = match rows.next() {
            Some(row) => row?,
            None => return Ok(None),
        };
        match rows.next() {
            None => Ok(Some(first)),
            Some(second) => {
                second?;
                Err(AppError::Message(AMBIGUOUS_DISPLAY_PATH_MESSAGE.into()))
            }
        }
    }

    pub fn delete_job(&self, id: &str) -> AppResult<()> {
        let deleted = self
            .conn
            .execute("DELETE FROM jobs WHERE id = ?1", params![id])?;
        if deleted == 0 {
            return Err(AppError::Message(MISSING_JOB_MESSAGE.into()));
        }
        Ok(())
    }

    /// Delete all done/failed rows and return their ids (the manager prunes
    /// those ids' stop markers in the same operation). One statement via
    /// SQLite RETURNING, so the predicate lives in a single place. Does not
    /// touch pending/running/paused rows or any files on disk.
    /// Unscoped wrapper kept for tests/harness; the command path uses
    /// `delete_finished_jobs_for` with an explicit platform scope.
    #[allow(dead_code)]
    pub fn delete_finished_jobs(&self) -> AppResult<Vec<String>> {
        self.delete_finished_jobs_for(None, None)
    }

    /// Delete done/failed rows, optionally limited to one platform (a source
    /// page's "clear finished" leaves other sources' history intact) and/or
    /// one finished status (the history page's "clear failed" / "clear
    /// completed" menu entries).
    pub fn delete_finished_jobs_for(
        &self,
        platform: Option<&str>,
        status: Option<JobStatus>,
    ) -> AppResult<Vec<String>> {
        let status = status.as_ref().map(status_to_str);
        let mut stmt = self.conn.prepare(
            "DELETE FROM jobs
             WHERE status IN ('done', 'failed')
               AND (?1 IS NULL OR platform = ?1)
               AND (?2 IS NULL OR status = ?2)
             RETURNING id",
        )?;
        let rows = stmt.query_map(params![platform, status], |row| row.get::<_, String>(0))?;
        let mut ids = Vec::new();
        for row in rows {
            ids.push(row?);
        }
        Ok(ids)
    }

    /// Startup reconciliation: a row left Running cannot have a live runner
    /// after a relaunch, so surface it as Paused (progress and the work dir
    /// are kept; resume picks it up). Returns how many rows changed.
    /// Pause every row whose runner died with the app: a Running row freezes
    /// mid-download, and a Pending row's queued runner died with the process
    /// too — both must land in a resumable state instead of waiting forever.
    pub fn mark_running_and_pending_as_paused(&self) -> AppResult<u64> {
        let changed = self.conn.execute(
            "UPDATE jobs SET status = 'paused', updated_at = strftime('%Y-%m-%d %H:%M:%f', 'now')
             WHERE status IN ('running', 'pending')",
            [],
        )?;
        Ok(changed as u64)
    }

    pub fn get_resolve_cache(&self, key: &str) -> AppResult<Option<(VideoMeta, i64)>> {
        let mut stmt = self
            .conn
            .prepare("SELECT meta_json, fetched_at FROM resolve_cache WHERE cache_key = ?1")?;
        let row = stmt
            .query_row(params![key], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
            })
            .optional()?;
        match row {
            None => Ok(None),
            Some((meta_json, fetched_at)) => match serde_json::from_str(&meta_json) {
                Ok(meta) => Ok(Some((meta, fetched_at))),
                Err(_) => {
                    let _ = self.conn.execute(
                        "DELETE FROM resolve_cache WHERE cache_key = ?1",
                        params![key],
                    );
                    Ok(None)
                }
            },
        }
    }

    pub fn upsert_resolve_cache(
        &self,
        key: &str,
        meta: &VideoMeta,
        fetched_at: i64,
    ) -> AppResult<()> {
        let meta_json =
            serde_json::to_string(meta).map_err(|e| AppError::Message(e.to_string()))?;
        self.conn.execute(
            "INSERT INTO resolve_cache (cache_key, meta_json, fetched_at)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(cache_key) DO UPDATE SET
               meta_json = excluded.meta_json,
               fetched_at = excluded.fetched_at",
            params![key, meta_json, fetched_at],
        )?;
        Ok(())
    }
}

fn status_to_str(status: &JobStatus) -> &'static str {
    match status {
        JobStatus::Pending => "pending",
        JobStatus::Running => "running",
        JobStatus::Done => "done",
        JobStatus::Failed => "failed",
        JobStatus::Paused => "paused",
    }
}

fn status_from_str(s: &str) -> rusqlite::Result<JobStatus> {
    match s {
        "pending" => Ok(JobStatus::Pending),
        "running" => Ok(JobStatus::Running),
        "done" => Ok(JobStatus::Done),
        "failed" => Ok(JobStatus::Failed),
        "paused" => Ok(JobStatus::Paused),
        _ => Err(rusqlite::Error::InvalidParameterName(format!(
            "invalid job status: {s}"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    /// WAL keeps every status write from paying the rollback journal's
    /// create+fsync+delete cycle; all access is serialized behind one
    /// Mutex<Db>, so the journal choice is the only write-amplification knob.
    ///
    /// Value: protects=Db::open's journal/sync pragmas; fails_when=the
    /// connection keeps the default rollback journal; why_new=the hot path
    /// (progress ticks, batch enqueue) was unbounded write amplification;
    /// seam=none
    /// Switching the journal rewrites the database header: a read-only or
    /// full data directory must not turn the upgrade into a startup failure.
    /// The database opens, keeps SQLite's rollback journal, and the app
    /// starts.
    ///
    /// Value: protects=Db::open's best-effort journal pragma; fails_when=the
    /// pragma error is propagated and every launch dies before the window
    /// opens; why_new=#269 made WAL a startup hard requirement;
    /// seam=unix dir permissions
    #[cfg(unix)]
    #[test]
    fn a_read_only_data_dir_still_opens_with_the_rollback_journal() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("t.db");
        // Create the schema while the directory is writable, then put the
        // database back on the rollback journal so the WAL switch has work.
        drop(Db::open_with_outcome(&db_path).unwrap());
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.pragma_update(None, "journal_mode", "DELETE").unwrap();
        }
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o555)).unwrap();

        let result = Db::open_with_outcome(&db_path);

        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        let db = result
            .expect("a read-only data dir must not fail startup")
            .0;
        let mode: String = db
            .conn
            .query_row("PRAGMA journal_mode", [], |r| r.get(0))
            .unwrap();
        assert_eq!(
            mode.to_lowercase(),
            "delete",
            "falls back to the rollback journal"
        );
    }

    #[test]
    fn db_opens_in_wal_mode() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open_with_outcome(&dir.path().join("t.db")).unwrap().0;
        let mode: String = db
            .conn
            .query_row("PRAGMA journal_mode", [], |r| r.get(0))
            .unwrap();
        assert_eq!(mode.to_lowercase(), "wal");
        let sync: i64 = db
            .conn
            .query_row("PRAGMA synchronous", [], |r| r.get(0))
            .unwrap();
        assert_eq!(sync, 1, "synchronous must be NORMAL");
    }

    use super::*;
    use crate::models::{JobConflict, JobStatus, VideoMeta};

    #[test]
    fn job_status_roundtrips_through_the_string_column() {
        for status in [
            JobStatus::Pending,
            JobStatus::Running,
            JobStatus::Done,
            JobStatus::Failed,
            JobStatus::Paused,
        ] {
            let s = status_to_str(&status);
            assert_eq!(
                status_from_str(s).unwrap(),
                status,
                "roundtrip for {status:?}"
            );
        }
    }

    fn sample_video_meta() -> VideoMeta {
        VideoMeta {
            id: "BV1xx".into(),
            title: "t".into(),
            uploader: None,
            thumbnail: None,
            duration_secs: None,
            webpage_url: "https://www.bilibili.com/video/BV1xx".into(),
            pages: vec![],
            formats: vec![],
            audio_formats: vec![],
            platform: "bilibili".into(),
        }
    }

    #[test]
    fn migrates_old_db_without_audio_format_column() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("old.db");
        // Simulate a pre-0.3.1 database: jobs table without audio_format.
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(
                "CREATE TABLE jobs (
                    id TEXT PRIMARY KEY,
                    url TEXT NOT NULL,
                    video_id TEXT NOT NULL,
                    page_index INTEGER NOT NULL,
                    format_id TEXT NOT NULL,
                    title TEXT NOT NULL,
                    output_template TEXT NOT NULL,
                    status TEXT NOT NULL,
                    progress REAL NOT NULL DEFAULT 0,
                    error TEXT,
                    output_path TEXT,
                    created_at TEXT NOT NULL,
                    updated_at TEXT NOT NULL
                );",
            )
            .unwrap();
        }

        let db = Db::open_with_outcome(&path).unwrap().0;
        assert!(column_exists(&db.conn, "jobs", "audio_format").unwrap());
        // The migrated column must be usable end to end.
        let mut job = sample_job_for_db("migrated-job");
        job.audio_format = Some("m4a".into());
        db.insert_job(&job).unwrap();
        let loaded = db
            .list_jobs()
            .unwrap()
            .into_iter()
            .find(|j| j.id == "migrated-job")
            .unwrap();
        assert_eq!(loaded.audio_format.as_deref(), Some("m4a"));
    }

    #[test]
    fn migrates_batch_and_platform_columns_and_backfills_legacy_rows() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("legacy.db");
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(
                "CREATE TABLE jobs (
                    id TEXT PRIMARY KEY,
                    url TEXT NOT NULL,
                    video_id TEXT NOT NULL,
                    page_index INTEGER NOT NULL,
                    format_id TEXT NOT NULL,
                    title TEXT NOT NULL,
                    output_template TEXT NOT NULL,
                    status TEXT NOT NULL,
                    progress REAL NOT NULL DEFAULT 0,
                    error TEXT,
                    output_path TEXT,
                    created_at TEXT NOT NULL,
                    updated_at TEXT NOT NULL
                );
                INSERT INTO jobs (
                    id, url, video_id, page_index, format_id, title, output_template,
                    status, progress, created_at, updated_at
                ) VALUES (
                    'legacy-1', 'https://www.bilibili.com/video/BV1xx', 'BV1xx', 1, '80',
                    'legacy', '%(title)s.%(ext)s', 'done', 1.0,
                    '2026-01-01 00:00:00', '2026-01-01 00:00:00'
                );",
            )
            .unwrap();
        }
        let db = Db::open_with_outcome(&path).unwrap().0;
        assert!(column_exists(&db.conn, "jobs", "batch_id").unwrap());
        assert!(column_exists(&db.conn, "jobs", "platform").unwrap());

        let legacy = db.get_job("legacy-1").unwrap();
        assert_eq!(
            legacy.platform, "bilibili",
            "legacy rows backfill as bilibili"
        );
        assert!(legacy.batch_id.is_none(), "legacy rows stay standalone");

        let mut job = sample_job_for_db("batched-1");
        job.batch_id = Some("batch-1".into());
        db.insert_job(&job).unwrap();
        let loaded = db.get_job("batched-1").unwrap();
        assert_eq!(loaded.batch_id.as_deref(), Some("batch-1"));
        assert_eq!(loaded.platform, "bilibili");

        // The column is a real stored value, not a hardcoded "bilibili" on read.
        job.id = "other-platform".into();
        job.platform = "youtube".into();
        db.insert_job(&job).unwrap();
        let stored = db.get_job("other-platform").unwrap();
        assert_eq!(stored.platform, "youtube");
        assert_eq!(stored.batch_id.as_deref(), Some("batch-1"));
    }

    #[test]
    fn migrates_a_previous_release_schema_and_reopens_idempotently() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("previous.db");
        {
            let conn = Connection::open(&path).unwrap();
            // v0.4.10-shaped jobs table: every old column, neither batch_id nor platform.
            conn.execute_batch(
                "CREATE TABLE jobs (
                    id TEXT PRIMARY KEY,
                    url TEXT NOT NULL,
                    video_id TEXT NOT NULL,
                    page_index INTEGER NOT NULL,
                    format_id TEXT NOT NULL,
                    audio_format TEXT,
                    thumbnail_url TEXT,
                    duration_secs INTEGER,
                    file_size INTEGER,
                    title TEXT NOT NULL,
                    uploader TEXT,
                    output_template TEXT NOT NULL,
                    status TEXT NOT NULL,
                    progress REAL NOT NULL DEFAULT 0,
                    error TEXT,
                    output_path TEXT,
                    output_path_exact BLOB,
                    created_at TEXT NOT NULL,
                    updated_at TEXT NOT NULL
                );
                CREATE INDEX idx_jobs_dedupe
                  ON jobs(video_id, page_index, format_id, status);
                INSERT INTO jobs (
                    id, url, video_id, page_index, format_id, title, uploader,
                    output_template, status, progress, file_size, created_at, updated_at
                ) VALUES (
                    'prev-1', 'https://www.bilibili.com/video/BV1prev', 'BV1prev', 1,
                    '80', 'previous release', 'up', '%(title)s.%(ext)s', 'done', 1.0,
                    4096, '2026-01-01 00:00:00', '2026-01-01 00:00:00'
                );",
            )
            .unwrap();
        }
        {
            // The fixture must carry the old dedupe index, or the post-open
            // absence assertion below could never fail.
            let conn = Connection::open(&path).unwrap();
            let old_index: Option<String> = conn
                .query_row(
                    "SELECT name FROM sqlite_master WHERE type='index' AND name='idx_jobs_dedupe'",
                    [],
                    |row| row.get(0),
                )
                .optional()
                .unwrap();
            assert_eq!(old_index.as_deref(), Some("idx_jobs_dedupe"));
        }
        let db = Db::open_with_outcome(&path).unwrap().0;
        assert!(column_exists(&db.conn, "jobs", "batch_id").unwrap());
        assert!(column_exists(&db.conn, "jobs", "platform").unwrap());
        let old_index: Option<String> = db
            .conn
            .query_row(
                "SELECT name FROM sqlite_master WHERE type='index' AND name='idx_jobs_dedupe'",
                [],
                |row| row.get(0),
            )
            .optional()
            .unwrap();
        assert!(
            old_index.is_none(),
            "the previous release's dedupe index must be dropped on migration"
        );
        let new_index: Option<String> = db
            .conn
            .query_row(
                "SELECT name FROM sqlite_master WHERE type='index' AND name='idx_jobs_dedupe_platform'",
                [],
                |row| row.get(0),
            )
            .optional()
            .unwrap();
        assert_eq!(new_index.as_deref(), Some("idx_jobs_dedupe_platform"));

        let loaded = db.get_job("prev-1").unwrap();
        assert_eq!(loaded.platform, "bilibili");
        assert_eq!(loaded.uploader, "up");
        assert_eq!(loaded.file_size, Some(4096));
        assert!(loaded.batch_id.is_none());
        let listed = db.list_jobs().unwrap();
        assert_eq!(listed.len(), 1, "list_jobs must read the migrated columns");
        assert_eq!(listed[0].platform, "bilibili");
        drop(db);

        // Re-opening an already-migrated database must be a no-op.
        let reopened = Db::open_with_outcome(&path).unwrap().0;
        let again = reopened.get_job("prev-1").unwrap();
        assert_eq!(again.platform, "bilibili");
        assert_eq!(again.file_size, Some(4096));
        let old_after_reopen: Option<String> = reopened
            .conn
            .query_row(
                "SELECT name FROM sqlite_master WHERE type='index' AND name='idx_jobs_dedupe'",
                [],
                |row| row.get(0),
            )
            .optional()
            .unwrap();
        assert!(old_after_reopen.is_none());
    }

    #[test]
    fn each_new_column_migrates_independently_from_a_partial_schema() {
        for (present, missing) in [
            ("batch_id TEXT", "platform"),
            ("platform TEXT NOT NULL DEFAULT 'bilibili'", "batch_id"),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("partial.db");
            {
                let conn = Connection::open(&path).unwrap();
                conn.execute_batch(&format!(
                    "CREATE TABLE jobs (
                        id TEXT PRIMARY KEY,
                        url TEXT NOT NULL,
                        video_id TEXT NOT NULL,
                        page_index INTEGER NOT NULL,
                        format_id TEXT NOT NULL,
                        audio_format TEXT,
                        thumbnail_url TEXT,
                        duration_secs INTEGER,
                        file_size INTEGER,
                        title TEXT NOT NULL,
                        uploader TEXT,
                        {present},
                        output_template TEXT NOT NULL,
                        status TEXT NOT NULL,
                        progress REAL NOT NULL DEFAULT 0,
                        error TEXT,
                        output_path TEXT,
                        output_path_exact BLOB,
                        created_at TEXT NOT NULL,
                        updated_at TEXT NOT NULL
                    );
                    INSERT INTO jobs (
                        id, url, video_id, page_index, format_id, title,
                        output_template, status, progress, created_at, updated_at
                    ) VALUES (
                        'partial-1', 'https://www.bilibili.com/video/BV1partial', 'BV1partial',
                        1, '80', 'partial', '%(title)s.%(ext)s', 'done', 1.0,
                        '2026-01-01 00:00:00', '2026-01-01 00:00:00'
                    );"
                ))
                .unwrap();
            }
            let db = Db::open_with_outcome(&path).unwrap().0;
            assert!(
                column_exists(&db.conn, "jobs", missing).unwrap(),
                "missing {missing} must be added even when its sibling column is already present"
            );
            let loaded = db.get_job("partial-1").unwrap();
            assert_eq!(loaded.platform, "bilibili");
            assert!(loaded.batch_id.is_none());
            assert_eq!(db.list_jobs().unwrap().len(), 1);
        }
    }

    #[test]
    fn open_purges_legacy_resolve_cache_keys() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.db");
        let db = Db::open_with_outcome(&path).unwrap().0;
        let meta = sample_video_meta();
        // Fresh timestamps for every row: the B14 TTL sweep must not be the
        // reason the legacy rows disappear — only the legacy-key predicate
        // explains their removal, so this test keeps pinning that purge.
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        db.upsert_resolve_cache("bilibili:bv1xx", &meta, now)
            .unwrap();
        db.upsert_resolve_cache("bilibili:bv1xx:guest", &meta, now)
            .unwrap();
        db.upsert_resolve_cache("bilibili:bv1xx:guest_g2", &meta, now)
            .unwrap();
        db.upsert_resolve_cache("bilibili:bv1xx:guest_g3", &meta, now)
            .unwrap();
        db.upsert_resolve_cache("bilibili:bv1xx:guest_g4", &meta, now)
            .unwrap();
        db.upsert_resolve_cache("bilibili:bv1xx:authed_g3", &meta, now)
            .unwrap();
        db.upsert_resolve_cache("bilibili:bv1xx:authed_g4", &meta, now)
            .unwrap();
        drop(db);

        let db2 = Db::open_with_outcome(&path).unwrap().0;
        assert!(db2.get_resolve_cache("bilibili:bv1xx").unwrap().is_none());
        assert!(
            db2.get_resolve_cache("bilibili:bv1xx:guest")
                .unwrap()
                .is_none()
        );
        assert!(
            db2.get_resolve_cache("bilibili:bv1xx:guest_g2")
                .unwrap()
                .is_none()
        );
        assert!(
            db2.get_resolve_cache("bilibili:bv1xx:guest_g3")
                .unwrap()
                .is_none()
        );
        assert!(
            db2.get_resolve_cache("bilibili:bv1xx:authed_g3")
                .unwrap()
                .is_none()
        );
        assert!(
            db2.get_resolve_cache("bilibili:bv1xx:guest_g4")
                .unwrap()
                .is_some()
        );
        assert!(
            db2.get_resolve_cache("bilibili:bv1xx:authed_g4")
                .unwrap()
                .is_some()
        );
    }

    /// F2: a contended write lock must wait, not fail the first statement
    /// (a startup failure shape the B14 review flagged). rusqlite 0.44 arms
    /// a 5-second busy handler inside Connection::open itself — the F2 note
    /// predated that upgrade — so this pins the inherited default, not a
    /// setting of this module's. What it actually guards is the open path
    /// losing the arming (a hand-rolled open, an override to zero). The
    /// value read is deliberately blunt: if upstream ever re-arms through a
    /// busy_handler callback instead of the timeout deadline, the pragma
    /// reads 0 and this pin goes red even though behavior is equivalent —
    /// revisit the pin (not the code) in that case.
    ///
    /// Value: protects=the busy handler every connection starts with;
    /// fails_when=the connection keeps SQLite's zero timeout and a
    /// contended lock errors instantly; why_new=the startup sweep runs under
    /// the very lock a second instance can hold; seam=none
    #[test]
    fn opening_sets_a_busy_timeout() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open_with_outcome(&dir.path().join("jobs.db"))
            .unwrap()
            .0;
        let timeout_ms: i64 = db
            .conn
            .query_row("PRAGMA busy_timeout", [], |r| r.get(0))
            .unwrap();
        assert_eq!(
            timeout_ms, 5000,
            "every connection must open with the busy handler armed"
        );
    }

    #[test]
    fn resolve_cache_roundtrip_and_overwrite() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open_with_outcome(&dir.path().join("jobs.db"))
            .unwrap()
            .0;
        let meta = sample_video_meta();
        db.upsert_resolve_cache("bilibili:bv1xx:guest_g4", &meta, 100)
            .unwrap();
        let (got, at) = db
            .get_resolve_cache("bilibili:bv1xx:guest_g4")
            .unwrap()
            .unwrap();
        assert_eq!(got.id, "BV1xx");
        assert_eq!(at, 100);
        let mut meta2 = meta.clone();
        meta2.title = "t2".into();
        db.upsert_resolve_cache("bilibili:bv1xx:guest_g4", &meta2, 200)
            .unwrap();
        let (got2, at2) = db
            .get_resolve_cache("bilibili:bv1xx:guest_g4")
            .unwrap()
            .unwrap();
        assert_eq!(got2.title, "t2");
        assert_eq!(at2, 200);
    }

    #[test]
    fn resolve_cache_corrupt_json_treated_as_miss() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open_with_outcome(&dir.path().join("jobs.db"))
            .unwrap()
            .0;
        db.conn
            .execute(
                "INSERT INTO resolve_cache (cache_key, meta_json, fetched_at) VALUES (?1, ?2, ?3)",
                params!["bilibili:bv1xx:guest_g4", "{not json", 100_i64],
            )
            .unwrap();
        assert!(
            db.get_resolve_cache("bilibili:bv1xx:guest_g4")
                .unwrap()
                .is_none()
        );
        assert!(
            db.get_resolve_cache("bilibili:bv1xx:guest")
                .unwrap()
                .is_none()
        );
    }

    /// B14: resolve_cache rows used to live forever — the TTL was only a
    /// read-time freshness check, so nothing ever deleted an expired row.
    ///
    /// Value: protects=try_open's expired-row sweep; fails_when=a row older
    /// than RESOLVE_CACHE_TTL_SECS survives a reopen (fresh rows must stay);
    /// why_new=the table only ever grew across launches (B14);
    /// seam=none
    #[test]
    fn reopening_sweeps_expired_resolve_cache_rows() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("jobs.db");
        // Anchor on the real clock: the sweep's cutoff is computed from
        // SystemTime at open, so a hardcoded timestamp would drift in or out
        // of the TTL window as wall-clock time passes. Rows sit well inside
        // their side of the boundary (±60s): the reopen sweep re-reads the
        // clock, so an exact-boundary row cannot be observed reliably here —
        // a second ticking over between the two opens moves the cutoff past
        // it (this exact flake bit the Linux CI runner).
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        let meta = sample_video_meta();
        {
            let db = Db::open_with_outcome(&path).unwrap().0;
            db.upsert_resolve_cache(
                "bilibili:old:guest_g4",
                &meta,
                now - resolve_cache::RESOLVE_CACHE_TTL_SECS as i64 - 60,
            )
            .unwrap();
            db.upsert_resolve_cache("bilibili:fresh:guest_g4", &meta, now)
                .unwrap();
        }
        let db = Db::open_with_outcome(&path).unwrap().0;
        assert!(
            db.get_resolve_cache("bilibili:old:guest_g4")
                .unwrap()
                .is_none(),
            "an expired row must be swept at open"
        );
        assert!(
            db.get_resolve_cache("bilibili:fresh:guest_g4")
                .unwrap()
                .is_some(),
            "a fresh row must survive the sweep"
        );
    }

    /// B14: the TTL predicate is strict (`<`): a row exactly at the cutoff
    /// stays, and at that same fixed clock `is_fresh`'s `<=` judges it fresh
    /// — the sweep's delete boundary sits one second beyond the read's fresh
    /// boundary, so nothing survives the sweep while reading stale. Pinned
    /// through the sweep's `now` seam with a fixed clock: a
    /// reopen-based test cannot observe the exact boundary because the sweep
    /// recomputes the clock at open time.
    ///
    /// Value: protects=the strict `<` in sweep_resolve_cache; fails_when=the
    /// predicate becomes `<=` and the cutoff row is deleted;
    /// why_new=fable review asked for the boundary; the first version pinned
    /// it across a reopen and flaked on Linux when the wall clock ticked;
    /// seam=sweep_resolve_cache's now parameter
    #[test]
    fn the_ttl_boundary_is_strict() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open_with_outcome(&dir.path().join("jobs.db"))
            .unwrap()
            .0;
        let now = 1_800_000_000_i64;
        let ttl = resolve_cache::RESOLVE_CACHE_TTL_SECS as i64;
        let meta = sample_video_meta();
        db.upsert_resolve_cache("bilibili:edge:guest_g4", &meta, now - ttl)
            .unwrap();
        db.upsert_resolve_cache("bilibili:old:guest_g4", &meta, now - ttl - 1)
            .unwrap();
        db.upsert_resolve_cache("bilibili:fresh:guest_g4", &meta, now)
            .unwrap();

        Db::sweep_resolve_cache(&db.conn, now).unwrap();

        assert!(
            db.get_resolve_cache("bilibili:edge:guest_g4")
                .unwrap()
                .is_some(),
            "a row exactly at the cutoff must survive the strict < sweep"
        );
        assert!(
            db.get_resolve_cache("bilibili:old:guest_g4")
                .unwrap()
                .is_none(),
            "a row one second past the cutoff must be swept"
        );
        assert!(
            db.get_resolve_cache("bilibili:fresh:guest_g4")
                .unwrap()
                .is_some(),
            "a fresh row must survive the sweep"
        );
    }

    /// B13: the progress tick's narrow write promotes pending→running, but
    /// never resurrects a paused row or a vanished id.
    ///
    /// Value: protects=the WHERE status guard in update_job_progress;
    /// fails_when=a tick flips a paused row back to running or overwrites
    /// its progress; why_new=the tick write merged the read+guard+write into
    /// one statement (B13); seam=none
    #[test]
    fn update_job_progress_promotes_pending_and_skips_paused() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open_with_outcome(&dir.path().join("jobs.db"))
            .unwrap()
            .0;
        let mut job = sample_job_for_db("job-1");
        job.status = JobStatus::Pending;
        job.progress = 0.0;
        db.insert_job(&job).unwrap();

        assert!(
            db.update_job_progress("job-1", 0.25).unwrap(),
            "a pending row is promoted to running by the first tick"
        );
        let promoted = db.get_job("job-1").unwrap();
        assert_eq!(promoted.status, JobStatus::Running);
        assert!((promoted.progress - 0.25).abs() < 1e-9);

        // A pause lands between ticks: the next tick must not resurrect the
        // row, and the paused row's progress must survive untouched.
        let mut paused = promoted;
        paused.status = JobStatus::Paused;
        db.update_job(&paused).unwrap();
        assert!(
            !db.update_job_progress("job-1", 0.5).unwrap(),
            "a paused row must reject the tick write"
        );
        let after = db.get_job("job-1").unwrap();
        assert_eq!(after.status, JobStatus::Paused);
        assert!(
            (after.progress - 0.25).abs() < 1e-9,
            "the rejected tick must not write"
        );

        assert!(
            !db.update_job_progress("job-missing", 0.5).unwrap(),
            "a vanished id is a no-op, not an error"
        );
    }

    /// B14: the table is capped at RESOLVE_CACHE_MAX_ROWS at open — beyond
    /// the TTL, an unbounded table was itself the risk (one serialized
    /// VideoMeta per row, two rows per resolve).
    ///
    /// Value: protects=the startup cap trim; fails_when=more than
    /// RESOLVE_CACHE_MAX_ROWS rows survive a reopen, or the trim keeps
    /// stale rows over fresh ones (recency is fetched_at, LRU-by-write);
    /// why_new=the table only ever grew across launches (B14);
    /// seam=none
    #[test]
    fn reopening_trims_resolve_cache_to_the_cap() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("jobs.db");
        let cap = resolve_cache::RESOLVE_CACHE_MAX_ROWS as i64;
        let meta = sample_video_meta();
        // Anchor on the real clock and keep every row in the past, well
        // inside the TTL window: the trim must be the only thing deleting
        // rows here — the TTL sweep must not eat into the count and mask a
        // broken cap.
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        {
            let db = Db::open_with_outcome(&path).unwrap().0;
            for i in 0..cap + 5 {
                db.upsert_resolve_cache(
                    &format!("bilibili:v{i}:guest_g4"),
                    &meta,
                    now - 60 - (cap + 5) + i,
                )
                .unwrap();
            }
        }
        let db = Db::open_with_outcome(&path).unwrap().0;
        let count: i64 = db
            .conn
            .query_row("SELECT COUNT(*) FROM resolve_cache", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, cap, "the cap must hold after the startup trim");
        assert!(
            db.get_resolve_cache("bilibili:v0:guest_g4")
                .unwrap()
                .is_none(),
            "the oldest rows must go first"
        );
        assert!(
            db.get_resolve_cache(&format!("bilibili:v{}:guest_g4", cap + 4))
                .unwrap()
                .is_some(),
            "the newest rows must survive the trim"
        );
        // ==cap: the trim must be a no-op at exactly the cap — an off-by-one
        // in the comparison or the OFFSET would eat a row here.
        let dir2 = tempfile::tempdir().unwrap();
        let path2 = dir2.path().join("jobs.db");
        {
            let db = Db::open_with_outcome(&path2).unwrap().0;
            for i in 0..cap {
                db.upsert_resolve_cache(
                    &format!("bilibili:e{i}:guest_g4"),
                    &meta,
                    now - 60 - (cap + 5) + i,
                )
                .unwrap();
            }
        }
        let db = Db::open_with_outcome(&path2).unwrap().0;
        let count: i64 = db
            .conn
            .query_row("SELECT COUNT(*) FROM resolve_cache", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, cap, "exactly-cap tables must not be trimmed");
        assert!(
            db.get_resolve_cache("bilibili:e0:guest_g4")
                .unwrap()
                .is_some(),
            "no row may go at exactly the cap"
        );
    }

    fn sample_job(format_id: &str) -> DownloadJob {
        DownloadJob {
            id: "job-1".into(),
            url: "https://www.bilibili.com/video/BV1xx".into(),
            video_id: "BV1xx".into(),
            page_index: 1,
            format_id: format_id.into(),
            audio_format: None,
            title: "demo".into(),
            uploader: String::new(),
            output_template: "%(title)s [%(id)s].%(ext)s".into(),
            status: JobStatus::Done,
            progress: 1.0,
            error: None,
            output_path: Some("virtual/demo.mp4".into()),
            thumbnail_url: None,
            duration_secs: None,
            file_size: None,
            created_at: None,
            batch_id: None,
            platform: "bilibili".into(),
            updated_at: None,
            package: None,
        }
    }

    fn sample_job_for_db(id: &str) -> DownloadJob {
        DownloadJob {
            id: id.into(),
            url: "https://www.bilibili.com/video/BV1xx".into(),
            video_id: "BV1xx".into(),
            page_index: 1,
            format_id: "80".into(),
            audio_format: None,
            title: "demo".into(),
            uploader: String::new(),
            output_template: "%(title)s [%(id)s].%(ext)s".into(),
            status: JobStatus::Pending,
            progress: 0.0,
            error: None,
            output_path: None,
            thumbnail_url: None,
            duration_secs: None,
            file_size: None,
            created_at: None,
            batch_id: None,
            platform: "bilibili".into(),
            updated_at: None,
            package: None,
        }
    }

    #[test]
    fn find_job_conflict_detects_done_job() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open_with_outcome(&dir.path().join("jobs.db"))
            .unwrap()
            .0;
        db.insert_job(&sample_job("80")).unwrap();
        assert_eq!(
            db.find_job_conflict("bilibili", "BV1xx", 1, "80", None)
                .unwrap(),
            JobConflict::Done
        );
    }

    #[test]
    fn find_job_conflict_distinguishes_audio_containers() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open_with_outcome(&dir.path().join("jobs.db"))
            .unwrap()
            .0;
        let mut m4a = sample_job("bestaudio");
        m4a.audio_format = Some("m4a".into());
        db.insert_job(&m4a).unwrap();
        assert_eq!(
            db.find_job_conflict("bilibili", "BV1xx", 1, "bestaudio", Some("m4a"))
                .unwrap(),
            JobConflict::Done
        );
        // Same tier, different container: not the same file.
        assert_eq!(
            db.find_job_conflict("bilibili", "BV1xx", 1, "bestaudio", Some("mp3"))
                .unwrap(),
            JobConflict::None
        );
        assert_eq!(
            db.find_job_conflict("bilibili", "BV1xx", 1, "bestaudio", None)
                .unwrap(),
            JobConflict::None
        );
    }

    #[test]
    fn has_active_job_distinguishes_video_and_audio() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open_with_outcome(&dir.path().join("jobs.db"))
            .unwrap()
            .0;

        let mut audio = sample_job_for_db("audio-1");
        audio.audio_format = Some("m4a".into());
        db.insert_job(&audio).unwrap();

        // A pending audio job blocks another audio request, but not a video one.
        assert!(
            db.has_active_job("bilibili", "BV1xx", 1, Some("m4a"))
                .unwrap()
        );
        assert!(!db.has_active_job("bilibili", "BV1xx", 1, None).unwrap());

        let mut video = sample_job_for_db("video-1");
        video.audio_format = None;
        db.insert_job(&video).unwrap();

        assert!(db.has_active_job("bilibili", "BV1xx", 1, None).unwrap());
        assert!(
            db.has_active_job("bilibili", "BV1xx", 1, Some("m4a"))
                .unwrap()
        );
    }

    /// The update install gate's count is the aggregate over the two active
    /// status strings `status_to_str` writes; every other status stays out.
    #[test]
    fn count_active_jobs_counts_running_and_pending_only() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open_with_outcome(&dir.path().join("jobs.db"))
            .unwrap()
            .0;
        let job = |id: &str, status: JobStatus| {
            let mut job = sample_job_for_db(id);
            job.status = status;
            job
        };
        db.insert_job(&job("run", JobStatus::Running)).unwrap();
        db.insert_job(&job("pending", JobStatus::Pending)).unwrap();
        db.insert_job(&job("paused", JobStatus::Paused)).unwrap();
        db.insert_job(&job("done", JobStatus::Done)).unwrap();
        db.insert_job(&job("failed", JobStatus::Failed)).unwrap();

        assert_eq!(db.count_active_jobs().unwrap(), 2);
    }

    #[test]
    fn youtube_conflict_tolerates_selector_drift_but_not_quality_change() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open_with_outcome(&dir.path().join("jobs.db"))
            .unwrap()
            .0;
        let mut done = sample_job_for_db("yt-done");
        done.video_id = "dQw4w9WgXcQ".into();
        done.platform = "youtube".into();
        done.format_id = "299+bestaudio[ext=m4a]/299+bestaudio".into();
        done.status = JobStatus::Done;
        done.output_path = Some("virtual/yt.mp4".into());
        db.insert_job(&done).unwrap();

        assert_eq!(
            db.find_job_conflict(
                "youtube",
                "dQw4w9WgXcQ",
                1,
                "299+bestaudio/299+bestaudio/bestvideo[height<=1080]+bestaudio",
                None,
            )
            .unwrap(),
            JobConflict::Done,
            "selector fallback drift for the same leading format must still conflict"
        );
        assert_eq!(
            db.find_job_conflict(
                "youtube",
                "dQw4w9WgXcQ",
                1,
                "616+bestaudio[ext=m4a]/616+bestaudio",
                None,
            )
            .unwrap(),
            JobConflict::None,
            "a different video quality/format must stay distinct"
        );
        assert_eq!(
            db.find_job_conflict("youtube", "dQw4w9WgXcQ", 1, "251", Some("m4a"))
                .unwrap(),
            JobConflict::None,
            "video vs audio stays distinct"
        );
        assert_eq!(
            db.find_job_conflict("youtube", "dQw4w9WgXcQ", 1, "bestaudio", Some("m4a"))
                .unwrap(),
            JobConflict::None,
            "a video row must not satisfy a generic batch audio request"
        );
    }

    #[test]
    fn youtube_batch_generic_selector_conflicts_with_single_same_quality() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open_with_outcome(&dir.path().join("jobs.db"))
            .unwrap()
            .0;
        let mut single = sample_job_for_db("yt-single");
        single.video_id = "dQw4w9WgXcQ".into();
        single.platform = "youtube".into();
        single.format_id = "299+bestaudio[ext=m4a]/299+bestaudio/bestvideo[height<=1080]+bestaudio[ext=m4a]/bestvideo[height<=1080]+bestaudio/best[height<=1080]".into();
        single.status = JobStatus::Done;
        single.output_path = Some("virtual/single.mp4".into());
        db.insert_job(&single).unwrap();

        let vh1080 = "bestvideo[height<=1080][ext=mp4]+bestaudio[ext=m4a]/bestvideo[height<=1080]+bestaudio[ext=m4a]/bestvideo[height<=1080]+bestaudio/best[height<=1080]";
        assert_eq!(
            db.find_job_conflict("youtube", "dQw4w9WgXcQ", 1, vh1080, None)
                .unwrap(),
            JobConflict::Done,
            "a batch 1080p selector must match an existing single 1080p row"
        );
        let vh720 = "bestvideo[height<=720][ext=mp4]+bestaudio[ext=m4a]/bestvideo[height<=720]+bestaudio[ext=m4a]/bestvideo[height<=720]+bestaudio/best[height<=720]";
        assert_eq!(
            db.find_job_conflict("youtube", "dQw4w9WgXcQ", 1, vh720, None)
                .unwrap(),
            JobConflict::None,
            "a different batch quality must stay distinct"
        );
        assert_eq!(
            db.find_job_conflict(
                "youtube",
                "dQw4w9WgXcQ",
                1,
                "137+bestaudio[ext=m4a]/137+bestaudio/bestvideo[height<=1080]+bestaudio[ext=m4a]/bestvideo[height<=1080]+bestaudio/best[height<=1080]",
                None,
            )
            .unwrap(),
            JobConflict::None,
            "two distinct exact format ids at the same height must stay distinct"
        );

        let mut audio = sample_job_for_db("yt-audio");
        audio.video_id = "ABCDEFGHIJK".into();
        audio.platform = "youtube".into();
        audio.format_id = "251".into();
        audio.audio_format = Some("m4a".into());
        audio.status = JobStatus::Done;
        audio.output_path = Some("virtual/audio.m4a".into());
        db.insert_job(&audio).unwrap();
        assert_eq!(
            db.find_job_conflict("youtube", "ABCDEFGHIJK", 1, "bestaudio", Some("m4a"))
                .unwrap(),
            JobConflict::Done,
            "batch bestaudio m4a must match an existing exact m4a audio row"
        );
        assert_eq!(
            db.find_job_conflict("youtube", "ABCDEFGHIJK", 1, "bestaudio", Some("mp3"))
                .unwrap(),
            JobConflict::None,
            "container still distinguishes audio conflicts"
        );

        // Reverse direction: a stored generic batch selector must also match
        // a later single-video exact-id request at the same quality.
        let mut batch_video = sample_job_for_db("yt-batch-video");
        batch_video.video_id = "ABCDEFGHIJL".into();
        batch_video.platform = "youtube".into();
        batch_video.format_id = vh1080.into();
        batch_video.status = JobStatus::Done;
        batch_video.output_path = Some("virtual/batch.mp4".into());
        db.insert_job(&batch_video).unwrap();
        assert_eq!(
            db.find_job_conflict(
                "youtube",
                "ABCDEFGHIJL",
                1,
                "299+bestaudio[ext=m4a]/299+bestaudio/bestvideo[height<=1080]+bestaudio[ext=m4a]/bestvideo[height<=1080]+bestaudio/best[height<=1080]",
                None,
            )
            .unwrap(),
            JobConflict::Done,
            "a stored batch 1080p row must match a single 1080p request"
        );
        assert_eq!(
            db.find_job_conflict(
                "youtube",
                "ABCDEFGHIJL",
                1,
                "137+bestaudio[ext=m4a]/137+bestaudio/bestvideo[height<=720]+bestaudio[ext=m4a]/bestvideo[height<=720]+bestaudio/best[height<=720]",
                None,
            )
            .unwrap(),
            JobConflict::None
        );
        let mut batch_audio = sample_job_for_db("yt-batch-audio");
        batch_audio.video_id = "ABCDEFGHIJM".into();
        batch_audio.platform = "youtube".into();
        batch_audio.format_id = "bestaudio".into();
        batch_audio.audio_format = Some("m4a".into());
        batch_audio.status = JobStatus::Done;
        batch_audio.output_path = Some("virtual/batch.m4a".into());
        db.insert_job(&batch_audio).unwrap();
        assert_eq!(
            db.find_job_conflict("youtube", "ABCDEFGHIJM", 1, "251", Some("m4a"))
                .unwrap(),
            JobConflict::Done,
            "a stored bestaudio m4a row must match a single exact m4a request"
        );
    }

    #[test]
    fn find_job_conflict_none_for_different_format() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open_with_outcome(&dir.path().join("jobs.db"))
            .unwrap()
            .0;
        db.insert_job(&sample_job("80")).unwrap();
        assert_eq!(
            db.find_job_conflict("bilibili", "BV1xx", 1, "64", None)
                .unwrap(),
            JobConflict::None
        );
    }

    #[test]
    fn find_job_conflict_prefers_active_over_done() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open_with_outcome(&dir.path().join("jobs.db"))
            .unwrap()
            .0;
        db.insert_job(&sample_job("80")).unwrap();
        assert_eq!(
            db.find_job_conflict("bilibili", "BV1xx", 1, "80", None)
                .unwrap(),
            JobConflict::Done
        );

        let mut running = sample_job("80");
        running.id = "job-2".into();
        running.status = JobStatus::Running;
        running.progress = 0.3;
        running.output_path = None;
        db.insert_job(&running).unwrap();
        assert_eq!(
            db.find_job_conflict("bilibili", "BV1xx", 1, "80", None)
                .unwrap(),
            JobConflict::Active
        );
    }

    #[test]
    fn platform_scopes_conflicts_active_jobs_and_done_outputs() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open_with_outcome(&dir.path().join("jobs.db"))
            .unwrap()
            .0;
        let new_index: Option<String> = db
            .conn
            .query_row(
                "SELECT name FROM sqlite_master WHERE type='index' AND name='idx_jobs_dedupe_platform'",
                [],
                |row| row.get(0),
            )
            .optional()
            .unwrap();
        assert_eq!(new_index.as_deref(), Some("idx_jobs_dedupe_platform"));
        let mut bili = sample_job("80");
        bili.id = "bili-done".into();
        bili.video_id = "sameid".into();
        bili.platform = "bilibili".into();
        bili.output_path = Some("virtual/bili.mp4".into());
        db.insert_job(&bili).unwrap();

        assert_eq!(
            db.find_job_conflict("youtube", "sameid", 1, "80", None)
                .unwrap(),
            JobConflict::None,
            "a Bilibili done row must not conflict with YouTube"
        );
        assert!(
            !db.has_active_job("youtube", "sameid", 1, None).unwrap(),
            "Bilibili history must not make YouTube look active"
        );
        assert!(!db.has_active_job("bilibili", "sameid", 1, None).unwrap());
        assert_eq!(
            db.find_done_output_paths("youtube", "sameid", 1).unwrap(),
            Vec::<PathBuf>::new()
        );
        assert_eq!(
            db.find_done_output_paths("bilibili", "sameid", 1).unwrap(),
            vec![PathBuf::from("virtual/bili.mp4")]
        );

        let mut yt = sample_job_for_db("yt-active");
        yt.video_id = "sameid".into();
        yt.platform = "youtube".into();
        db.insert_job(&yt).unwrap();
        assert!(db.has_active_job("youtube", "sameid", 1, None).unwrap());
        assert!(
            !db.has_active_job("bilibili", "sameid", 1, None).unwrap(),
            "the YouTube active row must not block a Bilibili job"
        );
    }

    #[test]
    fn insert_update_and_list_jobs() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open_with_outcome(&dir.path().join("jobs.db"))
            .unwrap()
            .0;
        let mut job = sample_job("80");
        job.status = JobStatus::Pending;
        job.progress = 0.0;
        db.insert_job(&job).unwrap();

        job.status = JobStatus::Running;
        job.progress = 0.5;
        db.update_job(&job).unwrap();

        let jobs = db.list_jobs().unwrap();
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].status, JobStatus::Running);
        assert!((jobs[0].progress - 0.5).abs() < f64::EPSILON);
    }

    #[test]
    fn delete_finished_jobs_removes_done_and_failed_keeps_pending_running_paused() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open_with_outcome(&dir.path().join("jobs.db"))
            .unwrap()
            .0;

        let mut pending = sample_job_for_db("p1");
        pending.status = JobStatus::Pending;
        db.insert_job(&pending).unwrap();

        let mut running = sample_job_for_db("r1");
        running.status = JobStatus::Running;
        db.insert_job(&running).unwrap();

        // A paused row's work dir holds the partial files resume needs; clearing
        // history must never delete it (the paused status is a new row state).
        let mut paused = sample_job_for_db("pa1");
        paused.status = JobStatus::Paused;
        db.insert_job(&paused).unwrap();

        let mut done = sample_job_for_db("d1");
        done.status = JobStatus::Done;
        done.output_path = Some("/tmp/keep-me.mp4".into());
        db.insert_job(&done).unwrap();

        let mut failed = sample_job_for_db("f1");
        failed.status = JobStatus::Failed;
        failed.error = Some("用户取消下载".into());
        db.insert_job(&failed).unwrap();

        let mut cleared = db.delete_finished_jobs().unwrap();
        cleared.sort();
        assert_eq!(cleared, vec!["d1".to_string(), "f1".to_string()]);

        let jobs = db.list_jobs().unwrap();
        assert_eq!(jobs.len(), 3);
        assert!(jobs.iter().any(|j| j.id == "p1"));
        assert!(jobs.iter().any(|j| j.id == "r1"));
        assert!(jobs.iter().any(|j| j.id == "pa1"));
        assert!(!jobs.iter().any(|j| j.id == "d1" || j.id == "f1"));
    }

    #[test]
    fn delete_finished_jobs_for_keeps_other_platforms_history() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open_with_outcome(&dir.path().join("jobs.db"))
            .unwrap()
            .0;
        for (id, platform, status) in [
            ("b-done", "bilibili", JobStatus::Done),
            ("b-failed", "bilibili", JobStatus::Failed),
            ("y-done", "youtube", JobStatus::Done),
            ("y-failed", "youtube", JobStatus::Failed),
            ("y-pending", "youtube", JobStatus::Pending),
        ] {
            let mut job = sample_job_for_db(id);
            job.platform = platform.into();
            job.status = status;
            db.insert_job(&job).unwrap();
        }
        let mut cleared = db.delete_finished_jobs_for(Some("youtube"), None).unwrap();
        cleared.sort();
        assert_eq!(cleared, vec!["y-done".to_string(), "y-failed".to_string()]);
        let remaining: Vec<String> = db.list_jobs().unwrap().into_iter().map(|j| j.id).collect();
        assert!(remaining.contains(&"b-done".into()));
        assert!(remaining.contains(&"b-failed".into()));
        assert!(remaining.contains(&"y-pending".into()));
        assert!(!remaining.contains(&"y-done".into()));

        let mut rest = db.delete_finished_jobs_for(Some("bilibili"), None).unwrap();
        rest.sort();
        assert_eq!(rest, vec!["b-done".to_string(), "b-failed".to_string()]);
        assert_eq!(db.list_jobs().unwrap().len(), 1);
    }

    #[test]
    fn delete_finished_jobs_for_scopes_to_one_status() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open_with_outcome(&dir.path().join("jobs.db"))
            .unwrap()
            .0;
        for (id, status) in [
            ("d1", JobStatus::Done),
            ("d2", JobStatus::Done),
            ("f1", JobStatus::Failed),
            ("p1", JobStatus::Pending),
        ] {
            let mut job = sample_job_for_db(id);
            job.status = status;
            db.insert_job(&job).unwrap();
        }
        let cleared = db
            .delete_finished_jobs_for(None, Some(JobStatus::Failed))
            .unwrap();
        assert_eq!(cleared, vec!["f1".to_string()]);
        let mut remaining: Vec<String> =
            db.list_jobs().unwrap().into_iter().map(|j| j.id).collect();
        remaining.sort();
        assert_eq!(remaining, vec!["d1", "d2", "p1"]);

        // A non-finished status scope is inert: pending rows never match the
        // finished predicate even when named explicitly.
        assert!(
            db.delete_finished_jobs_for(None, Some(JobStatus::Pending))
                .unwrap()
                .is_empty()
        );
        let cleared = db
            .delete_finished_jobs_for(None, Some(JobStatus::Done))
            .unwrap();
        let mut cleared = cleared;
        cleared.sort();
        assert_eq!(cleared, vec!["d1".to_string(), "d2".to_string()]);
        assert_eq!(db.list_jobs().unwrap().len(), 1);
    }

    #[test]
    fn delete_finished_jobs_for_combines_platform_and_status() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open_with_outcome(&dir.path().join("jobs.db"))
            .unwrap()
            .0;
        for (id, platform, status) in [
            ("b-done", "bilibili", JobStatus::Done),
            ("b-failed", "bilibili", JobStatus::Failed),
            ("y-done", "youtube", JobStatus::Done),
            ("y-failed", "youtube", JobStatus::Failed),
        ] {
            let mut job = sample_job_for_db(id);
            job.platform = platform.into();
            job.status = status;
            db.insert_job(&job).unwrap();
        }
        let cleared = db
            .delete_finished_jobs_for(Some("youtube"), Some(JobStatus::Failed))
            .unwrap();
        assert_eq!(cleared, vec!["y-failed".to_string()]);
        let mut remaining: Vec<String> =
            db.list_jobs().unwrap().into_iter().map(|j| j.id).collect();
        remaining.sort();
        assert_eq!(remaining, vec!["b-done", "b-failed", "y-done"]);
    }

    #[test]
    fn job_metadata_columns_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open_with_outcome(&dir.path().join("jobs.db"))
            .unwrap()
            .0;
        let mut job = sample_job_for_db("meta-job");
        job.thumbnail_url = Some("https://i0.hdslb.com/bfs/archive/cover.jpg".into());
        job.duration_secs = Some(269);
        job.file_size = Some(299_892_736);
        db.insert_job(&job).unwrap();

        let listed = db.list_jobs().unwrap();
        let got = listed.iter().find(|j| j.id == "meta-job").unwrap();
        assert_eq!(
            got.thumbnail_url.as_deref(),
            Some("https://i0.hdslb.com/bfs/archive/cover.jpg")
        );
        assert_eq!(got.duration_secs, Some(269));
        assert_eq!(got.file_size, Some(299_892_736));
        // created_at is set by SQLite on insert and must be exposed.
        assert!(got.created_at.as_deref().unwrap_or("").len() >= 19);
    }

    #[test]
    fn legacy_db_without_metadata_columns_migrates() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("jobs.db");
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "CREATE TABLE jobs (
                    id TEXT PRIMARY KEY, url TEXT NOT NULL, video_id TEXT NOT NULL,
                    page_index INTEGER NOT NULL, format_id TEXT NOT NULL,
                    audio_format TEXT, title TEXT NOT NULL, output_template TEXT NOT NULL,
                    status TEXT NOT NULL, progress REAL NOT NULL DEFAULT 0,
                    error TEXT, output_path TEXT,
                    created_at TEXT NOT NULL, updated_at TEXT NOT NULL
                );",
            )
            .unwrap();
        }
        let db = Db::open_with_outcome(&db_path).unwrap().0; // migration runs here
        let mut job = sample_job_for_db("legacy-meta-job");
        job.thumbnail_url = None;
        db.insert_job(&job).unwrap();
        assert!(db.get_job("legacy-meta-job").is_ok());
    }

    fn column_decl_type(conn: &Connection, column: &str) -> Option<String> {
        let mut stmt = conn.prepare("PRAGMA table_info(jobs)").unwrap();
        let rows: Vec<(String, Option<String>)> = stmt
            .query_map([], |row| Ok((row.get(1)?, row.get(2)?)))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        rows.into_iter()
            .find(|(name, _)| name == column)
            .and_then(|(_, decl)| decl)
    }

    #[test]
    fn migrated_metadata_columns_carry_declared_types() {
        // A migrated DB must expose the same declared types as a fresh SCHEMA
        // install; bare ALTER TABLE ADD COLUMN would leave them untyped.
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("jobs.db");
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "CREATE TABLE jobs (
                    id TEXT PRIMARY KEY, url TEXT NOT NULL, video_id TEXT NOT NULL,
                    page_index INTEGER NOT NULL, format_id TEXT NOT NULL,
                    audio_format TEXT, title TEXT NOT NULL, output_template TEXT NOT NULL,
                    status TEXT NOT NULL, progress REAL NOT NULL DEFAULT 0,
                    error TEXT, output_path TEXT,
                    created_at TEXT NOT NULL, updated_at TEXT NOT NULL
                );",
            )
            .unwrap();
        }
        let db = Db::open_with_outcome(&db_path).unwrap().0;

        for (col, kind) in [
            ("thumbnail_url", "TEXT"),
            ("duration_secs", "INTEGER"),
            ("file_size", "INTEGER"),
            ("uploader", "TEXT"),
            ("output_path_exact", "BLOB"),
            ("batch_id", "TEXT"),
            ("platform", "TEXT"),
        ] {
            assert_eq!(
                column_decl_type(&db.conn, col).as_deref(),
                Some(kind),
                "migrated column {col} must declare {kind}"
            );
        }
    }

    /// The exact path record must store the raw OS bytes and find them again
    /// by the display string the webview can carry; clearing it must not
    /// leave a stale path behind for a retry that landed on a UTF-8 name.
    #[test]
    fn exact_output_path_roundtrips_raw_bytes_and_clears() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open_with_outcome(&dir.path().join("jobs.db"))
            .unwrap()
            .0;
        let mut job = sample_job_for_db("exact-1");
        let raw = b"/save/bad-\xff-name.mp4";
        let display = String::from_utf8_lossy(raw).into_owned();
        job.output_path = Some(display.clone());
        db.insert_job(&job).unwrap();

        db.set_output_path_exact("exact-1", Some(raw)).unwrap();
        assert_eq!(
            db.exact_output_path_for(&display).unwrap().as_deref(),
            Some(&raw[..])
        );

        db.set_output_path_exact("exact-1", None).unwrap();
        assert_eq!(db.exact_output_path_for(&display).unwrap(), None);
    }

    /// A done row's exact record wins over its melted display string when the
    /// dedup lookup resolves the path: the display string names no file for a
    /// non-UTF-8 delivery, and a row without a record keeps its display path.
    #[cfg(unix)]
    #[test]
    fn done_output_paths_resolve_through_the_exact_record() {
        use std::os::unix::ffi::OsStrExt;
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open_with_outcome(&dir.path().join("jobs.db"))
            .unwrap()
            .0;
        let mut melted = sample_job_for_db("exact-done");
        melted.video_id = "sameid".into();
        melted.status = JobStatus::Done;
        let raw = b"/save/bad-\xff-name.mp4";
        melted.output_path = Some(String::from_utf8_lossy(raw).into_owned());
        db.insert_job(&melted).unwrap();
        db.set_output_path_exact("exact-done", Some(raw)).unwrap();
        let mut plain = sample_job_for_db("plain-done");
        plain.video_id = "sameid".into();
        plain.status = JobStatus::Done;
        plain.output_path = Some("/save/demo [BV1xx].mp4".into());
        db.insert_job(&plain).unwrap();

        let mut paths = db.find_done_output_paths("bilibili", "sameid", 1).unwrap();
        paths.sort();
        let mut expected = vec![
            PathBuf::from("/save/demo [BV1xx].mp4"),
            PathBuf::from(std::ffi::OsStr::from_bytes(raw)),
        ];
        expected.sort();
        assert_eq!(paths, expected);
    }

    #[test]
    fn exact_output_path_write_reports_a_vanished_row() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open_with_outcome(&dir.path().join("jobs.db"))
            .unwrap()
            .0;
        assert!(db.set_output_path_exact("missing", Some(b"x")).is_err());
    }

    /// The restore write gives a re-inserted row its exact-bytes record back
    /// without counting as an update: the queue orders done rows by
    /// `updated_at`, so an undone delete must not move an old completion to
    /// the top. The landing write still stamps it.
    #[test]
    fn restore_output_path_exact_keeps_updated_at() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open_with_outcome(&dir.path().join("jobs.db"))
            .unwrap()
            .0;
        let mut job = sample_job_for_db("exact-restore");
        job.status = JobStatus::Done;
        job.updated_at = Some("2026-12-15 11:04:04.000".into());
        db.insert_job(&job).unwrap();
        let raw = b"/save/bad-\xff-name.mp4";
        let updated_at = || db.find_job("exact-restore").unwrap().unwrap().updated_at;

        db.restore_output_path_exact("exact-restore", raw).unwrap();

        assert_eq!(
            db.exact_output_path_for_job("exact-restore")
                .unwrap()
                .as_deref(),
            Some(&raw[..])
        );
        assert_eq!(
            updated_at().as_deref(),
            Some("2026-12-15 11:04:04.000"),
            "the record write-back must not re-date the row"
        );

        db.set_output_path_exact("exact-restore", Some(raw))
            .unwrap();
        assert_ne!(
            updated_at().as_deref(),
            Some("2026-12-15 11:04:04.000"),
            "landing a delivered file still stamps updated_at"
        );
        assert!(db.restore_output_path_exact("missing", raw).is_err());
    }

    /// The row and its exact-bytes record come back in one transaction: a
    /// record write that fails after the insert alone would leave a row
    /// without the record its non-UTF-8 output needs, and the retried undo
    /// would hit the primary key instead of finishing the restore.
    ///
    /// Value: protects=the transaction in insert_job_restored; fails_when=the
    /// two writes run outside one (the aborted record write leaves the row
    /// in, and the retry fails on the id); why_new=the graveyard tests only
    /// exercise a successful restore; seam=a trigger aborting the record write
    #[test]
    fn a_failed_record_write_rolls_the_restored_row_back() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open_with_outcome(&dir.path().join("jobs.db"))
            .unwrap()
            .0;
        let mut job = sample_job_for_db("exact-tx");
        job.status = JobStatus::Done;
        let raw = b"/save/bad-\xff-name.mp4";

        db.conn
            .execute_batch(
                "CREATE TRIGGER abort_exact BEFORE UPDATE OF output_path_exact ON jobs
                 BEGIN SELECT RAISE(ABORT, 'injected'); END;",
            )
            .unwrap();
        assert!(db.insert_job_restored(&job, Some(raw)).is_err());
        assert!(
            db.find_job("exact-tx").unwrap().is_none(),
            "the failed restore must leave no row behind"
        );

        db.conn.execute_batch("DROP TRIGGER abort_exact").unwrap();
        db.insert_job_restored(&job, Some(raw)).unwrap();
        assert_eq!(
            db.exact_output_path_for_job("exact-tx").unwrap().as_deref(),
            Some(&raw[..])
        );
        // No record to write back: still one complete row.
        let plain = sample_job_for_db("exact-tx-plain");
        db.insert_job_restored(&plain, None).unwrap();
        assert!(db.find_job("exact-tx-plain").unwrap().is_some());
    }

    /// Two invalid names melt to one display string. Resolving it must
    /// refuse when the recorded bytes differ — either answer would name
    /// another row's file — and still resolve when they agree (one file
    /// delivered under two rows).
    ///
    /// Value: protects=the ambiguity refusal in exact_output_path_for;
    /// fails_when=the lookup takes the first matching row (LIMIT 1);
    /// why_new=no test ever had two recorded rows sharing a display;
    /// seam=none
    #[test]
    fn exact_output_path_refuses_a_display_two_differing_rows_melt_to() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open_with_outcome(&dir.path().join("jobs.db"))
            .unwrap()
            .0;
        let display = String::from_utf8_lossy(b"/save/bad-\xff-name.mp4").into_owned();
        for (id, raw) in [
            ("melt-same", b"/save/bad-\xff-name.mp4".as_slice()),
            ("melt-copy", b"/save/bad-\xff-name.mp4".as_slice()),
        ] {
            let mut job = sample_job_for_db(id);
            job.output_path = Some(display.clone());
            db.insert_job(&job).unwrap();
            db.set_output_path_exact(id, Some(raw)).unwrap();
        }
        assert_eq!(
            db.exact_output_path_for(&display).unwrap().as_deref(),
            Some(b"/save/bad-\xff-name.mp4".as_slice()),
            "the same bytes under one display resolve to that file"
        );

        let mut other = sample_job_for_db("melt-other");
        other.output_path = Some(display.clone());
        db.insert_job(&other).unwrap();
        db.set_output_path_exact("melt-other", Some(b"/save/bad-\xfe-name.mp4"))
            .unwrap();
        let err = db
            .exact_output_path_for(&display)
            .expect_err("differing bytes under one display are ambiguous");
        assert!(
            err.to_string().contains("无法确定"),
            "the refusal must say why: {err}"
        );
        // A row without a record never counts as a candidate.
        let mut unrecorded = sample_job_for_db("melt-plain");
        unrecorded.output_path = Some("/save/plain.mp4".into());
        db.insert_job(&unrecorded).unwrap();
        assert_eq!(db.exact_output_path_for("/save/plain.mp4").unwrap(), None);
    }

    #[test]
    fn job_roundtrips_uploader_through_the_db() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open_with_outcome(&dir.path().join("jobs.db"))
            .unwrap()
            .0;
        let mut job = sample_job_for_db("up-1");
        job.uploader = "某UP主".into();
        db.insert_job(&job).unwrap();
        assert_eq!(db.find_job("up-1").unwrap().unwrap().uploader, "某UP主");
        assert_eq!(db.list_jobs().unwrap()[0].uploader, "某UP主");
        // Updates must not wipe the stored uploader.
        let mut loaded = db.get_job("up-1").unwrap();
        loaded.progress = 0.5;
        db.update_job(&loaded).unwrap();
        assert_eq!(db.get_job("up-1").unwrap().uploader, "某UP主");
    }

    #[test]
    fn same_second_rows_order_by_id_desc() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open_with_outcome(&dir.path().join("jobs.db"))
            .unwrap()
            .0;
        // Same-second created_at with insertion order opposite to id order:
        // without a tiebreaker SQLite walks insertion (rowid) order and the
        // later insert sorts first, which is arbitrary once rows are
        // restored or updated. id DESC is the deterministic answer. Real
        // ids are job-{19-digit nanos}-{seq}, so same-second ids share the
        // nanos prefix and lexicographic DESC equals creation order.
        for id in ["job-1764000000000000000-1", "job-1764000000000000000-2"] {
            let mut job = sample_job_for_db(id);
            job.created_at = Some("2026-01-01 00:00:00".into());
            db.insert_job(&job).unwrap();
        }
        let ids: Vec<String> = db
            .list_jobs()
            .unwrap()
            .into_iter()
            .map(|job| job.id)
            .collect();
        assert_eq!(
            ids,
            vec!["job-1764000000000000000-2", "job-1764000000000000000-1",]
        );
    }

    #[test]
    fn a_corrupt_database_is_quarantined_and_recovered() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("jobs.db");
        std::fs::write(&path, b"definitely not a sqlite database header at all").unwrap();
        // The stale WAL sidecar must be removed with the quarantine, or it
        // would poison the fresh file.
        std::fs::write(
            PathBuf::from(format!("{}-wal", path.display())),
            b"stale wal bytes",
        )
        .unwrap();

        let (db, outcome) = Db::open_with_outcome(&path).unwrap();
        assert_eq!(outcome, OpenOutcome::Recovered);
        // with_extension("bad") replaces ".db": the quarantine file is
        // jobs.bad. The stale WAL sidecar is removed before the fresh open
        // — not directly observable (the fresh connection recreates a
        // -wal), but a leftover stale WAL would be replayed into the fresh
        // file and corrupt it, failing the insert below.
        let quarantined = path.with_extension("bad");
        assert!(quarantined.exists(), "the corrupt file must be quarantined");
        // The fresh database actually works.
        let mut job = sample_job_for_db("fresh-1");
        job.created_at = None;
        db.insert_job(&job).unwrap();
        assert_eq!(db.get_job("fresh-1").unwrap().id, "fresh-1");
    }

    #[cfg(unix)]
    #[test]
    fn a_permission_error_is_not_treated_as_corruption() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("jobs.db");
        std::fs::write(&path, b"real sqlite would live here").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();

        let Err(err) = Db::open_with_outcome(&path) else {
            panic!("a permission failure must not open");
        };
        assert!(
            !is_corruption(&err),
            "a permission failure must surface loudly, not reset the database"
        );
        assert!(path.exists());
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    }

    #[test]
    fn insert_preserves_an_explicit_created_at() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open_with_outcome(&dir.path().join("jobs.db"))
            .unwrap()
            .0;
        let mut job = sample_job_for_db("ts-1");
        job.created_at = Some("2026-01-02 03:04:05".into());
        db.insert_job(&job).unwrap();
        assert_eq!(
            db.get_job("ts-1").unwrap().created_at.as_deref(),
            Some("2026-01-02 03:04:05"),
            "a restored row keeps its original timestamp; the graveyard \
             promises timestamps survive the undo"
        );
    }

    #[test]
    fn insert_preserves_an_explicit_updated_at_and_stamps_a_fresh_row() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open_with_outcome(&dir.path().join("jobs.db"))
            .unwrap()
            .0;
        let mut restored = sample_job_for_db("ts-2");
        restored.updated_at = Some("2026-01-02 03:04:05".into());
        db.insert_job(&restored).unwrap();
        assert_eq!(
            db.get_job("ts-2").unwrap().updated_at.as_deref(),
            Some("2026-01-02 03:04:05"),
            "a restored row keeps its terminal timestamp so undo cannot \
             make an old failure look newly failed"
        );
        assert_eq!(
            db.list_jobs()
                .unwrap()
                .into_iter()
                .find(|j| j.id == "ts-2")
                .and_then(|j| j.updated_at),
            Some("2026-01-02 03:04:05".into()),
            "list_jobs maps the updated_at column"
        );
        let fresh = sample_job_for_db("ts-3");
        db.insert_job(&fresh).unwrap();
        let fresh_stamp = db
            .get_job("ts-3")
            .unwrap()
            .updated_at
            .expect("a fresh row gets a timestamp for updated_at");
        assert_eq!(
            fresh_stamp.len(),
            23,
            "fresh updated_at carries milliseconds: {fresh_stamp}"
        );
        let parsed = chrono::NaiveDateTime::parse_from_str(&fresh_stamp, "%Y-%m-%d %H:%M:%S%.3f")
            .expect("updated_at must be a SQLite UTC datetime with milliseconds");
        let drift = (chrono::Utc::now().naive_utc() - parsed).num_seconds();
        assert!(
            drift.abs() <= 5,
            "updated_at must be stamped at insert time, drifted {drift}s: {fresh_stamp}"
        );
    }

    #[test]
    fn progress_pause_and_exact_path_writes_stamp_millisecond_updated_at() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open_with_outcome(&dir.path().join("jobs.db"))
            .unwrap()
            .0;
        let assert_millisecond_stamp = |id: &str, what: &str| {
            let stamp = db.get_job(id).unwrap().updated_at.unwrap_or_default();
            assert_eq!(stamp.len(), 23, "{what} must stamp milliseconds: {stamp}");
            chrono::NaiveDateTime::parse_from_str(&stamp, "%Y-%m-%d %H:%M:%S%.3f")
                .unwrap_or_else(|e| panic!("{what}: {e}: {stamp}"));
        };
        db.insert_job(&sample_job_for_db("ms-tick")).unwrap();
        assert!(db.update_job_progress("ms-tick", 0.5).unwrap());
        assert_millisecond_stamp("ms-tick", "progress ticks");
        db.set_output_path_exact("ms-tick", Some(b"x")).unwrap();
        assert_millisecond_stamp("ms-tick", "exact-path writes");
        db.insert_job(&sample_job_for_db("ms-pause")).unwrap();
        assert_eq!(db.mark_running_and_pending_as_paused().unwrap(), 2);
        assert_millisecond_stamp("ms-pause", "startup pauses");
    }

    #[test]
    fn legacy_null_uploader_reads_back_as_empty_string() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open_with_outcome(&dir.path().join("jobs.db"))
            .unwrap()
            .0;
        // Rows written before the uploader column existed carry NULL in it
        // (a fresh DB builds the column via CREATE TABLE; only upgrades run
        // the ALTER, both leave the cell nullable). Insert via raw SQL
        // (bypassing insert_job, which binds a String and writes '') to
        // reproduce that state. The sibling optional columns carry
        // distinctive NON-null values so a mapper index swap between them and
        // `uploader` — exactly what NULL-masking would hide — fails loudly.
        db.conn
            .execute(
                "INSERT INTO jobs (
                    id, url, video_id, page_index, format_id, title, uploader,
                    thumbnail_url, audio_format,
                    output_template, status, progress,
                    created_at, updated_at
                ) VALUES (
                    ?1, ?2, ?3, ?4, ?5, ?6, NULL,
                    ?7, ?8,
                    ?9, ?10, ?11,
                    datetime('now'), datetime('now')
                )",
                params![
                    "legacy-null-up",
                    "https://www.bilibili.com/video/BV1xx",
                    "BV1xx",
                    1_i64,
                    "80",
                    "demo",
                    "https://i0.hdslb.com/thumb.jpg",
                    "30280",
                    "%(title)s [%(id)s].%(ext)s",
                    "pending",
                    0.0_f64,
                ],
            )
            .unwrap();

        // Public read paths must surface the NULL uploader as "" and leave
        // every other column intact.
        let found = db.find_job("legacy-null-up").unwrap().unwrap();
        assert_eq!(found.uploader, "");
        assert_eq!(found.url, "https://www.bilibili.com/video/BV1xx");
        assert_eq!(found.video_id, "BV1xx");
        assert_eq!(found.page_index, 1);
        assert_eq!(found.format_id, "80");
        assert_eq!(found.title, "demo");
        assert_eq!(found.output_template, "%(title)s [%(id)s].%(ext)s");
        assert_eq!(found.status, JobStatus::Pending);
        assert!((found.progress - 0.0).abs() < f64::EPSILON);

        let listed = db.list_jobs().unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, "legacy-null-up");
        assert_eq!(listed[0].uploader, "");
        assert_eq!(
            listed[0].thumbnail_url.as_deref(),
            Some("https://i0.hdslb.com/thumb.jpg"),
            "list_jobs' mapper must not swap uploader with its neighbour column"
        );
        assert_eq!(listed[0].audio_format.as_deref(), Some("30280"));

        assert_eq!(
            found.thumbnail_url.as_deref(),
            Some("https://i0.hdslb.com/thumb.jpg")
        );
        assert_eq!(found.audio_format.as_deref(), Some("30280"));
    }
}
