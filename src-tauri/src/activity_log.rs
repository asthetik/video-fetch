use crate::error::{AppError, AppResult};
use chrono::NaiveDate;
use serde::Serialize;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use tracing::Subscriber;
use tracing_subscriber::fmt::{FmtContext, FormatEvent, FormatFields, MakeWriter};
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::registry::LookupSpan;
use tracing_subscriber::util::SubscriberInitExt;

/// Current-generation log file names (size-only rotation, at most 2 files):
/// `app.log` is the active file; once full it is rotated over `app.old.log`.
pub const ACTIVE_LOG_NAME: &str = "app.log";
pub const OLD_LOG_NAME: &str = "app.old.log";
/// Prefix of legacy date-named files (`app.YYYY-MM-DD[.seq].log`).
pub const LOG_PREFIX: &str = "app.";
pub const DEFAULT_MAX_FILE_SIZE: u64 = 2 * 1024 * 1024;
pub const DEFAULT_RETENTION_DAYS: u32 = 30;
pub const TAIL_MAX_LINES: usize = 1000;
pub const TAIL_MAX_BYTES: u64 = 256 * 1024;
pub const MAX_LOG_MESSAGE_CHARS: usize = 2000;

#[derive(Debug, Clone, Serialize)]
pub struct LogFileInfo {
    pub name: String,
    pub size: u64,
    pub modified_secs: i64,
}

#[derive(Debug, Clone, serde::Deserialize)]
pub struct UiLogEvent {
    pub level: String,
    pub category: String,
    pub message: String,
}

pub struct ActivityLog {
    logs_dir: PathBuf,
    /// Shared rotating writer; writes happen synchronously under this lock,
    /// so flushing before exit never stops later events (the Windows
    /// installer hook flushes before launch and a failed launch must still
    /// log its reason before restarting).
    writer: Option<Arc<Mutex<Rotator>>>,
}

impl ActivityLog {
    /// Logging disabled fallback: keeps the directory path so the viewer
    /// commands can still answer (they will simply report missing files).
    pub fn disabled(logs_dir: PathBuf) -> Self {
        Self {
            logs_dir,
            writer: None,
        }
    }

    pub fn logs_dir(&self) -> &Path {
        &self.logs_dir
    }

    /// Flush the log file; safe before exit and again after a failed
    /// installer launch (the writer stays usable).
    pub fn flush(&self) {
        if let Some(writer) = &self.writer {
            let mut writer = writer
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let _ = writer.flush();
        }
    }
}

/// Create the log directory and take it owner-only before anything is
/// written into it. Split out of `install`, whose tracing subscriber may
/// only be initialised once per process, so the mode can be asserted.
fn create_private_logs_dir(logs_dir: &Path) -> AppResult<()> {
    fs::create_dir_all(logs_dir)
        .map_err(|e| AppError::Message(format!("创建日志目录失败: {e}")))?;
    crate::fsutil::restrict_private_dir_perms(logs_dir)
        .unwrap_or_else(|e| crate::fsutil::warn_unrestricted(logs_dir, &e));
    Ok(())
}

enum LogSink<T> {
    /// The rotator opened: log to the file pipeline.
    File(T),
    /// The file pipeline failed: log to stderr only, carrying the reason.
    Stderr(String),
}

/// Which subscriber a failed-or-successful file pipeline yields. Pure so the
/// branch is unit-testable; `install` is one-shot per process and cannot be
/// called twice to observe it.
fn decide_sink<T>(pipeline: Result<T, AppError>) -> LogSink<T> {
    match pipeline {
        Ok(rotator) => LogSink::File(rotator),
        Err(e) => LogSink::Stderr(e.to_string()),
    }
}

fn tracing_filter() -> tracing_subscriber::EnvFilter {
    // Release builds pin the filter to info (no verbose mode); debug builds
    // keep RUST_LOG as a developer escape hatch.
    #[cfg(debug_assertions)]
    {
        tracing_subscriber::EnvFilter::try_from_default_env()
            .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"))
    }
    #[cfg(not(debug_assertions))]
    {
        tracing_subscriber::EnvFilter::new("info")
    }
}

/// A stderr-only subscriber for the degraded path: without it, a failed log
/// directory would silence EVERY tracing call for the whole session —
/// including the startup-failure error in lib.rs and the panic hook's
/// context. Telemetry survives, destination degraded.
fn install_stderr_subscriber() {
    let stderr_layer = tracing_subscriber::fmt::layer()
        .with_writer(std::io::stderr)
        .with_ansi(true)
        .with_target(false)
        .with_timer(tracing_subscriber::fmt::time::LocalTime::rfc_3339());
    tracing_subscriber::registry()
        .with(tracing_filter())
        .with(stderr_layer)
        .init();
}

pub fn install(
    logs_dir: PathBuf,
    max_file_size: u64,
    retention_days: u32,
) -> AppResult<ActivityLog> {
    // The panic hook is best-effort (it writes into logs_dir, which may be
    // exactly what failed) and must exist before anything can panic.
    install_panic_hook(&logs_dir);

    let pipeline = (|| -> AppResult<Rotator> {
        // create_private_logs_dir also applies the private-dir permissions.
        create_private_logs_dir(&logs_dir)?;
        let today = chrono::Local::now().date_naive();
        cleanup_old_logs(&logs_dir, retention_days, today)?;
        Rotator::open(logs_dir.clone(), max_file_size)
    })();

    match decide_sink(pipeline) {
        LogSink::File(rotator) => {
            let writer = Arc::new(Mutex::new(rotator));

            let file_layer = tracing_subscriber::fmt::layer()
                .with_writer(SharedWriter(Arc::clone(&writer)))
                .with_ansi(false)
                .with_target(false)
                .event_format(SanitizedFormatter);
            let filter = tracing_filter();

            #[cfg(debug_assertions)]
            {
                let stderr_layer = tracing_subscriber::fmt::layer()
                    .with_writer(std::io::stderr)
                    .with_ansi(true)
                    .with_target(false)
                    .with_timer(tracing_subscriber::fmt::time::LocalTime::rfc_3339());
                tracing_subscriber::registry()
                    .with(filter)
                    .with(file_layer)
                    .with(stderr_layer)
                    .init();
            }
            #[cfg(not(debug_assertions))]
            {
                tracing_subscriber::registry()
                    .with(filter)
                    .with(file_layer)
                    .init();
            }

            Ok(ActivityLog {
                logs_dir,
                writer: Some(writer),
            })
        }
        LogSink::Stderr(reason) => {
            install_stderr_subscriber();
            eprintln!("videofetch: activity log unavailable: {reason}");
            Err(AppError::Message(reason))
        }
    }
}

pub fn level_from_str(level: &str) -> tracing::Level {
    match level {
        "error" => tracing::Level::ERROR,
        "warn" => tracing::Level::WARN,
        "info" => tracing::Level::INFO,
        _ => tracing::Level::DEBUG,
    }
}

/// Replace `http(s)://...` runs with `<url>` so error text from yt-dlp never
/// leaks full URLs (tracking params included) into the activity log.
pub fn redact_urls(input: &str) -> String {
    let mut result = String::with_capacity(input.len());
    let mut chars = input.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        if input[i..].starts_with("http://") || input[i..].starts_with("https://") {
            result.push_str("<url>");
            while let Some(&(_, ch)) = chars.peek() {
                if ch.is_whitespace() || matches!(ch, '"' | '\'' | '<' | '>') {
                    break;
                }
                chars.next();
            }
        } else {
            result.push(c);
        }
    }
    result
}

/// Redact URLs and escape line breaks so external text (yt-dlp stderr, titles,
/// UI events) cannot forge additional log lines.
pub fn clean_log_message(input: &str) -> String {
    let redacted = redact_urls(input);
    if redacted.contains('\r') || redacted.contains('\n') {
        redacted.replace('\r', "\\r").replace('\n', "\\n")
    } else {
        redacted
    }
}

/// Formatting-layer backstop: every line written to the activity log is
/// redacted and length-capped here, so no call site can bypass the red line.
pub fn sanitize_log_line(line: &str) -> String {
    let cleaned = clean_log_message(line);
    if cleaned.chars().count() <= MAX_LOG_MESSAGE_CHARS {
        return cleaned;
    }
    let mut truncated: String = cleaned.chars().take(MAX_LOG_MESSAGE_CHARS).collect();
    truncated.push_str("…（截断）");
    truncated
}

/// `RFC3339 LEVEL message` formatter that routes the rendered line through
/// `sanitize_log_line`, mechanizing redaction and truncation for the file sink.
struct SanitizedFormatter;

impl<S, N> FormatEvent<S, N> for SanitizedFormatter
where
    S: Subscriber + for<'a> LookupSpan<'a>,
    N: for<'a> FormatFields<'a> + 'static,
{
    fn format_event(
        &self,
        ctx: &FmtContext<'_, S, N>,
        mut writer: tracing_subscriber::fmt::format::Writer<'_>,
        event: &tracing::Event<'_>,
    ) -> std::fmt::Result {
        let mut rendered = String::with_capacity(256);
        {
            let mut inner = tracing_subscriber::fmt::format::Writer::new(&mut rendered);
            write!(
                inner,
                "{} {} ",
                chrono::Local::now().to_rfc3339(),
                event.metadata().level()
            )?;
            ctx.format_fields(inner, event)?;
        }
        writeln!(writer, "{}", sanitize_log_line(rendered.trim_end()))
    }
}

/// Complete a direct-written log line (timestamp and prefix included) with
/// the same whole-line sanitization and 2000-character cap as the fmt layer.
fn direct_log_line(raw: &str) -> String {
    format!("{}\n", sanitize_log_line(raw))
}

fn panic_log_line(location: &str, info: &str) -> String {
    direct_log_line(&format!(
        "{} ERROR app: panic v{} [{}] {}",
        chrono::Local::now().to_rfc3339(),
        env!("CARGO_PKG_VERSION"),
        location,
        info
    ))
}

/// Best-effort panic record: appended straight to the active file before the
/// previous hook (default stderr print) runs. Writing directly instead of
/// through the tracing subscriber works even before the subscriber is
/// installed or when logging degraded to stderr, and avoids relocking the
/// shared Rotator mutex, which this thread may already hold (a panic inside a
/// log write) or which may be poisoned.
fn install_panic_hook(logs_dir: &Path) {
    let active = logs_dir.join(ACTIVE_LOG_NAME);
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        // location is what the default hook prints and the cheapest lead for
        // a user-pasted log; the payload alone rarely identifies the site.
        let location = info
            .location()
            .map(|l| l.to_string())
            .unwrap_or_else(|| "未知位置".into());
        let line = panic_log_line(&location, &info.to_string());
        if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(&active) {
            let _ = file.write_all(line.as_bytes());
        }
        previous(info);
    }));
}

/// Parse a legacy date-named log file. The fixed current-generation names
/// (`app.log`/`app.old.log`) are not handled here; callers compare them
/// explicitly. Used only for legacy cleanup/listing/clearing.
fn parse_file_name(name: &str) -> Option<(NaiveDate, u32)> {
    let rest = name.strip_prefix(LOG_PREFIX)?.strip_suffix(".log")?;
    let (date_str, seq_str) = match rest.rsplit_once('.') {
        Some((date, seq)) if seq.bytes().all(|b| b.is_ascii_digit()) => (date, seq),
        _ => (rest, "0"),
    };
    let date = NaiveDate::parse_from_str(date_str, "%Y-%m-%d").ok()?;
    let seq = seq_str.parse::<u32>().ok()?;
    Some((date, seq))
}

fn append_restriction_warning(file: &File, path: &Path, error: &std::io::Error) {
    // Sanitize the complete line (timestamp and prefix included) so it keeps
    // the same 2000-character contract as the fmt layer's output.
    let raw = format!(
        "{} WARN log: could not restrict {} to owner-only: {error}; it may be readable by other local users",
        chrono::Local::now().to_rfc3339(),
        path.display()
    );
    let line = direct_log_line(&raw);
    // Best-effort like the rotation-failure and panic writers: Windows
    // release builds have no console, and eprintln could panic while the
    // Rotator lock is held.
    let mut handle = file;
    let _ = handle.write_all(line.as_bytes());
}

fn open_append_with(
    path: &Path,
    restrict: impl FnOnce(&Path) -> std::io::Result<()>,
) -> AppResult<File> {
    let file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|e| AppError::Message(format!("打开日志文件失败: {e}")))?;
    if let Err(error) = restrict(path) {
        // Runs while SharedWriter holds the Rotator lock: tracing here would
        // re-enter the same mutex and deadlock. Append directly instead.
        append_restriction_warning(&file, path, &error);
    }
    Ok(file)
}

fn open_append(path: &Path) -> AppResult<File> {
    open_append_with(path, crate::fsutil::restrict_private_file_perms)
}

/// Size-only rotating log writer:
///
/// ```text
/// app.log ──reaches max_size──►  1. remove app.old.log (best effort; Windows
///                                    rename does not guarantee overwriting)
///                                 2. close the current handle (Windows cannot
///                                    rename an open file)
///                                 3. rename app.log → app.old.log
///                                 4. open_append app.log (fresh, starts empty)
/// ```
///
/// Overwriting `app.old.log` intentionally discards the previous generation
/// (disk usage stays bounded at ≤ 2 × max_size).
pub(crate) struct Rotator {
    dir: PathBuf,
    max_size: u64,
    file: Option<File>,
    rotation_failure_notified: bool,
}

impl Rotator {
    pub(crate) fn open(dir: PathBuf, max_size: u64) -> AppResult<Self> {
        let file = open_append(&dir.join(ACTIVE_LOG_NAME))?;
        Ok(Self {
            dir,
            max_size,
            file: Some(file),
            rotation_failure_notified: false,
        })
    }

    fn rotate(&mut self) -> AppResult<()> {
        let old = self.dir.join(OLD_LOG_NAME);
        let active = self.dir.join(ACTIVE_LOG_NAME);
        // 1. Remove the previous generation first (ignore NotFound).
        let _ = fs::remove_file(&old);
        // 2. Close the handle before renaming. If the rename fails, reopen the
        //    active file and fall back to append mode: only this rotation is
        //    lost, later writes will trigger it again.
        self.file = None;
        if let Err(e) = fs::rename(&active, &old) {
            self.file = Some(open_append(&active)?);
            self.notify_rotation_failure(&e.to_string());
            return Err(AppError::Message(format!("滚动日志文件失败: {e}")));
        }
        // 4. Open the fresh active file.
        self.file = Some(open_append(&active)?);
        self.rotation_failure_notified = false;
        Ok(())
    }

    /// A failed rotation drops the triggering event, so the notice cannot go
    /// through tracing itself (its write would trigger — and drop on — another
    /// failed rotation). Append it directly, once per failure streak.
    fn notify_rotation_failure(&mut self, error: &str) {
        if self.rotation_failure_notified {
            return;
        }
        self.rotation_failure_notified = true;
        let line = direct_log_line(&format!(
            "{} WARN log: 日志滚动失败，回退追加模式: {error}",
            chrono::Local::now().to_rfc3339()
        ));
        if let Some(file) = self.file.as_mut() {
            let _ = file.write_all(line.as_bytes());
        }
    }

    fn write_chunk(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        // Trust the on-disk length rather than a manual counter: external
        // truncation (clear_all_logs) cannot desynchronize it, and one stat
        // per event batch is negligible.
        let size = self
            .file
            .as_ref()
            .and_then(|f| f.metadata().ok())
            .map(|m| m.len())
            .unwrap_or(0);
        if self.max_size > 0 && size + buf.len() as u64 > self.max_size {
            self.rotate().map_err(std::io::Error::other)?;
        }
        let Some(file) = self.file.as_mut() else {
            return Err(std::io::Error::other("日志文件句柄不可用"));
        };
        file.write_all(buf)?;
        Ok(buf.len())
    }
}

impl Write for Rotator {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.write_chunk(buf)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        match self.file.as_mut() {
            Some(file) => file.flush(),
            None => Ok(()),
        }
    }
}

/// `MakeWriter` adapter for the shared synchronous rotator: each log event
/// locks and writes to the file directly, so there is no writer thread to
/// stop and flushing never disables later events.
struct SharedWriter(Arc<Mutex<Rotator>>);

struct SharedWriterGuard<'a>(MutexGuard<'a, Rotator>);

impl<'a> MakeWriter<'a> for SharedWriter {
    type Writer = SharedWriterGuard<'a>;

    fn make_writer(&'a self) -> Self::Writer {
        SharedWriterGuard(
            self.0
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        )
    }
}

impl Write for SharedWriterGuard<'_> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.write(buf)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.0.flush()
    }
}

pub fn cleanup_old_logs(dir: &Path, retention_days: u32, today: NaiveDate) -> AppResult<usize> {
    let cutoff = today - chrono::Duration::days(retention_days as i64);
    let mut removed = 0;
    for entry in
        fs::read_dir(dir).map_err(|e| AppError::Message(format!("读取日志目录失败: {e}")))?
    {
        let entry = entry.map_err(|e| AppError::Message(format!("读取日志目录失败: {e}")))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if let Some((date, _)) = parse_file_name(&name)
            && date < cutoff
        {
            fs::remove_file(entry.path())
                .map_err(|e| AppError::Message(format!("删除日志失败: {e}")))?;
            removed += 1;
        }
    }
    Ok(removed)
}

fn truncate_file(path: &Path) -> AppResult<()> {
    let file = OpenOptions::new()
        .write(true)
        .open(path)
        .map_err(|e| AppError::Message(format!("打开日志失败: {e}")))?;
    file.set_len(0)
        .map_err(|e| AppError::Message(format!("清空日志失败: {e}")))?;
    Ok(())
}

/// Three file kinds, three treatments: the active `app.log` is truncated in
/// place (the writer keeps an open handle, and Windows cannot delete an open
/// file, so truncation is the safe option); `app.old.log` is removed; legacy
/// date-named files are truncated when from today, removed otherwise.
pub fn clear_all_logs(dir: &Path, today: NaiveDate) -> AppResult<usize> {
    let mut cleared = 0;
    for entry in
        fs::read_dir(dir).map_err(|e| AppError::Message(format!("读取日志目录失败: {e}")))?
    {
        let entry = entry.map_err(|e| AppError::Message(format!("读取日志目录失败: {e}")))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == ACTIVE_LOG_NAME {
            truncate_file(&entry.path())?;
            cleared += 1;
            continue;
        }
        if name == OLD_LOG_NAME {
            fs::remove_file(entry.path())
                .map_err(|e| AppError::Message(format!("删除日志失败: {e}")))?;
            cleared += 1;
            continue;
        }
        let Some((date, _)) = parse_file_name(&name) else {
            continue;
        };
        if date == today {
            truncate_file(&entry.path())?;
        } else {
            fs::remove_file(entry.path())
                .map_err(|e| AppError::Message(format!("删除日志失败: {e}")))?;
        }
        cleared += 1;
    }
    Ok(cleared)
}

/// List the log directory: fixed current-generation names (explicit
/// whitelist) plus legacy date-named files. Sorted by modification time,
/// newest first: one rule covers both the old/new coexistence window and the
/// new-files-only steady state.
pub fn list_log_files(dir: &Path) -> AppResult<Vec<LogFileInfo>> {
    let mut files = Vec::new();
    for entry in
        fs::read_dir(dir).map_err(|e| AppError::Message(format!("读取日志目录失败: {e}")))?
    {
        let entry = entry.map_err(|e| AppError::Message(format!("读取日志目录失败: {e}")))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if parse_file_name(&name).is_none() && name != ACTIVE_LOG_NAME && name != OLD_LOG_NAME {
            continue;
        }
        let meta = entry
            .metadata()
            .map_err(|e| AppError::Message(format!("读取日志元数据失败: {e}")))?;
        let modified_secs = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        files.push(LogFileInfo {
            name,
            size: meta.len(),
            modified_secs,
        });
    }
    files.sort_by_key(|f| std::cmp::Reverse(f.modified_secs));
    Ok(files)
}

/// Return up to `max_lines` lines from the end of `path`, reading at most
/// `max_bytes` from the tail. Incomplete UTF-8 at the block boundary is skipped.
pub fn read_log_tail(path: &Path, max_lines: usize, max_bytes: u64) -> AppResult<Vec<String>> {
    if max_lines == 0 || max_bytes == 0 {
        return Ok(Vec::new());
    }
    let mut file = File::open(path).map_err(|e| AppError::Message(format!("打开日志失败: {e}")))?;
    let len = file
        .metadata()
        .map_err(|e| AppError::Message(format!("读取日志元数据失败: {e}")))?
        .len();
    let block = 64 * 1024u64;
    let mut buf: Vec<u8> = Vec::new();
    let mut pos = len;
    while (buf.len() as u64) < max_bytes && pos > 0 {
        let start = pos.saturating_sub(block);
        let mut chunk = vec![0u8; (pos - start) as usize];
        file.seek(SeekFrom::Start(start))
            .map_err(|e| AppError::Message(format!("读取日志失败: {e}")))?;
        file.read_exact(&mut chunk)
            .map_err(|e| AppError::Message(format!("读取日志失败: {e}")))?;
        chunk.extend(buf);
        buf = chunk;
        pos = start;
        if buf.len() as u64 > max_bytes {
            buf.drain(..(buf.len() - max_bytes as usize));
        }
    }
    while !buf.is_empty() && std::str::from_utf8(&buf).is_err() {
        buf.remove(0);
    }
    let text = String::from_utf8_lossy(&buf);
    let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
    if lines.len() > max_lines {
        lines.drain(..lines.len() - max_lines);
    }
    Ok(lines)
}

#[cfg(test)]
mod tests {
    #[test]
    fn decide_sink_routes_a_failed_pipeline_to_stderr() {
        use super::{LogSink, decide_sink};
        assert!(matches!(decide_sink::<u8>(Ok(7)), LogSink::File(7)));
        let stderr = decide_sink::<u8>(Err(AppError::Message("dir gone".into())));
        assert!(
            matches!(stderr, LogSink::Stderr(ref m) if m == "dir gone"),
            "the stderr branch must carry the reason for the eprintln"
        );
    }

    use super::*;

    fn dir() -> tempfile::TempDir {
        tempfile::tempdir().expect("tempdir")
    }

    struct CountingWriter(std::sync::Arc<std::sync::atomic::AtomicUsize>);

    impl Write for CountingWriter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn open_append_writes_the_restriction_warning_without_tracing() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let d = dir();
        let path = d.path().join(ACTIVE_LOG_NAME);
        let events = std::sync::Arc::new(AtomicUsize::new(0));
        let probe_events = std::sync::Arc::clone(&events);
        let subscriber = tracing_subscriber::fmt()
            .with_writer(move || CountingWriter(std::sync::Arc::clone(&probe_events)))
            .with_max_level(tracing::Level::TRACE)
            .finish();
        tracing::subscriber::with_default(subscriber, || {
            open_append_with(&path, |_| {
                Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "chmod denied",
                ))
            })
            .unwrap();
        });
        assert_eq!(
            events.load(Ordering::SeqCst),
            0,
            "the warning must not go through tracing while the Rotator lock is held"
        );
        let content = fs::read_to_string(&path).unwrap();
        assert!(content.contains("WARN log: could not restrict"));
        assert!(content.contains("chmod denied"));
        assert!(content.ends_with('\n'));
    }

    #[test]
    fn restriction_warning_line_is_capped_as_a_whole() {
        let d = dir();
        let path = d.path().join(ACTIVE_LOG_NAME);
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .unwrap();
        let long_path = PathBuf::from(format!(
            "/tmp/{}https://example.com/token\n{}",
            "日".repeat(80),
            "a".repeat(2500)
        ));
        let long_error = std::io::Error::other(format!("line1\nline2 {}", "b".repeat(3000)));
        append_restriction_warning(&file, &long_path, &long_error);
        let content = fs::read_to_string(&path).unwrap();
        assert_eq!(
            content.lines().count(),
            1,
            "warning must stay one line: {content}"
        );
        let line = content.strip_suffix('\n').expect("newline terminated");
        let cap = MAX_LOG_MESSAGE_CHARS + "…（截断）".chars().count();
        assert_eq!(line.chars().count(), cap);
        let (stamp, rest) = line.split_once(" WARN log: ").expect("prefix present");
        chrono::DateTime::parse_from_rfc3339(stamp).expect("timestamp parses");
        assert!(rest.starts_with("could not restrict"));
        assert!(!line.contains("https://"));
        assert!(line.contains("<url>"));
        assert!(line.ends_with("…（截断）"));
    }

    #[test]
    fn direct_panic_line_is_whole_line_capped_and_redacted() {
        let line = panic_log_line(
            "src/activity_log.rs:999:9",
            &format!("panicked at https://x/secret\n{}", "x".repeat(3000)),
        );
        assert_eq!(
            line.matches('\n').count(),
            1,
            "only the terminating newline"
        );
        let body = line.strip_suffix('\n').unwrap();
        let cap = MAX_LOG_MESSAGE_CHARS + "…（截断）".chars().count();
        assert_eq!(body.chars().count(), cap);
        let (stamp, rest) = body
            .split_once(" ERROR app: panic v")
            .expect("prefix present");
        chrono::DateTime::parse_from_rfc3339(stamp).expect("timestamp parses");
        assert!(!body.contains("https://"));
        assert!(rest.contains("<url>"));
        assert!(body.ends_with("…（截断）"));
    }

    #[test]
    fn restriction_warning_is_written_directly_to_the_log_file() {
        let d = dir();
        let path = d.path().join(ACTIVE_LOG_NAME);
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .unwrap();
        append_restriction_warning(
            &file,
            Path::new("/tmp/x y"),
            &std::io::Error::new(std::io::ErrorKind::PermissionDenied, "denied"),
        );
        let content = fs::read_to_string(&path).unwrap();
        assert!(content.contains("WARN log: could not restrict /tmp/x y to owner-only: denied"));
        assert!(content.ends_with('\n'));
    }

    #[test]
    fn flushing_the_log_writer_keeps_it_usable_for_later_events() {
        use std::io::Write as _;
        use std::sync::{Arc, Mutex};

        let d = dir();
        let rotator = Rotator::open(d.path().to_path_buf(), 0).expect("rotator");
        let writer = Arc::new(Mutex::new(rotator));
        let shared = SharedWriter(Arc::clone(&writer));
        let log = ActivityLog {
            logs_dir: d.path().to_path_buf(),
            writer: Some(writer),
        };
        shared.make_writer().write_all(b"before flush\n").unwrap();
        log.flush();
        shared.make_writer().write_all(b"after flush\n").unwrap();
        assert_eq!(
            fs::read_to_string(d.path().join(ACTIVE_LOG_NAME)).unwrap(),
            "before flush\nafter flush\n"
        );
    }

    /// The log directory is the one directory the app creates for itself, and
    /// it holds resolved video URLs. This goes through the same path `install`
    /// uses because install itself cannot be exercised: the tracing
    /// subscriber it builds may only be initialised once per process.
    #[cfg(unix)]
    #[test]
    fn create_private_logs_dir_takes_the_directory_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let d = dir();
        let logs = d.path().join("logs");
        fs::create_dir(&logs).unwrap();
        // create_dir's mode follows the umask; widen it first so the
        // assertion cannot pass with the restriction removed.
        fs::set_permissions(&logs, fs::Permissions::from_mode(0o755)).unwrap();

        create_private_logs_dir(&logs).unwrap();

        assert_eq!(
            fs::metadata(&logs).unwrap().permissions().mode() & 0o777,
            0o700
        );
    }

    /// The other half of the contract: a directory that is not there yet gets
    /// created. The case above pre-creates it, because that is what an install
    /// upgrading from an earlier version starts with.
    #[cfg(unix)]
    #[test]
    fn create_private_logs_dir_creates_a_missing_directory() {
        let d = dir();
        let logs = d.path().join("nested/logs");

        create_private_logs_dir(&logs).unwrap();

        assert!(logs.is_dir());
    }

    #[test]
    fn parses_base_and_numbered_file_names() {
        let d = NaiveDate::from_ymd_opt(2026, 8, 15).unwrap();
        assert_eq!(parse_file_name("app.2026-08-15.log"), Some((d, 0)));
        assert_eq!(parse_file_name("app.2026-08-15.3.log"), Some((d, 3)));
        assert_eq!(parse_file_name("app.2026-08-15.x.log"), None);
        assert_eq!(parse_file_name("other.log"), None);
    }

    #[test]
    fn rotator_rotates_app_log_into_app_old_log_on_size() {
        let t = dir();
        let mut rotator = Rotator::open(t.path().to_path_buf(), 10).unwrap();
        rotator.write_chunk(b"123456").unwrap();
        rotator.write_chunk(b"67890").unwrap(); // 6 + 5 > 10 → rotate
        assert_eq!(
            std::fs::read_to_string(t.path().join("app.old.log")).unwrap(),
            "123456"
        );
        assert_eq!(
            std::fs::read_to_string(t.path().join("app.log")).unwrap(),
            "67890"
        );
    }

    #[test]
    fn rotate_overwrites_existing_app_old_log() {
        let t = dir();
        std::fs::write(t.path().join("app.old.log"), b"stale generation").unwrap();
        std::fs::write(t.path().join("app.log"), b"first gen").unwrap();
        // open() appends to the existing app.log (9 bytes); this write triggers rotation.
        let mut rotator = Rotator::open(t.path().to_path_buf(), 10).unwrap();
        rotator.write_chunk(b"second gen").unwrap(); // 9 + 10 > 10 → rotate over the old generation
        assert_eq!(
            std::fs::read_to_string(t.path().join("app.old.log")).unwrap(),
            "first gen"
        );
        assert_eq!(
            std::fs::read_to_string(t.path().join("app.log")).unwrap(),
            "second gen"
        );
    }

    #[test]
    fn cleanup_removes_files_older_than_retention_by_name() {
        let t = dir();
        let today = NaiveDate::from_ymd_opt(2026, 8, 15).unwrap();
        for name in [
            "app.2026-08-15.log",
            "app.2026-08-14.log",
            "app.2026-06-01.2.log",
            "app.2025-01-01.log",
            "not-a-log.txt",
        ] {
            std::fs::write(t.path().join(name), b"x").unwrap();
        }
        let removed = cleanup_old_logs(t.path(), 30, today).unwrap();
        assert_eq!(removed, 2); // 2025-01-01 and 2026-06-01
        assert!(t.path().join("app.2026-08-15.log").exists());
        assert!(t.path().join("app.2026-08-14.log").exists());
        assert!(t.path().join("not-a-log.txt").exists());
    }

    #[test]
    fn clear_all_logs_deletes_old_and_truncates_today() {
        // Legacy behavior regression: today's file truncated, older files removed.
        let t = dir();
        let today = NaiveDate::from_ymd_opt(2026, 8, 15).unwrap();
        std::fs::write(t.path().join("app.2026-08-15.log"), b"today content").unwrap();
        std::fs::write(t.path().join("app.2026-08-10.log"), b"old").unwrap();
        let cleared = clear_all_logs(t.path(), today).unwrap();
        assert_eq!(cleared, 2);
        assert_eq!(
            std::fs::read(t.path().join("app.2026-08-15.log")).unwrap(),
            Vec::<u8>::new()
        );
        assert!(!t.path().join("app.2026-08-10.log").exists());
    }

    #[test]
    fn list_recognizes_new_names_and_legacy_sorted_by_mtime() {
        let t = dir();
        // Three files with increasing mtimes: legacy < app.old.log < app.log.
        // Order must be by modification time, newest first, regardless of
        // name format (old/new coexistence window).
        for (name, mtime) in [
            ("app.2026-08-20.log", 1000u64),
            ("app.old.log", 2000),
            ("app.log", 3000),
            ("not-a-log.txt", 4000),
        ] {
            let path = t.path().join(name);
            std::fs::write(&path, b"x").unwrap();
            let f = OpenOptions::new().write(true).open(&path).unwrap();
            let at = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(mtime);
            f.set_times(std::fs::FileTimes::new().set_modified(at))
                .unwrap();
        }
        let files = list_log_files(t.path()).unwrap();
        let names: Vec<&str> = files.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, vec!["app.log", "app.old.log", "app.2026-08-20.log"]);
    }

    #[test]
    fn clear_all_logs_truncates_app_log_removes_app_old_and_legacy() {
        let t = dir();
        let today = NaiveDate::from_ymd_opt(2026, 8, 15).unwrap();
        std::fs::write(t.path().join("app.log"), b"active").unwrap();
        std::fs::write(t.path().join("app.old.log"), b"old gen").unwrap();
        std::fs::write(t.path().join("app.2026-08-15.log"), b"today legacy").unwrap();
        std::fs::write(t.path().join("app.2026-08-10.log"), b"older legacy").unwrap();
        let cleared = clear_all_logs(t.path(), today).unwrap();
        assert_eq!(cleared, 4);
        // Active file is truncated, not removed (keeps the writer's handle valid; Windows-safe).
        assert!(t.path().join("app.log").exists());
        assert_eq!(
            std::fs::read(t.path().join("app.log")).unwrap(),
            Vec::<u8>::new()
        );
        assert!(!t.path().join("app.old.log").exists());
        // Legacy behavior regression assertions: today truncated, older removed.
        assert_eq!(
            std::fs::read(t.path().join("app.2026-08-15.log")).unwrap(),
            Vec::<u8>::new()
        );
        assert!(!t.path().join("app.2026-08-10.log").exists());
    }

    /// Regression pin: the fixed new names are not date files; the date-based
    /// cleaner must skip them.
    #[test]
    fn cleanup_skips_new_names() {
        let t = dir();
        let today = NaiveDate::from_ymd_opt(2026, 8, 15).unwrap();
        std::fs::write(t.path().join("app.log"), b"x").unwrap();
        std::fs::write(t.path().join("app.old.log"), b"x").unwrap();
        std::fs::write(t.path().join("app.2025-01-01.log"), b"x").unwrap();
        let removed = cleanup_old_logs(t.path(), 30, today).unwrap();
        assert_eq!(removed, 1);
        assert!(t.path().join("app.log").exists());
        assert!(t.path().join("app.old.log").exists());
    }

    #[test]
    fn read_tail_respects_byte_and_line_caps() {
        let t = dir();
        let path = t.path().join("app.2026-08-15.log");
        let content = (0..100)
            .map(|i| format!("line{i:03}\n"))
            .collect::<String>();
        std::fs::write(&path, &content).unwrap();

        let lines = read_log_tail(&path, 5, 1024 * 1024).unwrap();
        assert_eq!(lines.len(), 5);
        assert_eq!(lines[0], "line095");
        assert_eq!(lines[4], "line099");

        let small = read_log_tail(&path, 100, 7).unwrap();
        assert!(small.len() < 100);
    }

    #[test]
    fn read_tail_survives_utf8_cut_at_block_boundary() {
        let t = dir();
        let path = t.path().join("app.2026-08-15.log");
        // Total length 65537; the block boundary lands at byte 1, splitting the leading
        // 3-byte multibyte character in half and forcing the reader to skip the incomplete prefix.
        let content = format!("汉{}x\n", "x".repeat(64 * 1024 - 4));
        std::fs::write(&path, &content).unwrap();
        let lines = read_log_tail(&path, 10, 1024 * 1024).unwrap();
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0], content.trim_end());
    }

    #[test]
    fn level_mapping() {
        assert_eq!(level_from_str("error"), tracing::Level::ERROR);
        assert_eq!(level_from_str("warn"), tracing::Level::WARN);
        assert_eq!(level_from_str("info"), tracing::Level::INFO);
        assert_eq!(level_from_str("debug"), tracing::Level::DEBUG);
        assert_eq!(level_from_str("别的"), tracing::Level::DEBUG);
    }

    #[test]
    fn redact_urls_hides_urls() {
        assert_eq!(
            redact_urls("a https://www.bilibili.com/video/BV1xx?vd_source=abc b"),
            "a <url> b"
        );
        assert_eq!(redact_urls("http://x"), "<url>");
        assert_eq!(redact_urls("无 url 文本"), "无 url 文本");
    }

    #[test]
    fn clean_log_message_escapes_newlines() {
        assert_eq!(clean_log_message("a\nhttps://x\nb\r"), "a\\n<url>\\nb\\r");
        assert_eq!(clean_log_message("plain text"), "plain text");
    }

    #[test]
    fn sanitize_log_line_redacts_escapes_and_truncates() {
        assert_eq!(sanitize_log_line("a https://x/1?token=1 b"), "a <url> b");
        assert_eq!(sanitize_log_line("a\nb"), "a\\nb");
        let long = "字".repeat(MAX_LOG_MESSAGE_CHARS + 10);
        let out = sanitize_log_line(&long);
        assert!(out.ends_with("…（截断）"));
        assert!(out.chars().count() <= MAX_LOG_MESSAGE_CHARS + "…（截断）".chars().count());
        assert_eq!(
            sanitize_log_line(&"x".repeat(MAX_LOG_MESSAGE_CHARS)).len(),
            MAX_LOG_MESSAGE_CHARS
        );
    }

    #[test]
    fn rotator_notifies_rotation_failure_once_via_direct_write() {
        // app.old.log as a directory: remove_file fails (ignored) and the
        // rename onto it fails, forcing the append-fallback path.
        let t = dir();
        std::fs::create_dir(t.path().join("app.old.log")).unwrap();
        std::fs::write(t.path().join("app.log"), b"x").unwrap();
        let mut rotator = Rotator::open(t.path().to_path_buf(), 1).unwrap();
        assert!(rotator.write_chunk(b"yy").is_err()); // rotation fails, event dropped
        let first = std::fs::read_to_string(t.path().join("app.log")).unwrap();
        assert!(first.contains("log: 日志滚动失败"));
        assert!(rotator.write_chunk(b"zz").is_err());
        let second = std::fs::read_to_string(t.path().join("app.log")).unwrap();
        assert_eq!(first, second); // notice emitted once per failure streak
    }

    #[test]
    fn panic_hook_appends_record_to_active_log() {
        let t = dir();
        install_panic_hook(t.path());
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            panic!("boom https://x/secret");
        }));
        let content = std::fs::read_to_string(t.path().join("app.log")).unwrap();
        assert!(content.contains("app: panic v"));
        assert!(content.contains("boom <url>"));
        // Location::file() carries the platform separator (`src\activity_log.rs`
        // on Windows), so compare on a normalized copy.
        assert!(content.replace('\\', "/").contains("[src/activity_log.rs:"));
    }
}
