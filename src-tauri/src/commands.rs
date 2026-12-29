use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager, State, WebviewUrl, WebviewWindowBuilder};
use tauri_plugin_dialog::DialogExt;
use url::Url;

use crate::auth::AuthManager;
use crate::bilibili_view;
use crate::cookies::{self, Cookie};
use crate::download::{DownloadManager, DownloadProgressEvent, PROGRESS_EVENT, ProgressEmitter};
use crate::error::{AppError, AppResult};
use crate::models;
use crate::models::{
    AppSettings, AuthStatus, CancelAllResult, ClearFinishedResult, DownloadConflict, DownloadJob,
    JobStatus, PauseAllResult, ResumeAllResult, VideoMeta,
};
use crate::naming;
use crate::platform;
use crate::platform::VideoPlatform as _;
use crate::resolve_cache;
use crate::settings as settings_store;
use crate::sidecar;
use crate::ytdlp::{self, YtDlpConfig};

const BILIBILI_LOGIN_LABEL: &str = "bilibili-login";
const BILIBILI_LOGIN_URL: &str = "https://passport.bilibili.com/login";

pub const RESOLVE_PARTIAL_EVENT: &str = "resolve://partial";
pub const RESOLVE_COMPLETE_EVENT: &str = "resolve://complete";
pub const RESOLVE_FORMATS_FAILED_EVENT: &str = "resolve://formats_failed";
pub const RESOLVE_FORMATS_PROGRESS_EVENT: &str = "resolve://formats_progress";

/// Window appearance requested by the UI. Parsed once at the command
/// boundary and carried as a typed value from there on, so both platform
/// backends and the AppState pin agree on what is valid.
#[derive(Clone, Copy)]
pub enum WindowTheme {
    /// Follow the system appearance (no override).
    System,
    Light,
    Dark,
}

impl WindowTheme {
    fn parse(theme: Option<&str>) -> Result<Self, String> {
        match theme {
            None => Ok(Self::System),
            Some("light") => Ok(Self::Light),
            Some("dark") => Ok(Self::Dark),
            Some(other) => Err(format!("unknown theme: {other}")),
        }
    }
}

pub struct AppState {
    pub app_dir: PathBuf,
    pub auth: std::sync::Arc<AuthManager>,
    pub downloads: DownloadManager,
    /// B22: the same shared storage as `downloads.settings` — one copy for
    /// IPC reads and the download pipeline (see
    /// DownloadManager::settings_handle); save_settings applies every change
    /// through the manager so the two surfaces cannot diverge.
    pub settings: std::sync::Arc<std::sync::Mutex<AppSettings>>,
    /// In-app update state machine; one instance for the process lifetime.
    pub updater: std::sync::Arc<crate::updater::UpdaterService>,
    /// Startup notice for the UI: set when this session's downloads were
    /// redirected because the configured save dir was unusable.
    pub save_dir_notice: Option<String>,
    /// Startup notice for the UI: set when this session's login cookies could
    /// not be materialized at launch (the cookie store still reads logged in,
    /// but `cookies.txt` is missing so downloads cannot carry the session).
    pub cookie_notice: Option<String>,
    /// Set when the startup found (and quarantined) a corrupt jobs.db and
    /// reset history; surfaces once as a startup toast.
    pub db_notice: Option<String>,
    pub ytdlp: YtDlpConfig,
    /// B21: the resolve orchestration's Bilibili platform seam. Bilibili-owned
    /// state (wbi keys, space info cache) lives inside the implementation; the
    /// generic orchestrator sees it only through the trait.
    pub platform: std::sync::Arc<crate::platform::BilibiliPlatform>,
    /// YouTube platform seam (v1 single-video resolve path; no fast path).
    pub youtube_platform: std::sync::Arc<crate::platform::YoutubePlatform>,
    /// Shared bilibili API client (UA + timeouts); reqwest clones are cheap.
    pub http_client: reqwest::Client,
    /// Global monotonic allocator for resolve request ids (unique across
    /// platforms; `resolveClaim.ts` compares ids globally).
    pub resolve_seq: AtomicU64,
    /// Latest claimed resolve request id per platform; stale in-flight results
    /// must not emit or write cache. A Bilibili resolve never supersedes YouTube.
    pub active_resolve_id: AtomicU64,
    pub active_youtube_resolve_id: AtomicU64,
    /// Local activity log writer (files under app_dir/logs).
    pub activity_log: crate::activity_log::ActivityLog,
    /// Window theme pinned by the UI; System follows the OS. Windows created
    /// later (the Bilibili login window) read it at creation so they do not
    /// lag one switch behind.
    pub window_theme: std::sync::Mutex<WindowTheme>,
    /// Cached openable roots for `open_path`; invalidated on settings save
    /// and history deletes.
    pub openable_roots_cache: OpenableRootsCache,
    /// Rows this session deleted record-only, kept for the undo action on
    /// the delete toast. In-memory: a restart legitimately ends every undo
    /// window.
    pub recent_deleted_jobs: RecentDeletedJobs,
}

#[derive(Debug, Clone, Serialize)]
pub struct ResolveMetaEvent {
    pub request_id: u64,
    pub meta: VideoMeta,
}

#[derive(Debug, Clone, Serialize)]
pub struct ResolveFormatsFailedEvent {
    pub request_id: u64,
    pub error: String,
}

pub fn is_resolve_current(active_id: u64, request_id: u64) -> bool {
    active_id == request_id
}

/// Allocate the next resolve generation. The backend is the only writer of
/// `active`: a request id handed in over IPC used to be folded in with
/// `fetch_max`, so one crafted `u64::MAX` poisoned the counter and every
/// later resolve of the session was discarded as stale. Callers that did
/// not claim first simply never become current.
pub fn allocate_resolve_id(active: &AtomicU64) -> u64 {
    active.fetch_add(1, Ordering::SeqCst).saturating_add(1)
}

/// Claim the id for an upcoming `resolve_url` call. Allocation lives on
/// the backend so the frontend cannot raise `active_resolve_id` by handing
/// a crafted id to `resolve_url` (see `allocate_resolve_id`).
#[tauri::command]
pub fn next_resolve_id(state: State<'_, AppState>) -> u64 {
    allocate_resolve_id(&state.resolve_seq)
}

/// Make a claimed/allocated request id the active one for its platform bucket.
///
/// Ids come from the global `seq` counter. A caller-supplied id above the
/// highest allocated value (a forged `u64::MAX`) or older than the bucket's
/// current id is never stored: it cannot lower or poison the bucket and its
/// `is_resolve_current` check fails. Returns whether `request_id` is now the
/// bucket's active id.
fn claim_resolve_id(active: &AtomicU64, seq: &AtomicU64, request_id: u64) -> bool {
    if request_id == 0 || request_id > seq.load(Ordering::SeqCst) {
        return false;
    }
    loop {
        let current = active.load(Ordering::SeqCst);
        if request_id <= current {
            return is_resolve_current(current, request_id);
        }
        if active
            .compare_exchange(current, request_id, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
        {
            return true;
        }
    }
}

/// Arm the stale-resolve sweep for a just-claimed request id. The metadata
/// sequence is snapshotted before the claim re-check and before any newer
/// claim can allocate a child: a request preempted between its CAS and here
/// gets `None` and must neither sweep nor run.
fn claim_sweep_bound(
    active: &AtomicU64,
    request_id: u64,
    snapshot: impl FnOnce() -> u64,
) -> Option<u64> {
    let before = snapshot();
    is_resolve_current(active.load(Ordering::SeqCst), request_id).then_some(before)
}

fn cancelled_request(message: &str) -> AppError {
    AppError::with_kind(crate::error::ErrorKind::Cancelled, message)
}

/// Claim `request_id` (or allocate one) on the platform's active bucket and
/// sweep that platform's stale metadata children, bounded by a snapshot taken
/// before any newer request can register its child. A claim preempted since
/// its CAS neither sweeps nor runs. Shared by resolve, YouTube list and
/// Bilibili space list so a newer request of any of these supersedes the
/// older one within its platform.
async fn claim_request_and_sweep(
    children: &crate::ytdlp::DownloadChildren,
    active: &AtomicU64,
    seq: &AtomicU64,
    platform: &str,
    request_id: Option<u64>,
    message: &str,
) -> AppResult<u64> {
    let request_id = match request_id {
        Some(id) => {
            if !claim_resolve_id(active, seq, id) {
                return Err(cancelled_request(message));
            }
            id
        }
        None => {
            let id = allocate_resolve_id(seq);
            if !claim_resolve_id(active, seq, id) {
                return Err(cancelled_request(message));
            }
            id
        }
    };
    // Publish the mirror before taking the sweep snapshot: a stale probe that
    // passed its guard just before this claim must either register below the
    // snapshot (and be swept) or see the new mirror at its post-registration
    // check; noting after the snapshot leaves a window where neither happens.
    let Some(sweep_before) = claim_sweep_bound(active, request_id, || {
        children.note_active_request(platform, request_id);
        crate::ytdlp::meta_seq_snapshot()
    }) else {
        return Err(cancelled_request(message));
    };
    crate::ytdlp::kill_stale_resolves(children, Some(platform), Some(sweep_before)).await;
    // A claim preempted while the sweep was awaited must not go on to answer
    // from cache or issue its primary request; the newer claim owns the flow.
    if !is_resolve_current(active.load(Ordering::SeqCst), request_id) {
        return Err(cancelled_request(message));
    }
    Ok(request_id)
}

/// Event contract for `resolve_url`: once formats are known, the request must
/// not return without a terminal `complete` or `formats_failed` emission for
/// its request_id. The cache-write failure path used to `?` out raw — Err with
/// no event — so a card already rendered from a partial kept its formats
/// spinner running forever (no error, no retry). The emitter is injected so
/// the contract is unit-testable without an `AppHandle`.
fn finish_resolve_on_cache_write(
    cache_write: AppResult<()>,
    emit_formats_failed: impl FnOnce(&str),
) -> AppResult<()> {
    match cache_write {
        Ok(()) => Ok(()),
        Err(e) => {
            emit_formats_failed(&e.to_string());
            Err(e)
        }
    }
}

pub struct TauriProgressEmitter {
    app: AppHandle,
}

impl TauriProgressEmitter {
    pub fn new(app: AppHandle) -> Self {
        Self { app }
    }
}

impl ProgressEmitter for TauriProgressEmitter {
    fn emit_progress(&self, event: DownloadProgressEvent) {
        let _ = self.app.emit(PROGRESS_EVENT, &event);
    }
}

#[derive(Debug, Deserialize)]
pub struct EnqueueArgs {
    pub url: String,
    pub video_id: String,
    #[serde(default)]
    pub title: String,
    pub page_indexes: Vec<u32>,
    pub format_id: String,
    #[serde(default)]
    pub audio_format: Option<String>,
    pub output_template: Option<String>,
    /// Save as a new numbered copy; never overwrite. Does not bypass active-queue lock.
    #[serde(default, alias = "force")]
    pub save_as_copy: bool,
    #[serde(default)]
    pub uploader: String,
    /// Cover image URL stored with the job for the history page.
    #[serde(default)]
    pub thumbnail_url: Option<String>,
    /// Source duration in seconds stored with the job for the history page.
    #[serde(default)]
    pub duration_secs: Option<u64>,
}

/// Log a command-level failure (already surfaced to the UI as a toast) so it
/// also lands in the activity log; the formatter sanitizes the message.
fn warn_cmd(scope: &str, e: &AppError) {
    tracing::warn!(
        target: "core",
        "{scope}: {}",
        crate::activity_log::clean_log_message(&e.to_string())
    );
}

/// Defense-in-depth for the login window: it loads an external page and is
/// granted no capability, so it cannot reach commands — until a capability
/// edit silently re-grants it (the #137 failure mode). High-sensitivity
/// commands re-check the caller's window label themselves.
fn ensure_main_window_label(label: &str) -> AppResult<()> {
    if label == "main" {
        Ok(())
    } else {
        Err(AppError::Message(format!(
            "不允许从窗口「{label}」执行该操作"
        )))
    }
}

/// Cookie import accepts only Netscape-format `.txt` files; every other
/// extension is rejected before the file is read. IPC input is untrusted,
/// so the file dialog's filter cannot be the only enforcement.
fn validate_cookies_import_path(path: &str) -> Result<(), String> {
    if path.to_ascii_lowercase().ends_with(".txt") {
        Ok(())
    } else {
        Err("仅支持导入 .txt 格式的 cookies 文件".into())
    }
}

fn normalize_audio_format(value: Option<String>) -> AppResult<Option<String>> {
    let Some(raw) = value else {
        return Ok(None);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    match trimmed {
        "m4a" | "mp3" | "flac" => Ok(Some(trimmed.to_string())),
        other => Err(AppError::Message(format!("不支持的音频格式: {other}"))),
    }
}

#[derive(Debug, Deserialize)]
pub struct CheckConflictArgs {
    pub video_id: String,
    pub page_indexes: Vec<u32>,
    pub format_id: String,
    #[serde(default)]
    pub audio_format: Option<String>,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub uploader: String,
    /// Missing on older callers (Bilibili default); YouTube callers send
    /// `"youtube"` so same-id histories never collide across platforms.
    #[serde(default)]
    pub platform: Option<String>,
    /// Authoritative canonical source URL when supplied; the backend derives
    /// the platform from it instead of trusting the frontend's label.
    #[serde(default)]
    pub url: Option<String>,
}

/// Resolve the authoritative YouTube video id for a conflict check. Prefers
/// the canonical URL when supplied; falls back to a valid 11-char supplied id
/// for legacy callers that pass only `platform` + `video_id`.
fn resolve_youtube_conflict_video_id(
    canonical_url: Option<&str>,
    supplied_id: &str,
) -> AppResult<String> {
    if let Some(url) = canonical_url {
        if platform::platform_for_url(url) != Some(platform::Platform::YouTube) {
            return Err(AppError::Message("缺少有效的 YouTube 视频链接".into()));
        }
        let canonical_id = platform::canonical_video_id(url)
            .ok_or_else(|| AppError::Message("缺少有效的 YouTube 视频链接".into()))?;
        if !supplied_id.is_empty() && supplied_id != canonical_id {
            return Err(AppError::Message("视频信息与链接不匹配，请重新解析".into()));
        }
        return Ok(canonical_id);
    }
    if platform::is_youtube_video_id(supplied_id) {
        return Ok(supplied_id.to_string());
    }
    Err(AppError::Message(
        "缺少有效的 YouTube 视频链接或视频 ID".into(),
    ))
}

/// A b23.tv share link: its path is a share code — which may merely look like
/// a BV id — so the BV id exists only after yt-dlp resolves it. The host root
/// alone is not a share link.
fn is_b23_short_link(url: &str) -> bool {
    Url::parse(url).ok().is_some_and(|u| {
        matches!(u.host_str(), Some("b23.tv" | "www.b23.tv"))
            && !u.path().trim_matches('/').is_empty()
    })
}

/// A bilibili `/av<digits>` page: a single video, but its BV id exists only
/// after the view API or yt-dlp resolves it. Only the video paths count —
/// `/av<n>` or `/video/av<n>` — not an `av…` segment on some list page.
fn is_bilibili_av_page(url: &str) -> bool {
    Url::parse(url).ok().is_some_and(|u| {
        let segments: Vec<&str> = u
            .path_segments()
            .map(|segments| segments.filter(|s| !s.is_empty()).collect())
            .unwrap_or_default();
        let is_av = |segment: &str| {
            segment
                .strip_prefix("av")
                .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()))
        };
        match segments.as_slice() {
            [only] => is_av(only),
            [first, second] => first.eq_ignore_ascii_case("video") && is_av(second),
            _ => false,
        }
    })
}

/// The Bilibili video id for an enqueue or a conflict check. `canonical_url`
/// is the backend-canonicalized URL when the caller supplied one. A URL that
/// carries a well-formed BV id is authoritative: it must agree with a
/// supplied id and keys the job even when the payload's id is empty. A b23.tv
/// short link, an av page and a legacy conflict payload carry no BV id before
/// the video is resolved: there the supplied id is the key and must itself
/// have the BV shape. Any other URL — the home page, a malformed or
/// lowercase `bv` in the path — names no single video and is refused, so
/// nothing keys dedupe or the conflict check on an id that is not one.
fn resolve_bilibili_video_id(canonical_url: Option<&str>, supplied_id: &str) -> AppResult<String> {
    let supplied_key = || {
        if supplied_id.is_empty() {
            Err(AppError::Message("缺少视频 ID，请重新解析".into()))
        } else if crate::space::is_valid_bvid(supplied_id) {
            Ok(supplied_id.to_string())
        } else {
            Err(AppError::Message("视频 ID 无效，请重新解析".into()))
        }
    };
    let Some(url) = canonical_url else {
        return supplied_key();
    };
    if is_b23_short_link(url) || is_bilibili_av_page(url) {
        return supplied_key();
    }
    let Some(canonical_id) =
        platform::canonical_video_id(url).filter(|id| crate::space::is_valid_bvid(id))
    else {
        return Err(AppError::Message("请输入有效的视频链接".into()));
    };
    if !supplied_id.is_empty() && supplied_id != canonical_id {
        return Err(AppError::Message("视频信息与链接不匹配，请重新解析".into()));
    }
    Ok(canonical_id)
}

/// Async so the per-page save-directory stats of the conflict check run on the
/// async runtime (`enqueue_download`): a stalled network mount must not block
/// the main thread for a stat per page.
#[tauri::command]
pub async fn check_download_conflict(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    args: CheckConflictArgs,
) -> AppResult<DownloadConflict> {
    ensure_main_window_label(window.label())?;
    check_download_conflict_impl(&state, args).await
}

/// [`check_download_conflict`] body, split out so tests can drive the video
/// id cross-check without a Tauri `State`.
async fn check_download_conflict_impl(
    state: &AppState,
    args: CheckConflictArgs,
) -> AppResult<DownloadConflict> {
    if args.page_indexes.is_empty() {
        return Ok(DownloadConflict {
            downloading: false,
            exists: false,
            file_exists: false,
        });
    }

    let settings = state
        .settings
        .lock()
        .map_err(|_| AppError::Message("settings lock poisoned".into()))?
        .clone();
    let (platform, canonical_url) = if let Some(raw_url) = args.url.as_deref() {
        let canonical =
            platform::require_supported(raw_url).map_err(|e| AppError::Message(e.into()))?;
        let platform = platform::platform_for_url(&canonical)
            .ok_or_else(|| AppError::Message("暂不支持该链接".into()))?;
        (platform, Some(canonical))
    } else {
        let platform = match args.platform.as_deref() {
            None => platform::Platform::Bilibili,
            Some(value) => platform::Platform::parse(value)
                .ok_or_else(|| AppError::Message(format!("不支持的平台: {value}")))?,
        };
        (platform, None)
    };
    if platform == platform::Platform::YouTube && args.page_indexes.iter().any(|&index| index != 1)
    {
        return Err(AppError::Message("YouTube 视频暂仅支持单页下载".into()));
    }
    let video_id = match platform {
        platform::Platform::YouTube => {
            resolve_youtube_conflict_video_id(canonical_url.as_deref(), &args.video_id)?
        }
        // Same cross-check as enqueue_download: the id predicts every
        // conflict below, so a Bilibili pair that disagrees is refused too.
        platform::Platform::Bilibili => {
            resolve_bilibili_video_id(canonical_url.as_deref(), &args.video_id)?
        }
    };
    let title = if args.title.is_empty() {
        video_id.clone()
    } else {
        args.title.clone()
    };
    // Mirror enqueue_download: legacy bestaudio rows count as m4a jobs.
    let audio_format = match normalize_audio_format(args.audio_format)? {
        Some(fmt) => Some(fmt),
        None if args.format_id.starts_with("bestaudio") => Some("m4a".into()),
        None => None,
    };
    let multi_page = args.page_indexes.len() > 1;
    let template = if platform == platform::Platform::Bilibili {
        ensure_playlist_index_template(&settings.filename_template, multi_page)
    } else {
        settings.filename_template.clone()
    };

    state.downloads.check_conflict(
        platform.as_str(),
        &video_id,
        &args.page_indexes,
        &args.format_id,
        audio_format.as_deref(),
        &title,
        &args.uploader,
        &template,
    )
}

fn fallback_save_dir(app_dir: &Path) -> PathBuf {
    app_dir.join("downloads")
}

/// Prefer the OS Downloads folder (locale-aware). Fall back to app data.
pub fn default_save_dir(app: &AppHandle, app_dir: &Path) -> PathBuf {
    app.path()
        .download_dir()
        .unwrap_or_else(|_| fallback_save_dir(app_dir))
}

/// Surfaced in the UI when this session's downloads are redirected because the
/// configured save directory could not be used.
pub(crate) const SAVE_DIR_UNAVAILABLE_NOTICE: &str = "保存目录不可用";

/// Surfaced in the UI when startup cookie materialization failed: the login
/// chip keeps reading "logged in" from the cookie store, but `cookies.txt` is
/// missing so this session's downloads cannot carry the login until a rewrite
/// succeeds (resume/retry rematerialize and refuse rather than silently run
/// logged-out).
pub(crate) const COOKIE_MATERIALIZE_NOTICE: &str = "B 站登录 Cookie 准备失败，B 站下载将无法启动";

/// Where this session's downloads write, and any startup notice about it.
pub(crate) struct SaveDirPlan {
    /// Directory downloads use this session (may differ from
    /// `settings.save_dir` when the configured one is unusable).
    pub effective: PathBuf,
    /// UI notice to show when `effective` is not the configured directory.
    pub notice: Option<String>,
}

/// Fill in a first-run `save_dir` and choose the directory this session's
/// downloads write to.
pub(crate) fn apply_save_dir(
    settings: &mut AppSettings,
    default_dir: PathBuf,
    app_dir: &Path,
) -> AppResult<SaveDirPlan> {
    let intended = if settings.save_dir.is_empty() {
        // First run: record the default, but only when it survives a UTF-8
        // round-trip. settings.json stores a String; a lossy write would pin a
        // U+FFFD path the real directory can never match, and every later
        // startup would keep falling back from that melt.
        if let Ok(utf8) = default_dir.clone().into_os_string().into_string() {
            settings.save_dir = utf8;
            let _ = settings_store::save_settings(app_dir, settings);
        }
        default_dir
    } else {
        PathBuf::from(&settings.save_dir)
    };

    if std::fs::create_dir_all(&intended).is_ok() {
        return Ok(SaveDirPlan {
            effective: intended,
            notice: None,
        });
    }
    // A directory that cannot be created right now (external drive unmounted,
    // network share gone) must not rewrite the configured save_dir: the
    // fallback is for this session only, and the UI is told where downloads
    // actually went.
    let fallback = fallback_save_dir(app_dir);
    std::fs::create_dir_all(&fallback)?;
    Ok(SaveDirPlan {
        effective: fallback,
        notice: Some(SAVE_DIR_UNAVAILABLE_NOTICE.to_string()),
    })
}

fn rematerialize_cookies(state: &AppState) -> AppResult<Option<PathBuf>> {
    state.auth.materialize_cookies_file().map_err(|e| {
        // Explicit text: the raw io string ("Is a directory") would reach the
        // user's toast as-is with no mention of what actually failed.
        AppError::Message(format!("Cookie 文件准备失败，请稍后重试: {e}"))
    })
}

/// Materialize `cookies.txt` for this session and report the UI notice when
/// the rewrite fails. A locked/ACL'd file must not block launch: the failure
/// is logged and a notice is recorded instead — and every resume/retry
/// re-materializes the file and refuses to restart while the rewrite still
/// fails, rather than silently running logged-out.
fn startup_cookie_notice(auth: &AuthManager) -> Option<String> {
    if let Err(e) = auth.materialize_cookies_file() {
        tracing::warn!(target: "core", "app: Cookie 文件准备失败: {e}");
        return Some(COOKIE_MATERIALIZE_NOTICE.to_string());
    }
    None
}

/// Build a Bilibili page URL using 1-based `?p=` (page 1 omits the query).
fn page_url(base: &str, page_index: u32) -> String {
    if page_index <= 1 {
        return strip_page_query(base);
    }
    if let Ok(mut u) = Url::parse(base) {
        let pairs: Vec<(String, String)> = u
            .query_pairs()
            .filter(|(k, _)| k != "p")
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect();
        u.query_pairs_mut().clear();
        for (k, v) in &pairs {
            u.query_pairs_mut().append_pair(k, v);
        }
        u.query_pairs_mut()
            .append_pair("p", &page_index.to_string());
        return u.to_string();
    }
    format!("{base}?p={page_index}")
}

fn strip_page_query(base: &str) -> String {
    let Ok(mut u) = Url::parse(base) else {
        return base.to_string();
    };
    if u.query_pairs().all(|(k, _)| k != "p") {
        return base.to_string();
    }
    let pairs: Vec<(String, String)> = u
        .query_pairs()
        .filter(|(k, _)| k != "p")
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    if pairs.is_empty() {
        u.set_query(None);
    } else {
        u.query_pairs_mut().clear();
        for (k, v) in &pairs {
            u.query_pairs_mut().append_pair(k, v);
        }
    }
    u.to_string()
}

/// Whether `template` already names the page through a `playlist_index`
/// field in any of its forms — `%(playlist_index)s`, `%(playlist_index)02d`,
/// `%(playlist_index|0)03d` — read with the token boundaries
/// `naming::validate_output_template` accepts (`%(` to the first `)`, the
/// field before any `>format` or `|default`).
fn template_has_playlist_index(template: &str) -> bool {
    let mut rest = template;
    while let Some(start) = rest.find("%(")
        && let Some(close) = rest[start + 2..].find(')')
    {
        let inner = &rest[start + 2..start + 2 + close];
        let field = inner.split_once('>').map_or(inner, |(field, _)| field);
        let field = field.split_once('|').map_or(field, |(field, _)| field);
        if field == "playlist_index" {
            return true;
        }
        rest = &rest[start + 2 + close + 1..];
    }
    false
}

/// Avoid multi-P filename collisions when the template has no playlist index token.
/// The two-digit form keeps pages in order under name sorting;
/// `naming::bake_page_index` fills it with the job's page index before yt-dlp
/// runs (a one-video run has no playlist and would render the token as NA).
pub fn ensure_playlist_index_template(template: &str, multi_page: bool) -> String {
    if !multi_page || template_has_playlist_index(template) {
        return template.to_string();
    }
    if let Some(pos) = template.rfind(".%(ext)s") {
        let mut out = String::with_capacity(template.len() + 24);
        out.push_str(&template[..pos]);
        out.push_str(" [P%(playlist_index)02d]");
        out.push_str(&template[pos..]);
        return out;
    }
    format!("{template} [P%(playlist_index)02d]")
}

fn tauri_cookie_to_app(c: &tauri::webview::Cookie<'_>) -> Cookie {
    let expiration = c
        .expires_datetime()
        .map(|dt| dt.unix_timestamp().max(0) as u64)
        .unwrap_or(0);
    let domain = c.domain().unwrap_or(".bilibili.com").to_string();
    Cookie {
        domain: domain.clone(),
        include_subdomains: domain.starts_with('.'),
        path: c.path().unwrap_or("/").to_string(),
        secure: c.secure().unwrap_or(true),
        expiration,
        name: c.name().to_string(),
        value: c.value().to_string(),
    }
}

/// Pure URL classification, no network. Bilibili space URLs and YouTube
/// playlist/channel URLs enter their list views; YouTube single-video URLs
/// are Videos; everything else keeps the existing resolve flow (and its
/// errors).
#[tauri::command]
pub fn detect_url(state: State<'_, AppState>, url: String) -> models::UrlKind {
    if platform::platform_for_url(&url) == Some(platform::Platform::YouTube) {
        state.youtube_platform.classify_url(&url)
    } else {
        state.platform.classify_url(&url)
    }
}

/// The resolve orchestration's production event sink: the Tauri app handle.
struct TauriResolveEvents {
    app: AppHandle,
}

impl platform::ResolveEvents for TauriResolveEvents {
    fn emit_meta(&self, event: &'static str, request_id: u64, meta: &VideoMeta) {
        let _ = self.app.emit(
            event,
            &ResolveMetaEvent {
                request_id,
                meta: meta.clone(),
            },
        );
    }

    fn emit_formats_failed(&self, request_id: u64, error: &str) {
        let _ = self.app.emit(
            RESOLVE_FORMATS_FAILED_EVENT,
            &ResolveFormatsFailedEvent {
                request_id,
                error: error.to_string(),
            },
        );
    }
}

#[tauri::command]
pub async fn resolve_url(
    app: AppHandle,
    state: State<'_, AppState>,
    url: String,
    force: Option<bool>,
    request_id: Option<u64>,
) -> AppResult<VideoMeta> {
    let force = force.unwrap_or(false);
    let url = platform::require_supported(&url).map_err(|e| AppError::Message(e.into()))?;
    let kind = platform::platform_for_url(&url)
        .ok_or_else(|| AppError::Message("暂不支持该链接".into()))?;

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);

    // Cookies are a Bilibili-only capability in v1: YouTube never reads,
    // materializes, or sends the Bilibili cookie jar. Both the jar and the
    // request header come from one locked session read so a concurrent
    // logout/login cannot pair them across revisions. The revision is read
    // before that session goes out, so a -101 the fast path reports can
    // only mark the session the request actually used.
    let session_revision = state.auth.session_revision();
    let (cookies, cookie_header) = if kind == platform::Platform::Bilibili {
        state.auth.materialize_cookies_with_header()?
    } else {
        (None, None)
    };
    let platform_impl: &dyn platform::VideoPlatform = match kind {
        platform::Platform::Bilibili => state.platform.as_ref(),
        platform::Platform::YouTube => state.youtube_platform.as_ref(),
    };
    let active = match kind {
        platform::Platform::Bilibili => &state.active_resolve_id,
        platform::Platform::YouTube => &state.active_youtube_resolve_id,
    };

    // Same builder settings as the shared client (UA + 8s timeouts), so the
    // clone is behavior-identical to the private build this used to do per
    // resolve — one connection pool and DNS cache instead of fresh ones
    // every call.
    let client = state.http_client.clone();
    // A view/playurl -101 means the stored session is dead: the favorites
    // paths mark it through notify_login_required; resolve has no error to
    // branch on (it falls back to yt-dlp), so the fast path reports it.
    let emit_app = app.clone();
    let session_rejected = || {
        mark_session_possibly_expired(&emit_app, &state.auth, session_revision);
    };
    let ctx = platform::ResolveCtx {
        client: &client,
        cookie_header: cookie_header.as_deref(),
        session_rejected: Some(&session_rejected),
    };
    let events = TauriResolveEvents { app };
    run_resolve(ResolveTask {
        platform: platform_impl,
        kind,
        events: &events,
        downloads: &state.downloads,
        active,
        seq: &state.resolve_seq,
        ytdlp_cfg: &state.ytdlp,
        cookies_path: cookies.as_deref(),
        ctx: &ctx,
        url,
        force,
        request_id,
        now,
    })
    .await
}

/// B21: the generic resolve orchestrator. Request-id lifecycle, the stale
/// resolve sweep, cache TTL, event emission, the fallback gate, and the
/// cache store are platform-independent; every bilibili-specific step sits
/// behind the [`platform::VideoPlatform`] trait. Zero functional change
/// from the pre-B21 inline flow — including event ordering (the partial
/// event is gated on is_current, the per-sample progress events are not:
/// the frontend filters stale request ids) and including the B12 gate: a
/// resolve superseded while its fast path ran returns cancelled instead of
/// spawning the full yt-dlp parse.
/// Everything one resolve invocation needs: the long-lived dependencies
/// (platform seam, event sink, download manager, active-id, sidecar config,
/// cookie jar) plus the per-call inputs. One struct instead of an
/// eleven-parameter function.
struct ResolveTask<'a> {
    platform: &'a dyn platform::VideoPlatform,
    kind: platform::Platform,
    events: &'a dyn platform::ResolveEvents,
    downloads: &'a DownloadManager,
    active: &'a AtomicU64,
    seq: &'a AtomicU64,
    ytdlp_cfg: &'a YtDlpConfig,
    cookies_path: Option<&'a std::path::Path>,
    ctx: &'a platform::ResolveCtx<'a>,
    url: String,
    force: bool,
    request_id: Option<u64>,
    now: i64,
}

async fn run_resolve(task: ResolveTask<'_>) -> AppResult<VideoMeta> {
    let ResolveTask {
        platform,
        kind,
        events,
        downloads,
        active,
        seq,
        ytdlp_cfg,
        cookies_path,
        ctx,
        url,
        force,
        request_id,
        now,
    } = task;
    // The scope input is the materialized jar path, not the cookie header:
    // a logged-in session whose jar write failed resolves under the guest
    // scope (pre-B21 behavior — the header alone does not make the store
    // authed).
    // Claim before the cache lookup too: a superseded/forged supplied id must
    // be cancelled even when a fresh cache entry could have answered it.
    // A new request supersedes the in-flight one: claim already marked it
    // stale, so kill its full yt-dlp parse (and platform list fallbacks)
    // before any cache lookup — a cache hit returns early and must not leave
    // an orphaned parse running to completion for a result that can no
    // longer be committed. Only registrations older than the claim snapshot
    // are swept, and a claim preempted since its CAS does not sweep at all:
    // a newer request's children must survive an older claim resuming late.
    // (The fast view/playurl path is HTTP-only and cheap; the is_current
    // guards already discard its stale results.)
    let request_id = claim_request_and_sweep(
        downloads.child_registry(),
        active,
        seq,
        kind.as_str(),
        request_id,
        "解析已取消（有更新的请求）",
    )
    .await?;

    let scope = platform.cache_scope(cookies_path.is_some());

    if !force {
        for key in platform.cache_lookup_keys(&url, scope) {
            if let Some((mut meta, fetched_at)) = downloads.get_resolve_cache(&key)?
                && resolve_cache::is_fresh(fetched_at, now, resolve_cache::RESOLVE_CACHE_TTL_SECS)
            {
                meta.formats = ytdlp::finalize_formats_for_pages(
                    std::mem::take(&mut meta.formats),
                    meta.pages.len(),
                );
                tracing::debug!(target: "core", "resolve: 缓存命中 {}", meta.id);
                return Ok(meta);
            }
        }
    }

    let is_current = || is_resolve_current(active.load(Ordering::SeqCst), request_id);

    tracing::info!(
        target: "core",
        "resolve: 开始 {}",
        platform.log_subject(&url).as_deref().unwrap_or("未知")
    );

    // Fast path: the platform's cheap HTTP resolution. emit_partial carries
    // the orchestrator's is_current gate (false = superseded: the platform
    // aborts, exactly like the old `Ok(partial) if is_current()` arm);
    // emit_formats_progress is ungated, the frontend filters stale ids.
    let fast = platform
        .fast_metadata(
            ctx,
            &url,
            &|partial: VideoMeta| -> bool {
                if !is_current() {
                    return false;
                }
                events.emit_meta(RESOLVE_PARTIAL_EVENT, request_id, &partial);
                true
            },
            &|progress_meta: VideoMeta| {
                events.emit_meta(RESOLVE_FORMATS_PROGRESS_EVENT, request_id, &progress_meta);
            },
        )
        .await;

    let final_meta = match fast {
        Some(platform::FastResolve {
            mut meta,
            formats: Some((formats, audio_formats)),
        }) => {
            meta.formats = formats;
            meta.audio_formats = audio_formats;
            meta
        }
        // Superseded between the sweep and this spawn (the HTTP fast path
        // can take seconds): a newer resolve owns the flow now, so do not
        // start a full parse nobody will consume — same verdict the killed
        // path below would reach, without burning the yt-dlp run.
        _ if !is_current() => {
            return Err(AppError::with_kind(
                crate::error::ErrorKind::Cancelled,
                "解析已取消（有更新的请求）",
            ));
        }
        fast => {
            // Fallback: the existing full yt-dlp path.
            match ytdlp::resolve_meta(
                downloads.child_registry(),
                ytdlp_cfg,
                &url,
                cookies_path,
                kind,
                &is_current,
            )
            .await
            {
                Ok(ytdlp_meta) => match fast.map(|f| f.meta) {
                    Some(partial) => platform.merge_fallback(partial, ytdlp_meta),
                    None => ytdlp_meta,
                },
                Err(e) => {
                    if let Some(partial) = fast.map(|f| f.meta) {
                        // Keep the rendered card and tell the UI formats finished loading.
                        events.emit_formats_failed(request_id, &e.to_string());
                        return Ok(partial);
                    }
                    tracing::error!(
                        target: "core",
                        "resolve: 失败 {}",
                        crate::activity_log::clean_log_message(&e.to_string())
                    );
                    return Err(e);
                }
            }
        }
    };

    if !is_current() {
        return Err(AppError::with_kind(
            crate::error::ErrorKind::Cancelled,
            "解析已取消（有更新的请求）",
        ));
    }
    for key in platform.cache_store_keys(&url, &final_meta.id, scope) {
        finish_resolve_on_cache_write(
            downloads.upsert_resolve_cache(&key, &final_meta, now),
            |message| {
                events.emit_formats_failed(request_id, message);
            },
        )?;
    }
    events.emit_meta(RESOLVE_COMPLETE_EVENT, request_id, &final_meta);
    Ok(final_meta)
}

#[tauri::command]
pub async fn space_list_videos(
    state: State<'_, AppState>,
    mid: u64,
    pn: u32,
    keyword: Option<String>,
    order: Option<String>,
    request_id: Option<u64>,
) -> AppResult<models::SpacePage> {
    let pn = pn.max(1);
    let order = order
        .as_deref()
        .and_then(crate::space::SpaceOrder::parse)
        .unwrap_or(crate::space::SpaceOrder::Pubdate);
    let keyword = keyword.unwrap_or_default();

    let active = &state.active_resolve_id;
    let request_id = claim_request_and_sweep(
        state.downloads.child_registry(),
        active,
        &state.resolve_seq,
        "bilibili",
        request_id,
        "请求已取消（有更新的请求）",
    )
    .await?;
    let is_current = || is_resolve_current(active.load(Ordering::SeqCst), request_id);

    let stored_cookies = state.auth.usable_cookies()?;
    let cookie_header = stored_cookies
        .as_deref()
        .map(cookies::cookie_header_for_bilibili)
        .filter(|s| !s.is_empty());
    let client = state.http_client.clone();

    let primary = match state
        .platform
        .wbi()
        .get_or_fetch(&client, cookie_header.as_deref())
        .await
    {
        Ok(keys) => {
            crate::space::fetch_arc_search(
                &client,
                &keys,
                mid,
                pn,
                &keyword,
                order,
                cookie_header.as_deref(),
            )
            .await
        }
        Err(e) => Err(AppError::Message(format!("wbi keys 获取失败: {e}"))),
    };

    match primary {
        Ok(page) => Ok(page),
        Err(primary_err) => {
            tracing::warn!(
                target: "core",
                "space: 主路径失败，尝试降级: {}",
                primary_err
            );
            state.platform.wbi().invalidate();
            // A newer request (resolve or another list page) owns the flow
            // now: do not materialize or spawn the 30s fallback for it.
            if !is_current() {
                return Err(cancelled_request("请求已取消（有更新的请求）"));
            }
            if !crate::space::fallback_allowed(&keyword, order) {
                return Err(crate::space::degraded_reject_error(&keyword));
            }
            // Only the yt-dlp fallback reads the cookies file; the primary
            // path talks to the API with the header alone. Materialize from
            // the authoritative store, not the pre-request header snapshot.
            let cookies_path = state.auth.materialize_cookies_file()?;
            let page = pn as u64;
            let size = crate::space::SPACE_PAGE_SIZE as u64;
            let start = (page - 1) * size + 1;
            let end = page * size;
            crate::space::fetch_via_ytdlp(
                state.downloads.child_registry(),
                &state.ytdlp.yt_dlp_path,
                mid,
                start,
                end,
                cookies_path.as_deref(),
                &is_current,
            )
            .await
        }
    }
}

/// List one page of a canonical YouTube playlist/channel collection through
/// yt-dlp's flat-playlist extractor. Reads no cookies and never accepts a raw
/// unvalidated URL into the child process arguments.
#[tauri::command]
pub async fn youtube_list_videos(
    state: State<'_, AppState>,
    url: String,
    page: u32,
    request_id: Option<u64>,
) -> AppResult<models::YoutubeListPage> {
    youtube_list_videos_impl(&state, &url, page, request_id).await
}

async fn youtube_list_videos_impl(
    state: &AppState,
    url: &str,
    page: u32,
    request_id: Option<u64>,
) -> AppResult<models::YoutubeListPage> {
    let collection = platform::canonicalize_collection_url(url)
        .map_err(|e| AppError::Message(e.message().into()))?;
    if collection.is_channel_playlists() {
        return Err(AppError::Message(
            "该链接是频道的播放列表页，请先选择具体播放列表".into(),
        ));
    }
    let canonical = collection.canonical_url();
    let (start, end) = crate::youtube_list::page_window(page)?;
    let active = &state.active_youtube_resolve_id;
    let request_id = claim_request_and_sweep(
        state.downloads.child_registry(),
        active,
        &state.resolve_seq,
        "youtube",
        request_id,
        "列表请求已取消（有更新的请求）",
    )
    .await?;
    let is_current = || is_resolve_current(active.load(Ordering::SeqCst), request_id);
    crate::youtube_list::fetch_collection_via_ytdlp(
        state.downloads.child_registry(),
        &state.ytdlp,
        &canonical,
        start,
        end,
        &is_current,
    )
    .await
}

/// List one page of a channel's `/playlists` tab through yt-dlp's
/// flat-playlist extractor: playlist references (id, title, cover), not
/// videos. Reads no cookies; only the `/playlists` tab shape is accepted.
#[tauri::command]
pub async fn youtube_list_playlists(
    state: State<'_, AppState>,
    url: String,
    page: u32,
    request_id: Option<u64>,
) -> AppResult<models::YoutubePlaylistPage> {
    youtube_list_playlists_impl(&state, &url, page, request_id).await
}

async fn youtube_list_playlists_impl(
    state: &AppState,
    url: &str,
    page: u32,
    request_id: Option<u64>,
) -> AppResult<models::YoutubePlaylistPage> {
    let collection = platform::canonicalize_collection_url(url)
        .map_err(|e| AppError::Message(e.message().into()))?;
    if !collection.is_channel_playlists() {
        return Err(AppError::Message(
            platform::YoutubeCollectionError::UnsupportedLink
                .message()
                .into(),
        ));
    }
    let canonical = collection.canonical_url();
    let (start, end) = crate::youtube_list::page_window(page)?;
    let active = &state.active_youtube_resolve_id;
    let request_id = claim_request_and_sweep(
        state.downloads.child_registry(),
        active,
        &state.resolve_seq,
        "youtube",
        request_id,
        "列表请求已取消（有更新的请求）",
    )
    .await?;
    let is_current = || is_resolve_current(active.load(Ordering::SeqCst), request_id);
    crate::youtube_list::fetch_playlists_via_ytdlp(
        state.downloads.child_registry(),
        &state.ytdlp,
        &canonical,
        start,
        end,
        &is_current,
    )
    .await
}

#[tauri::command]
pub async fn space_info(state: State<'_, AppState>, mid: u64) -> AppResult<models::SpaceInfo> {
    const TTL: std::time::Duration = std::time::Duration::from_secs(600);
    if let Some(name) = state.platform.cached_space_name(mid, TTL) {
        return Ok(models::SpaceInfo { name });
    }

    let stored_cookies = state.auth.usable_cookies()?;
    let cookie_header = stored_cookies
        .as_deref()
        .map(cookies::cookie_header_for_bilibili)
        .filter(|s| !s.is_empty());
    let client = state.http_client.clone();

    let fetched = async {
        let keys = state
            .platform
            .wbi()
            .get_or_fetch(&client, cookie_header.as_deref())
            .await?;
        crate::space::fetch_acc_info(&client, &keys, mid, cookie_header.as_deref()).await
    }
    .await;

    match fetched {
        Ok(name) => {
            // An empty name means an anomalous payload, not a real value; do
            // not pin it in the cache where it would outlive the anomaly.
            if !name.is_empty() {
                state
                    .platform
                    .remember_space_name(mid, &name, std::time::Instant::now());
            }
            Ok(models::SpaceInfo { name })
        }
        // Spec: an acc/info failure must not block the list; the UI falls back to the "N videos" header.
        Err(e) => {
            tracing::warn!(target: "core", "space: acc/info 失败（UI 缺省）: {e}");
            Ok(models::SpaceInfo {
                name: String::new(),
            })
        }
    }
}

/// Read the Bilibili cookie header from the in-memory auth store only.
/// Favorites/Watch Later reads must not materialize or refresh `cookies.txt`.
fn bilibili_cookie_header(auth: &AuthManager) -> AppResult<String> {
    let Some(stored) = auth.usable_cookies()? else {
        return Err(crate::bilibili_favorites::login_required_error());
    };
    if !cookies::has_bilibili_sessdata(&stored) {
        return Err(crate::bilibili_favorites::login_required_error());
    }
    let header = cookies::cookie_header_for_bilibili(&stored);
    if header.is_empty() {
        return Err(crate::bilibili_favorites::login_required_error());
    }
    Ok(header)
}

async fn bilibili_favorites_folders_for(
    client: &reqwest::Client,
    auth: &AuthManager,
    base_url: &str,
) -> AppResult<Vec<models::FavoriteFolder>> {
    let cookie_header = bilibili_cookie_header(auth)?;
    let nav =
        crate::bilibili_favorites::fetch_nav_at(client, base_url, Some(&cookie_header)).await?;
    let login = crate::bilibili_favorites::require_login(nav)?;
    crate::bilibili_favorites::fetch_favorite_folders_at(
        client,
        base_url,
        login.keys.as_ref(),
        login.mid,
        Some(&cookie_header),
    )
    .await
}

async fn bilibili_favorite_videos_for(
    client: &reqwest::Client,
    auth: &AuthManager,
    base_url: &str,
    media_id: u64,
    pn: u32,
    order: Option<String>,
    keyword: Option<String>,
) -> AppResult<models::FavoritePage> {
    let query = crate::bilibili_favorites::validate_favorite_query(
        media_id,
        pn,
        order.as_deref(),
        keyword.as_deref(),
    )?;
    let cookie_header = bilibili_cookie_header(auth)?;
    let nav =
        crate::bilibili_favorites::fetch_nav_at(client, base_url, Some(&cookie_header)).await?;
    let login = crate::bilibili_favorites::require_login(nav)?;
    crate::bilibili_favorites::fetch_favorite_videos_at(
        client,
        base_url,
        login.keys.as_ref(),
        &query,
        Some(&cookie_header),
    )
    .await
}

async fn bilibili_watchlater_for(
    client: &reqwest::Client,
    auth: &AuthManager,
    base_url: &str,
    order: Option<String>,
    keyword: Option<String>,
) -> AppResult<models::WatchLaterPage> {
    let query = crate::bilibili_favorites::validate_watch_later_query(
        order.as_deref(),
        keyword.as_deref(),
    )?;
    let cookie_header = bilibili_cookie_header(auth)?;
    let page =
        crate::bilibili_favorites::fetch_watch_later_at(client, base_url, Some(&cookie_header))
            .await?;
    Ok(crate::bilibili_favorites::apply_watch_later_query(
        page, &query,
    ))
}

/// A backend -101 means the stored session is dead even when local cookie
/// presence still reads `logged_in`; persist `possibly_expired` for the
/// session revision the request started under and notify the AuthChip.
fn notify_login_required<T>(
    window: &tauri::WebviewWindow,
    auth: &AuthManager,
    session_revision: u64,
    result: AppResult<T>,
) -> AppResult<T> {
    if let Err(err) = &result
        && crate::bilibili_favorites::is_login_required_error(err)
    {
        mark_session_possibly_expired(window.app_handle(), auth, session_revision);
    }
    result
}

/// Persist a -101 rejection for the session revision the request started
/// under and tell the AuthChip; `false` when a newer login/logout already
/// replaced that session or there is no stored session to mark.
fn mark_session_possibly_expired(
    app: &AppHandle,
    auth: &AuthManager,
    session_revision: u64,
) -> bool {
    if auth.mark_possibly_expired(session_revision) {
        let _ = app.emit("auth://status", models::AuthStatus::PossiblyExpired);
        return true;
    }
    false
}

#[tauri::command]
pub async fn bilibili_favorites_folders(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
) -> AppResult<Vec<models::FavoriteFolder>> {
    ensure_main_window_label(window.label())?;
    let client = state.http_client.clone();
    let session_revision = state.auth.session_revision();
    let result =
        bilibili_favorites_folders_for(&client, &state.auth, crate::bilibili_favorites::API_BASE)
            .await;
    notify_login_required(&window, &state.auth, session_revision, result)
}

#[tauri::command]
pub async fn bilibili_favorite_videos(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    media_id: u64,
    pn: u32,
    order: Option<String>,
    keyword: Option<String>,
) -> AppResult<models::FavoritePage> {
    ensure_main_window_label(window.label())?;
    let client = state.http_client.clone();
    let session_revision = state.auth.session_revision();
    let result = bilibili_favorite_videos_for(
        &client,
        &state.auth,
        crate::bilibili_favorites::API_BASE,
        media_id,
        pn,
        order,
        keyword,
    )
    .await;
    notify_login_required(&window, &state.auth, session_revision, result)
}

#[tauri::command]
pub async fn bilibili_watchlater(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    order: Option<String>,
    keyword: Option<String>,
) -> AppResult<models::WatchLaterPage> {
    ensure_main_window_label(window.label())?;
    let client = state.http_client.clone();
    let session_revision = state.auth.session_revision();
    let result = bilibili_watchlater_for(
        &client,
        &state.auth,
        crate::bilibili_favorites::API_BASE,
        order,
        keyword,
    )
    .await;
    notify_login_required(&window, &state.auth, session_revision, result)
}

/// Multi-P enqueues share one backend-minted batch id; a single-P enqueue
/// stays a standalone row with no batch.
fn batch_id_for_pages(page_count: usize) -> Option<String> {
    (page_count > 1).then(crate::download::new_batch_id)
}

/// Async so the per-item DB/FS loop of a multi-P selection runs on the async
/// runtime (the `bilibili_enqueue_batch` precedent) instead of the main thread.
#[tauri::command]
pub async fn enqueue_download(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    args: EnqueueArgs,
) -> AppResult<DownloadJob> {
    ensure_main_window_label(window.label())?;
    enqueue_download_impl(&state, args).await
}

/// [`enqueue_download`] body, split out so tests can drive the batch-key
/// assignment without a Tauri `State`.
async fn enqueue_download_impl(state: &AppState, args: EnqueueArgs) -> AppResult<DownloadJob> {
    if args.page_indexes.is_empty() {
        return Err(AppError::Message("请至少选择一个分 P".into()));
    }
    // Checked here, not just in resolve_url: this URL becomes an argv entry
    // for yt-dlp, and the two commands are reachable independently (the home
    // page passes the input box's current text, which outruns its own resolve).
    let base_url =
        platform::require_supported(&args.url).map_err(|e| AppError::Message(e.into()))?;
    // Derived from the canonical URL the backend validated, never from
    // frontend input, so the queue can trust the source label.
    let kind = platform::platform_for_url(&base_url)
        .ok_or_else(|| AppError::Message("暂不支持该链接".into()))?;
    let platform_name = kind.as_str().to_string();
    if kind == platform::Platform::YouTube && args.page_indexes.iter().any(|&index| index != 1) {
        return Err(AppError::Message("YouTube 视频暂仅支持单页下载".into()));
    }
    let video_id = match kind {
        platform::Platform::YouTube => {
            let canonical_id = platform::canonical_video_id(&base_url)
                .ok_or_else(|| AppError::Message("请输入有效的 YouTube 视频链接".into()))?;
            if !args.video_id.is_empty() && args.video_id != canonical_id {
                return Err(AppError::Message("视频信息与链接不匹配，请重新解析".into()));
            }
            canonical_id
        }
        // The BV id keys dedup, skip-existing and the row while yt-dlp
        // downloads base_url, so the pair must agree here too.
        platform::Platform::Bilibili => resolve_bilibili_video_id(Some(&base_url), &args.video_id)?,
    };

    let settings = state
        .settings
        .lock()
        .map_err(|_| AppError::Message("settings lock poisoned".into()))?
        .clone();
    let base_template = args
        .output_template
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or(&settings.filename_template);
    naming::validate_output_template(base_template).map_err(AppError::Message)?;
    let audio_format = match normalize_audio_format(args.audio_format.clone())? {
        Some(fmt) => Some(fmt),
        None if args.format_id.starts_with("bestaudio") => Some("m4a".into()),
        None => None,
    };
    if kind == platform::Platform::YouTube {
        let is_audio = audio_format.is_some();
        let is_video_selector = args.format_id.contains('+') || args.format_id.contains('/');
        if !is_audio && !is_video_selector {
            return Err(AppError::Message(
                "YouTube 视频格式无效，请重新解析视频".into(),
            ));
        }
        if audio_format.as_deref() == Some("flac") {
            return Err(AppError::Message(
                "YouTube 没有 Hi-Res 无损音源，无法下载 FLAC".into(),
            ));
        }
    }
    // FLAC is only real on the uncapped Hi-Res tier; a capped tier would
    // silently upsample a lossy stream into a "lossless" file.
    if audio_format.as_deref() == Some("flac")
        && crate::ytdlp::audio_tier_cap(&args.format_id).is_some()
    {
        return Err(AppError::Message("FLAC 仅支持 Hi-Res 无损档位".into()));
    }
    let multi_page = kind == platform::Platform::Bilibili && args.page_indexes.len() > 1;
    let batch_id = if multi_page {
        batch_id_for_pages(args.page_indexes.len())
    } else {
        None
    };
    let template = if kind == platform::Platform::Bilibili {
        ensure_playlist_index_template(base_template, multi_page)
    } else {
        base_template.to_string()
    };
    let title = if args.title.is_empty() {
        video_id.clone()
    } else {
        args.title.clone()
    };

    if kind == platform::Platform::Bilibili {
        let _ = rematerialize_cookies(state)?;
    }

    let save_as_copy = args.save_as_copy;
    let uploader = args.uploader;
    // Conflict naming must look where this session actually writes: the
    // fallback dir while the configured save_dir is unavailable.
    let save_dir = state.downloads.effective_save_dir()?;
    let page_count = args.page_indexes.len();

    let mut last = None;
    for page_index in args.page_indexes {
        let page_template = if save_as_copy {
            naming::next_available_output_template(
                &save_dir,
                &template,
                &title,
                &video_id,
                &uploader,
                page_index,
                audio_format.as_deref(),
            )
        } else {
            template.clone()
        };

        let job = DownloadJob {
            id: String::new(),
            url: if kind == platform::Platform::Bilibili {
                page_url(&base_url, page_index)
            } else {
                base_url.clone()
            },
            video_id: video_id.clone(),
            page_index,
            format_id: args.format_id.clone(),
            audio_format: audio_format.clone(),
            title: title.clone(),
            uploader: uploader.clone(),
            output_template: page_template,
            status: JobStatus::Pending,
            progress: 0.0,
            error: None,
            output_path: None,
            thumbnail_url: args.thumbnail_url.clone(),
            duration_secs: args.duration_secs,
            file_size: None,
            created_at: None,
            batch_id: batch_id.clone(),
            platform: platform_name.clone(),
            updated_at: None,
            package: None,
        };
        last = Some(
            state
                .downloads
                .enqueue(job, save_as_copy)
                .inspect_err(|e| {
                    warn_cmd(
                        &format!("download: 入队失败（{} P{page_index}）", video_id),
                        e,
                    );
                })?,
        );
    }
    tracing::info!(
        target: "core",
        "download: 入队 {}（{}，格式 {}，{} P{}）",
        crate::activity_log::clean_log_message(&title),
        video_id,
        args.format_id,
        page_count,
        if save_as_copy { "，另存副本" } else { "" }
    );
    last.ok_or_else(|| AppError::Message("未能创建下载任务".into()))
}

#[derive(Debug, Deserialize)]
pub struct BilibiliBatchArgs {
    pub items: Vec<models::BatchEnqueueItem>,
    pub format_id: String,
    #[serde(default)]
    pub audio_format: Option<String>,
    /// Space owner name, filled by the frontend from `space_info`. Batch
    /// enqueue has no per-video resolve, but every video in a space shares
    /// this uploader, and the skip-existing prediction needs it to expand
    /// `%(uploader)s` the same way the single-video path does. Empty (older
    /// callers / serde default) falls back to the empty-string expansion.
    #[serde(default)]
    pub uploader: String,
    /// Source feature for the queue label (`space` default, `favorites`,
    /// `watchlater`). Encoded into the backend-minted batch id.
    #[serde(default)]
    pub source: Option<String>,
}

fn bilibili_batch_id(source: Option<&str>) -> String {
    let prefix = match source.map(str::trim) {
        Some("favorites") => "favorites",
        Some("watchlater") => "watchlater",
        _ => "space",
    };
    crate::download::new_batch_id_for(prefix)
}

fn record_batch_outcome(
    result: &mut models::BatchEnqueueResult,
    kind: crate::download::EnqueueKind,
) {
    match kind {
        crate::download::EnqueueKind::Enqueued => result.enqueued += 1,
        crate::download::EnqueueKind::AlreadyExists => result.skipped_existing += 1,
        crate::download::EnqueueKind::DuplicateActive => result.skipped_active += 1,
    }
}

/// Maximum selected videos accepted by one Bilibili batch enqueue call
/// (mirrored by the frontend shared selection cap).
const MAX_BILIBILI_BATCH_ITEMS: usize = 500;

/// Maximum selected videos accepted by one YouTube batch enqueue call
/// (mirrored by the frontend selection cap).
const MAX_YOUTUBE_BATCH_ITEMS: usize = 500;

/// Pure batch-argument guards, extracted for testability: known tier, non-empty
/// items, 500-item cap, audio mode carries an audio format, FLAC only on
/// uncapped tiers.
fn validate_bilibili_batch_args(
    items: &[models::BatchEnqueueItem],
    format_id: &str,
    audio_format: Option<&str>,
) -> AppResult<()> {
    if !crate::ytdlp::BATCH_FORMAT_TIERS.contains(&format_id) {
        return Err(AppError::Message(format!("不支持的批量档位: {format_id}")));
    }
    if items.is_empty() {
        return Err(AppError::Message("请至少选择一个视频".into()));
    }
    if items.len() > MAX_BILIBILI_BATCH_ITEMS {
        return Err(AppError::Message(format!(
            "一次最多批量下载 {MAX_BILIBILI_BATCH_ITEMS} 个视频"
        )));
    }
    if audio_format.is_none() && format_id.starts_with("bestaudio") {
        return Err(AppError::Message("音频批量必须指定音频格式".into()));
    }
    if audio_format == Some("flac") && crate::ytdlp::audio_tier_cap(format_id).is_some() {
        return Err(AppError::Message("FLAC 仅支持 Hi-Res 无损档位".into()));
    }
    Ok(())
}

/// Refusal copy shared by both batch enqueues when `%(uploader)` cannot be
/// predicted: an empty uploader would make skip-existing dedup disagree with
/// the real uploader directory yt-dlp writes.
const MISSING_UPLOADER_TEMPLATE_ERROR: &str =
    "缺少 UP 主信息，无法按当前命名模板预测文件名，请单独解析后下载";

/// Item uploader wins when present after trimming; otherwise fall back to
/// the batch uploader so legacy space batches keep their single-uploader
/// prediction. Shared by both platforms so the skip-existing prediction
/// expands `%(uploader)s` exactly like the single-video path.
fn effective_uploader<'a>(item_uploader: Option<&'a str>, batch_uploader: &'a str) -> &'a str {
    item_uploader
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| batch_uploader.trim())
}

fn effective_batch_uploader(args: &BilibiliBatchArgs, item: &models::BatchEnqueueItem) -> String {
    effective_uploader(item.uploader.as_deref(), &args.uploader).to_string()
}

fn effective_youtube_batch_uploader(
    args: &YoutubeBatchArgs,
    item: &models::YoutubeBatchItem,
) -> String {
    effective_uploader(item.uploader.as_deref(), &args.uploader).to_string()
}

/// Whether an item's resolved uploader cannot predict a `%(uploader)`
/// template under skip-existing dedup, so the batch must refuse it up front.
fn missing_uploader_for_template(uploader: &str, settings: &AppSettings) -> bool {
    uploader.is_empty()
        && settings.skip_existing
        && settings.filename_template.contains("%(uploader")
}

/// Build the DownloadJob for one batch item from the shared batch args. Pure
/// so tests can pin the exact skip-existing prediction inputs — the uploader
/// included — that the batch path feeds `enqueue_classified`.
pub(crate) fn batch_item_to_job(
    args: &BilibiliBatchArgs,
    item: &models::BatchEnqueueItem,
    audio_format: &Option<String>,
    output_template: &str,
) -> DownloadJob {
    let title = if item.title.is_empty() {
        item.bvid.clone()
    } else {
        item.title.clone()
    };
    let url = format!("https://www.bilibili.com/video/{}", item.bvid);
    // Space batches only ever build Bilibili video URLs.
    let platform_name = platform::Platform::Bilibili.as_str().to_string();
    DownloadJob {
        id: String::new(),
        url,
        video_id: item.bvid.clone(),
        page_index: 1,
        format_id: args.format_id.clone(),
        audio_format: audio_format.clone(),
        title,
        // Per-item uploader (favorites/Watch Later can mix creators) falls
        // back to the batch args uploader for legacy space batches — the same
        // prediction input the single-video path records, so a `%(uploader)s`
        // template expands identically for dedup and the conflict pre-check.
        uploader: effective_batch_uploader(args, item),
        output_template: output_template.to_string(),
        status: JobStatus::Pending,
        progress: 0.0,
        error: None,
        output_path: None,
        thumbnail_url: item.cover.clone(),
        duration_secs: item.duration_secs,
        file_size: None,
        created_at: None,
        batch_id: None,
        platform: platform_name,
        updated_at: None,
        package: None,
    }
}

/// Batch enqueue: no per-video resolve; the unified tier goes straight to yt-dlp (spec §4.4).
/// Async so the per-item DB/disk loop never blocks the main thread on large batches.
#[tauri::command]
pub async fn bilibili_enqueue_batch(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    args: BilibiliBatchArgs,
) -> AppResult<models::BatchEnqueueResult> {
    ensure_main_window_label(window.label())?;
    bilibili_enqueue_batch_impl(&state, args).await
}

/// [`bilibili_enqueue_batch`] body, split out so tests can drive the shared
/// batch-key assignment without a Tauri `State`.
async fn bilibili_enqueue_batch_impl(
    state: &AppState,
    args: BilibiliBatchArgs,
) -> AppResult<models::BatchEnqueueResult> {
    let audio_format = normalize_audio_format(args.audio_format.clone())?;
    validate_bilibili_batch_args(&args.items, &args.format_id, audio_format.as_deref())?;
    let settings = state
        .settings
        .lock()
        .map_err(|_| AppError::Message("settings lock poisoned".into()))?
        .clone();
    naming::validate_output_template(&settings.filename_template).map_err(AppError::Message)?;
    let _ = rematerialize_cookies(state)?;
    // One batch id per call: skipped and failed items never reach the DB, so
    // the stored batch holds exactly the jobs this call enqueued. The source
    // prefix lets the queue distinguish favorites/watch-later from space.
    let batch_id = bilibili_batch_id(args.source.as_deref());

    let mut result = models::BatchEnqueueResult {
        enqueued: 0,
        skipped_existing: 0,
        skipped_active: 0,
        failed: Vec::new(),
    };
    for item in &args.items {
        if !crate::space::is_valid_bvid(&item.bvid) {
            result.failed.push(models::BatchEnqueueFailed {
                bvid: item.bvid.clone(),
                error: "无效的视频 ID".into(),
            });
            continue;
        }
        if missing_uploader_for_template(&effective_batch_uploader(&args, item), &settings) {
            result.failed.push(models::BatchEnqueueFailed {
                bvid: item.bvid.clone(),
                error: MISSING_UPLOADER_TEMPLATE_ERROR.into(),
            });
            continue;
        }
        let mut job = batch_item_to_job(&args, item, &audio_format, &settings.filename_template);
        job.batch_id = Some(batch_id.clone());
        // The item's failure text renders verbatim in the failure details,
        // so it takes the same Chinese mapping a thrown error gets on the wire.
        match state.downloads.enqueue_classified(&mut job, false) {
            Ok(kind) => record_batch_outcome(&mut result, kind),
            Err(e) => result.failed.push(models::BatchEnqueueFailed {
                bvid: item.bvid.clone(),
                error: e.user_message(),
            }),
        }
    }
    tracing::info!(
        target: "core",
        "bilibili: 批量入队 成功 {} / 已存在 {} / 队列重复 {} / 失败 {}",
        result.enqueued,
        result.skipped_existing,
        result.skipped_active,
        result.failed.len()
    );
    Ok(result)
}

#[derive(Debug, Deserialize)]
pub struct YoutubeBatchArgs {
    pub items: Vec<models::YoutubeBatchItem>,
    pub format_id: String,
    #[serde(default)]
    pub audio_format: Option<String>,
    #[serde(default)]
    pub uploader: String,
}

fn record_youtube_batch_outcome(
    result: &mut models::YoutubeBatchEnqueueResult,
    kind: crate::download::EnqueueKind,
) {
    match kind {
        crate::download::EnqueueKind::Enqueued => result.enqueued += 1,
        crate::download::EnqueueKind::AlreadyExists => result.skipped_existing += 1,
        crate::download::EnqueueKind::DuplicateActive => result.skipped_active += 1,
    }
}

fn validate_youtube_batch_args(
    items: &[models::YoutubeBatchItem],
    format_id: &str,
    audio_format: Option<&str>,
) -> AppResult<()> {
    if crate::ytdlp::youtube_batch_format_selector(format_id).is_none() {
        return Err(AppError::Message(format!("不支持的批量档位: {format_id}")));
    }
    if items.is_empty() {
        return Err(AppError::Message("请至少选择一个视频".into()));
    }
    if items.len() > MAX_YOUTUBE_BATCH_ITEMS {
        return Err(AppError::Message(format!(
            "一次最多批量下载 {MAX_YOUTUBE_BATCH_ITEMS} 个视频"
        )));
    }
    if audio_format == Some("flac") {
        return Err(AppError::Message(
            "YouTube 没有 Hi-Res 无损音源，无法下载 FLAC".into(),
        ));
    }
    if format_id.starts_with("bestaudio") {
        match audio_format {
            Some("m4a" | "mp3") => {}
            Some(other) => {
                return Err(AppError::Message(format!(
                    "YouTube 批量仅支持 m4a 或 mp3 音频格式: {other}"
                )));
            }
            None => return Err(AppError::Message("音频批量必须指定音频格式".into())),
        }
    } else if audio_format.is_some() {
        return Err(AppError::Message("视频批量不能指定音频格式".into()));
    }
    Ok(())
}

pub(crate) fn youtube_batch_item_to_job(
    args: &YoutubeBatchArgs,
    item: &models::YoutubeBatchItem,
    audio_format: &Option<String>,
    output_template: &str,
    selector: &str,
) -> DownloadJob {
    let title = if item.title.is_empty() {
        item.video_id.clone()
    } else {
        item.title.clone()
    };
    let uploader = effective_youtube_batch_uploader(args, item);
    DownloadJob {
        id: String::new(),
        url: format!("https://www.youtube.com/watch?v={}", item.video_id),
        video_id: item.video_id.clone(),
        page_index: 1,
        format_id: selector.to_string(),
        audio_format: audio_format.clone(),
        title,
        uploader,
        output_template: output_template.to_string(),
        status: JobStatus::Pending,
        progress: 0.0,
        error: None,
        output_path: None,
        thumbnail_url: item
            .cover
            .as_deref()
            .and_then(crate::youtube_list::normalize_youtube_cover),
        duration_secs: item.duration_secs,
        file_size: None,
        created_at: None,
        batch_id: None,
        platform: platform::Platform::YouTube.as_str().to_string(),
        updated_at: None,
        package: None,
    }
}

#[tauri::command]
pub async fn youtube_enqueue_batch(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    args: YoutubeBatchArgs,
) -> AppResult<models::YoutubeBatchEnqueueResult> {
    ensure_main_window_label(window.label())?;
    youtube_enqueue_batch_impl(&state, args).await
}

async fn youtube_enqueue_batch_impl(
    state: &AppState,
    args: YoutubeBatchArgs,
) -> AppResult<models::YoutubeBatchEnqueueResult> {
    let audio_format = normalize_audio_format(args.audio_format.clone())?;
    validate_youtube_batch_args(&args.items, &args.format_id, audio_format.as_deref())?;
    let selector = crate::ytdlp::youtube_batch_format_selector(&args.format_id)
        .ok_or_else(|| AppError::Message(format!("不支持的批量档位: {}", args.format_id)))?;
    let settings = state
        .settings
        .lock()
        .map_err(|_| AppError::Message("settings lock poisoned".into()))?
        .clone();
    naming::validate_output_template(&settings.filename_template).map_err(AppError::Message)?;
    // YouTube never reads or materializes Bilibili cookies.
    let batch_id = crate::download::new_batch_id();
    let mut result = models::YoutubeBatchEnqueueResult {
        enqueued: 0,
        skipped_existing: 0,
        skipped_active: 0,
        failed: Vec::new(),
    };
    for item in &args.items {
        if !platform::is_youtube_video_id(&item.video_id) {
            result.failed.push(models::YoutubeBatchEnqueueFailed {
                video_id: item.video_id.clone(),
                error: "无效的视频 ID".into(),
            });
            continue;
        }
        if missing_uploader_for_template(&effective_youtube_batch_uploader(&args, item), &settings)
        {
            result.failed.push(models::YoutubeBatchEnqueueFailed {
                video_id: item.video_id.clone(),
                error: MISSING_UPLOADER_TEMPLATE_ERROR.into(),
            });
            continue;
        }
        let mut job = youtube_batch_item_to_job(
            &args,
            item,
            &audio_format,
            &settings.filename_template,
            &selector,
        );
        job.batch_id = Some(batch_id.clone());
        // Same mapping as the Bilibili loop: the failure text renders
        // verbatim in the failure details.
        match state.downloads.enqueue_classified(&mut job, false) {
            Ok(kind) => record_youtube_batch_outcome(&mut result, kind),
            Err(e) => result.failed.push(models::YoutubeBatchEnqueueFailed {
                video_id: item.video_id.clone(),
                error: e.user_message(),
            }),
        }
    }
    tracing::info!(
        target: "core",
        "youtube: 批量入队 成功 {} / 已存在 {} / 队列重复 {} / 失败 {}",
        result.enqueued,
        result.skipped_existing,
        result.skipped_active,
        result.failed.len()
    );
    Ok(result)
}

#[tauri::command]
pub fn list_jobs(state: State<'_, AppState>) -> AppResult<Vec<DownloadJob>> {
    state.downloads.list()
}

#[tauri::command]
pub async fn cancel_job(state: State<'_, AppState>, id: String) -> AppResult<DownloadJob> {
    tracing::info!(target: "core", "download: 取消 {id}");
    state
        .downloads
        .cancel(&id)
        .await
        .inspect_err(|e| warn_cmd(&format!("download: 取消失败 {id}"), e))
}

fn parse_platform_scope(value: Option<String>) -> AppResult<Option<&'static str>> {
    match value.as_deref().map(str::trim).filter(|v| !v.is_empty()) {
        None => Ok(None),
        Some(raw) => platform::Platform::parse(raw)
            .map(|p| Some(p.as_str()))
            .ok_or_else(|| AppError::Message(format!("不支持的平台: {raw}"))),
    }
}

#[tauri::command]
pub async fn cancel_all_jobs(
    state: State<'_, AppState>,
    platform: Option<String>,
) -> AppResult<CancelAllResult> {
    cancel_all_jobs_impl(&state, platform).await
}

async fn cancel_all_jobs_impl(
    state: &AppState,
    platform: Option<String>,
) -> AppResult<CancelAllResult> {
    let platform = parse_platform_scope(platform)?;
    let result = state
        .downloads
        .cancel_all_for(platform)
        .await
        .inspect_err(|e| warn_cmd("download: 取消全部失败", e))?;
    tracing::info!(target: "core", "download: 取消全部（{} 个）", result.cancelled);
    Ok(result)
}

/// Accepted `status` scopes for `clear_finished_jobs`: empty/None clears
/// both done and failed rows; "done" or "failed" narrows to one of them.
fn parse_finished_status(value: Option<String>) -> AppResult<Option<JobStatus>> {
    match value.as_deref().map(str::trim).filter(|v| !v.is_empty()) {
        None => Ok(None),
        Some("done") => Ok(Some(JobStatus::Done)),
        Some("failed") => Ok(Some(JobStatus::Failed)),
        Some(raw) => Err(AppError::Message(format!("不支持的历史状态: {raw}"))),
    }
}

#[tauri::command]
pub fn clear_finished_jobs(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    platform: Option<String>,
    status: Option<String>,
) -> AppResult<ClearFinishedResult> {
    ensure_main_window_label(window.label())?;
    clear_finished_jobs_from_args(&state, platform, status)
}

/// Argument parsing for [`clear_finished_jobs`]: platform and status scopes
/// arrive as raw optional strings from IPC and must both be validated before
/// the delete runs.
fn clear_finished_jobs_from_args(
    state: &AppState,
    platform: Option<String>,
    status: Option<String>,
) -> AppResult<ClearFinishedResult> {
    let platform = parse_platform_scope(platform)?;
    let status = parse_finished_status(status)?;
    clear_finished_jobs_for_impl(state, platform, status)
}

/// [`clear_finished_jobs`] body, split out so tests can drive the clear path
/// without a Tauri `State`.
#[cfg(test)]
fn clear_finished_jobs_impl(state: &AppState) -> AppResult<ClearFinishedResult> {
    clear_finished_jobs_for_impl(state, None, None)
}

fn clear_finished_jobs_for_impl(
    state: &AppState,
    platform: Option<&str>,
    status: Option<JobStatus>,
) -> AppResult<ClearFinishedResult> {
    let result = state
        .downloads
        .clear_finished_for(platform, status)
        .inspect_err(|e| warn_cmd("history: 清空失败", e))?;
    // The rows are gone: their output directories must stop being openable
    // roots. Drop the cache so the next `open_path` recomputes from the
    // surviving history (same invalidate-on-write as `save_settings`).
    state.openable_roots_cache.invalidate();
    tracing::info!(target: "core", "history: 清空记录（{} 条）", result.cleared);
    Ok(result)
}

#[tauri::command]
pub fn retry_job(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    id: String,
) -> AppResult<DownloadJob> {
    ensure_main_window_label(window.label())?;
    retry_job_impl(&state, &id)
}

/// [`retry_job`] body, split out so tests can drive the restart path without
/// a Tauri `State`.
fn retry_job_impl(state: &AppState, id: &str) -> AppResult<DownloadJob> {
    tracing::info!(target: "core", "download: 重试 {id}");
    // Same cookie remedy as enqueue, but Bilibili-only: a cookies.txt rewrite
    // failure must never block YouTube retries.
    if state.downloads.job_platform(id)?.as_deref() == Some("bilibili") {
        let _ = rematerialize_cookies(state)?;
    }
    state
        .downloads
        .retry(id)
        .inspect_err(|e| warn_cmd(&format!("download: 重试失败 {id}"), e))
}

#[tauri::command]
pub async fn pause_job(state: State<'_, AppState>, id: String) -> AppResult<DownloadJob> {
    tracing::info!(target: "core", "download: 暂停 {id}");
    state
        .downloads
        .pause(&id)
        .await
        .inspect_err(|e| warn_cmd(&format!("download: 暂停失败 {id}"), e))
}

#[tauri::command]
pub async fn resume_job(state: State<'_, AppState>, id: String) -> AppResult<DownloadJob> {
    resume_job_impl(&state, &id).await
}

/// [`resume_job`] body, split out so tests can drive the restart path without
/// a Tauri `State`.
async fn resume_job_impl(state: &AppState, id: &str) -> AppResult<DownloadJob> {
    tracing::info!(target: "core", "download: 继续 {id}");
    // Same cookie remedy as enqueue, but Bilibili-only: a cookies.txt rewrite
    // failure must never block YouTube resumes.
    if state.downloads.job_platform(id)?.as_deref() == Some("bilibili") {
        let _ = rematerialize_cookies(state)?;
    }
    state
        .downloads
        .resume(id)
        .await
        .inspect_err(|e| warn_cmd(&format!("download: 继续失败 {id}"), e))
}

#[tauri::command]
pub async fn pause_all_jobs(
    state: State<'_, AppState>,
    platform: Option<String>,
) -> AppResult<PauseAllResult> {
    pause_all_jobs_impl(&state, platform).await
}

async fn pause_all_jobs_impl(
    state: &AppState,
    platform: Option<String>,
) -> AppResult<PauseAllResult> {
    let platform = parse_platform_scope(platform)?;
    let result = state
        .downloads
        .pause_all_for(platform)
        .await
        .inspect_err(|e| warn_cmd("download: 暂停全部失败", e))?;
    tracing::info!(target: "core", "download: 暂停全部（{} 个）", result.paused);
    Ok(result)
}

#[tauri::command]
pub async fn resume_all_jobs(
    state: State<'_, AppState>,
    platform: Option<String>,
) -> AppResult<ResumeAllResult> {
    let platform = parse_platform_scope(platform)?;
    resume_all_jobs_for_impl(&state, platform).await
}

/// [`resume_all_jobs`] body, split out so tests can drive the restart path
/// without a Tauri `State`.
#[cfg(test)]
async fn resume_all_jobs_impl(state: &AppState) -> AppResult<ResumeAllResult> {
    resume_all_jobs_for_impl(state, None).await
}

async fn resume_all_jobs_for_impl(
    state: &AppState,
    platform: Option<&str>,
) -> AppResult<ResumeAllResult> {
    let paused: Vec<DownloadJob> = state
        .downloads
        .list()?
        .into_iter()
        .filter(|j| j.status == JobStatus::Paused && platform.is_none_or(|p| j.platform == p))
        .collect();
    let bilibili = platform::Platform::Bilibili.as_str();
    let has_bilibili = paused.iter().any(|j| j.platform == bilibili);
    if has_bilibili && let Err(err) = rematerialize_cookies(state) {
        // A Bilibili cookie failure must not block paused YouTube jobs: resume
        // the non-Bilibili rows and report the Bilibili error alongside them.
        let others: Vec<&DownloadJob> = paused.iter().filter(|j| j.platform != bilibili).collect();
        if others.is_empty() {
            return Err(err);
        }
        let mut resumed = 0u32;
        let mut errors = vec![format!("bilibili: {err}")];
        for job in others {
            match state.downloads.resume(&job.id).await {
                Ok(updated) if updated.status == JobStatus::Pending => resumed += 1,
                Ok(_) => {}
                Err(e) => errors.push(format!("{}: {e}", job.id)),
            }
        }
        tracing::info!(target: "core", "download: 继续全部（{} 个，B 站 Cookie 失败）", resumed);
        return Ok(ResumeAllResult { resumed, errors });
    }
    let result = state
        .downloads
        .resume_all_for(platform)
        .await
        .inspect_err(|e| warn_cmd("download: 继续全部失败", e))?;
    tracing::info!(target: "core", "download: 继续全部（{} 个）", result.resumed);
    Ok(result)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeleteJobArgs {
    pub id: String,
    /// When true, also remove the downloaded file on disk (if any).
    #[serde(default)]
    pub delete_file: bool,
}

/// One stashed graveyard row: its id, the undo target, the exact-bytes
/// output record the job model cannot carry, and when it was deleted.
type GraveyardEntry = (String, DownloadJob, Option<Vec<u8>>, std::time::Instant);

/// Rows this session deleted record-only, kept so the delete toast's undo
/// action can put them back. In-memory on purpose: an app restart
/// legitimately ends every undo window, and a TTL + cap keep a delete
/// storm bounded. `take` is the only way out — the frontend hands back an
/// id and the backend restores what it remembers deleting, never a row
/// the frontend supplies. Each entry also carries the row's exact-bytes
/// output record: the `DownloadJob` model holds only the display string,
/// which melts non-UTF-8 names, and without the snapshot a restored row
/// could neither open nor delete its own file.
pub(crate) struct RecentDeletedJobs {
    entries: std::sync::Mutex<Vec<GraveyardEntry>>,
}

impl RecentDeletedJobs {
    // Mirrored by HISTORY_UNDO_CAP in src/lib/historyUndo.ts (pinned by
    // historyUndo.test.ts): the history page only offers undo for bulk
    // deletes up to this many rows.
    const CAP: usize = 100;
    const TTL: std::time::Duration = std::time::Duration::from_secs(60);

    fn new() -> Self {
        Self {
            entries: std::sync::Mutex::new(Vec::new()),
        }
    }

    /// A record-only delete of a terminal row is undoable: with the file
    /// already gone there is nothing to restore, and an active row would
    /// come back as a phantom (its work dir is unrecoverable).
    fn undoable_row(job: DownloadJob, delete_file: bool) -> Option<DownloadJob> {
        if delete_file {
            return None;
        }
        matches!(job.status, JobStatus::Done | JobStatus::Failed).then_some(job)
    }

    fn record(
        &self,
        job: DownloadJob,
        output_path_exact: Option<Vec<u8>>,
        now: std::time::Instant,
    ) {
        let mut entries = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        entries.retain(|(_, _, _, at)| now.duration_since(*at) < Self::TTL);
        entries.push((job.id.clone(), job, output_path_exact, now));
        if entries.len() > Self::CAP {
            let excess = entries.len() - Self::CAP;
            entries.drain(0..excess);
        }
    }

    /// The stashed row and its exact-bytes output record for `id`, consumed.
    fn take(&self, id: &str, now: std::time::Instant) -> Option<(DownloadJob, Option<Vec<u8>>)> {
        let mut entries = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let pos = entries.iter().position(|(entry_id, _, _, at)| {
            entry_id == id && now.duration_since(*at) < Self::TTL
        })?;
        let (_, job, output_path_exact, _) = entries.remove(pos);
        Some((job, output_path_exact))
    }
}

#[tauri::command]
pub async fn delete_job(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    args: DeleteJobArgs,
) -> AppResult<()> {
    ensure_main_window_label(window.label())?;
    delete_job_impl(&state, &args.id, args.delete_file).await
}

/// [`delete_job`] body, split out so tests can drive the delete path without
/// a Tauri `State`.
async fn delete_job_impl(state: &AppState, id: &str, delete_file: bool) -> AppResult<()> {
    tracing::info!(target: "core", "download: 删除 {}（含文件={}）", id, delete_file);
    // Only terminal record-only rows are undoable (see undoable_row); read
    // the row before the delete consumes it. Single-row lookup keeps bulk
    // deletes from re-reading the whole jobs table per row.
    let undo_row = state
        .downloads
        .find(id)
        .ok()
        .flatten()
        .and_then(|job| RecentDeletedJobs::undoable_row(job, delete_file));
    // Snapshot the exact-bytes record before the delete removes the row:
    // the job model carries only the display string, so this is the undo's
    // only way to give a non-UTF-8 output back its real path.
    let undo_exact = undo_row
        .as_ref()
        .and_then(|job| state.downloads.recorded_exact_path_for(&job.id));
    state
        .downloads
        .delete(id, delete_file)
        .await
        .inspect_err(|e| warn_cmd(&format!("download: 删除失败 {id}"), e))?;
    if let Some(job) = undo_row {
        state
            .recent_deleted_jobs
            .record(job, undo_exact, std::time::Instant::now());
    }
    // The row is gone: its output directory must stop being an openable root.
    // Drop the cache so the next `open_path` recomputes from the surviving
    // history (same invalidate-on-write as `save_settings`).
    state.openable_roots_cache.invalidate();
    Ok(())
}

/// Backfill the Bilibili offline package for an already-downloaded video:
/// v0.5.0 rows carry no manifest, and a logged-out download skipped the
/// subtitles — the button re-runs generation next to the existing file.
#[tauri::command]
pub async fn backfill_offline_package(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    id: String,
) -> AppResult<DownloadJob> {
    ensure_main_window_label(window.label())?;
    backfill_offline_package_impl(&state, &id).await
}

/// [`backfill_offline_package`] body, split out so tests can drive it
/// without a Tauri `State`.
async fn backfill_offline_package_impl(state: &AppState, id: &str) -> AppResult<DownloadJob> {
    backfill_offline_package_at(state, id, crate::offline_package::PackageRequest::API_BASE).await
}

/// The API origin is a parameter so tests can point generation at a local
/// server.
async fn backfill_offline_package_at(
    state: &AppState,
    id: &str,
    api_base: &str,
) -> AppResult<DownloadJob> {
    let job = state
        .downloads
        .find(id)?
        .ok_or_else(|| AppError::Message(crate::db::MISSING_JOB_MESSAGE.to_string()))?;
    if job.platform != "bilibili" {
        return Err(AppError::Message("只有 B 站视频支持离线包".into()));
    }
    if job.audio_format.is_some() {
        return Err(AppError::Message("纯音频任务不生成离线包".into()));
    }
    if job.status != JobStatus::Done {
        return Err(AppError::Message("只有已完成的下载可以补全离线包".into()));
    }
    let Some(output) = job.output_path.as_deref() else {
        return Err(AppError::Message("该任务没有输出文件".into()));
    };
    // Resolve the row's exact-bytes record: the display string is melted for
    // non-UTF-8 names on Unix and would fail the is_file probe below.
    let output_path = state
        .downloads
        .recorded_exact_path(output)
        .ok()
        .flatten()
        .unwrap_or_else(|| PathBuf::from(output));
    if !output_path.is_file() {
        return Err(AppError::Message(
            "输出文件不存在，无法补全离线包（文件可能已被移动或删除）".into(),
        ));
    }
    let dir = output_path
        .parent()
        .ok_or_else(|| AppError::Message("无法确定输出目录".into()))?
        .to_path_buf();
    let stem = output_path
        .file_stem()
        .map(|stem| stem.to_string_lossy().to_string())
        .filter(|stem| !stem.is_empty())
        .ok_or_else(|| AppError::Message("无法确定输出文件名".into()))?;
    let cookie_header = state
        .auth
        .usable_cookies()
        .ok()
        .flatten()
        .map(|cookies| cookies::cookie_header_for_bilibili(&cookies))
        .filter(|header| !header.is_empty());
    let request = crate::offline_package::PackageRequest {
        api_base: api_base.to_string(),
        dir: dir.clone(),
        stem,
        bvid: job.video_id.clone(),
        page_index: job.page_index,
        title: job.title.clone(),
        uploader: job.uploader.clone(),
        duration_secs: job.duration_secs,
        webpage_url: job.url.clone(),
        thumbnail_url: job.thumbnail_url.clone(),
        cookie_header,
    };
    tracing::info!(target: "core", "下载: 补全离线包 {id}");
    let package = crate::offline_package::generate(&state.http_client, &request).await;
    // Generation awaited the network: the row or the video file may be gone
    // by now. Refuse to persist a package for a row that changed, and best-
    // effort remove the sidecars this backfill just wrote beside the video.
    let still_done = state
        .downloads
        .find(id)?
        .is_some_and(|row| row.status == JobStatus::Done);
    if !still_done || !output_path.is_file() {
        remove_backfilled_files(&dir, &package);
        return Err(AppError::Message(
            "任务或输出文件已变化，已放弃写入离线包".into(),
        ));
    }
    state.downloads.set_offline_package(id, &Some(package))
}

/// Best-effort removal of the sidecars a refused backfill just wrote. Files
/// that pre-existed carry the 「已存在，未覆盖」 message and stay.
fn remove_backfilled_files(dir: &Path, package: &crate::models::OfflinePackage) {
    for artifact in &package.artifacts {
        if artifact.message.as_deref() == Some("已存在，未覆盖") {
            continue;
        }
        for file in &artifact.files {
            if crate::download::is_bare_file_name(file) {
                let _ = std::fs::remove_file(dir.join(file));
            }
        }
    }
}

#[tauri::command]
pub async fn restore_deleted_job(
    window: tauri::WebviewWindow,
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    id: String,
) -> AppResult<DownloadJob> {
    ensure_main_window_label(window.label())?;
    let job = restore_deleted_job_impl(&state, &id).await?;
    // Surfaces other than the undoing one reload on this event — the queue
    // page's undo must reach an open history page and vice versa.
    let _ = app.emit("download://restored", &id);
    Ok(job)
}

/// [`restore_deleted_job`] body, split out so tests can drive the restore
/// path without a Tauri `State`.
async fn restore_deleted_job_impl(state: &AppState, id: &str) -> AppResult<DownloadJob> {
    let (job, output_path_exact) = state
        .recent_deleted_jobs
        .take(id, std::time::Instant::now())
        .ok_or_else(|| AppError::Message("撤销窗口已过期，或该记录不是本次会话删除的".into()))?;
    tracing::info!(target: "core", "download: 撤销删除 {}", id);
    if let Err(e) = state
        .downloads
        .restore(job.clone(), output_path_exact.as_deref())
        .await
    {
        // A failed re-insert must not burn the undo window: put the row
        // back so the user can retry.
        state
            .recent_deleted_jobs
            .record(job, output_path_exact, std::time::Instant::now());
        return Err(AppError::Message(format!("恢复失败：{e}")));
    }
    Ok(job)
}

#[tauri::command]
pub fn get_settings(state: State<'_, AppState>) -> AppResult<AppSettings> {
    let settings = state
        .settings
        .lock()
        .map_err(|_| AppError::Message("settings lock poisoned".into()))?
        .clone();
    Ok(settings)
}

/// Startup notice about the save directory: set when the configured one was
/// unusable and this session's downloads were redirected to the fallback.
/// `None` when nothing needs saying. Shown once by the UI at startup.
#[tauri::command]
pub fn get_save_dir_notice(state: State<'_, AppState>) -> Option<String> {
    // Gated on the session override still being active: once the user
    // changes the save dir, downloads go to the configured path and a
    // persistent hint claiming the app-data fallback would lie for the
    // rest of the session.
    let override_active = state.downloads.save_dir_override_active().unwrap_or(false);
    save_dir_notice_for(state.save_dir_notice.clone(), override_active)
}

/// Derivation of the save-dir hint: the startup notice is only shown while
/// the session fallback it describes is still in effect.
fn save_dir_notice_for(notice: Option<String>, override_active: bool) -> Option<String> {
    if !override_active {
        return None;
    }
    notice
}

/// Startup notice about login cookies: set when `cookies.txt` could not be
/// materialized at launch while the cookie store still holds a login. `None`
/// when nothing needs saying. Shown once by the UI at startup.
#[tauri::command]
pub fn get_cookie_notice(state: State<'_, AppState>) -> Option<String> {
    state.cookie_notice.clone()
}

#[tauri::command]
pub fn get_db_notice(state: State<'_, AppState>) -> Option<String> {
    state.db_notice.clone()
}

#[tauri::command]
pub fn save_settings(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    settings: AppSettings,
) -> AppResult<()> {
    ensure_main_window_label(window.label())?;
    save_settings_impl(&state, settings)
}

/// [`save_settings`] body, split out so tests can drive the auto-update
/// switch's immediate effects without a Tauri `State`.
fn save_settings_impl(state: &AppState, settings: AppSettings) -> AppResult<()> {
    naming::validate_output_template(&settings.filename_template)
        .map_err(AppError::Message)
        .inspect_err(|e| warn_cmd("settings: 保存失败", e))?;
    let old = state
        .settings
        .lock()
        .map_err(|_| AppError::Message("settings lock poisoned".into()))?
        .clone();
    // IPC input is untrusted (Tauri threat model): sanitize against the
    // stored settings before anything is persisted or propagated.
    let settings = settings_store::sanitize_settings(&old, settings)
        .map_err(AppError::Message)
        .inspect_err(|e| warn_cmd("settings: 保存失败", e))?;
    let mut changed = Vec::new();
    if old.save_dir != settings.save_dir {
        changed.push("save_dir");
    }
    if old.concurrency != settings.concurrency {
        changed.push("concurrency");
    }
    if old.filename_template != settings.filename_template {
        changed.push("filename_template");
    }
    if old.skip_existing != settings.skip_existing {
        changed.push("skip_existing");
    }
    if old.auto_update_enabled != settings.auto_update_enabled {
        changed.push("auto_update_enabled");
    }
    if old.offline_package_enabled != settings.offline_package_enabled {
        changed.push("offline_package_enabled");
    }
    let auto_update_enabled = settings.auto_update_enabled;
    let auto_update_changed = old.auto_update_enabled != auto_update_enabled;
    settings_store::save_settings(&state.app_dir, &settings)
        .inspect_err(|e| warn_cmd("settings: 保存失败", e))?;
    // B22: one shared copy — update_settings writes the same storage
    // AppState.settings exposes, so the IPC surface and the download
    // pipeline flip atomically; a failure here leaves both consistent on
    // the old values instead of split-braining them.
    state
        .downloads
        .update_settings(settings)
        .inspect_err(|e| warn_cmd("settings: 保存失败", e))?;
    // The save folder may have moved: drop the cached openable roots so the
    // next open_path recomputes them from the new settings plus the history.
    state.openable_roots_cache.invalidate();
    // The switch is the sole trigger for background download state changes:
    // on with an update already known starts downloading immediately; off
    // discards whatever was downloaded or in flight (更新状态机 §2.4).
    if auto_update_changed {
        if auto_update_enabled {
            let _ = state.updater.start_download();
        } else {
            state.updater.apply_auto_disabled();
        }
    }
    // A no-op save logs nothing: "nothing happened" fails the record criteria.
    if !changed.is_empty() {
        tracing::info!(target: "core", "settings: 保存 {}", changed.join("、"));
    }
    Ok(())
}

#[tauri::command]
pub fn get_auth_status(state: State<'_, AppState>) -> AuthStatus {
    state.auth.auth_status()
}

#[tauri::command]
pub fn import_cookies_path(
    window: tauri::WebviewWindow,
    app: AppHandle,
    state: State<'_, AppState>,
    path: String,
) -> AppResult<AuthStatus> {
    ensure_main_window_label(window.label())?;
    validate_cookies_import_path(&path)
        .map_err(AppError::Message)
        .inspect_err(|e| warn_cmd("auth: 导入 Cookie 失败", e))?;
    let status = state
        .auth
        .import_cookies_file(Path::new(&path))
        .inspect_err(|e| warn_cmd("auth: 导入 Cookie 失败", e))?;
    let _ = rematerialize_cookies(&state)?;
    let _ = app.emit("auth://status", status.clone());
    tracing::info!(target: "core", "auth: 导入 Cookie（文件）");
    Ok(status)
}

#[tauri::command]
pub fn clear_auth(
    window: tauri::WebviewWindow,
    app: AppHandle,
    state: State<'_, AppState>,
) -> AppResult<()> {
    ensure_main_window_label(window.label())?;
    tracing::info!(target: "core", "auth: 退出登录");
    state.auth.clear_auth()?;
    // Also drop the login WebView session: an open window would otherwise let the
    // cookie poll re-capture its lingering SESSDATA and flip back to logged in.
    if let Some(win) = app.get_webview_window(BILIBILI_LOGIN_LABEL) {
        let _ = win.clear_all_browsing_data();
        let _ = win.close();
    }
    let status = state.auth.auth_status();
    let _ = app.emit("auth://status", status);
    Ok(())
}

fn collect_bilibili_cookies(win: &tauri::WebviewWindow) -> Vec<Cookie> {
    let mut collected = Vec::new();

    if let Ok(cookies) = win.cookies() {
        collected.extend(cookies.iter().map(tauri_cookie_to_app));
    }

    for raw in [
        "https://www.bilibili.com/",
        "https://bilibili.com/",
        "https://m.bilibili.com/",
        "https://passport.bilibili.com/",
        "https://api.bilibili.com/",
        "https://member.bilibili.com/",
    ] {
        if let Ok(url) = Url::parse(raw)
            && let Ok(cookies) = win.cookies_for_url(url)
        {
            collected.extend(cookies.iter().map(tauri_cookie_to_app));
        }
    }

    // Prefer the last SESSDATA seen (usually the freshest after login redirect).
    let mut by_key: std::collections::HashMap<(String, String), Cookie> =
        std::collections::HashMap::new();
    for cookie in collected {
        by_key.insert((cookie.domain.clone(), cookie.name.clone()), cookie);
    }
    cookies::normalize_bilibili_cookies(&by_key.into_values().collect::<Vec<_>>())
}

fn try_persist_webview_cookies(app: &AppHandle, win: &tauri::WebviewWindow) -> Option<AuthStatus> {
    let converted = collect_bilibili_cookies(win);
    if !cookies::has_bilibili_sessdata(&converted) {
        return None;
    }
    let state = app.try_state::<AppState>()?;
    match state.auth.save_cookies_from_webview(converted) {
        Ok(status) => {
            // Best-effort here (unlike resume/retry, which raise): the login is
            // already stored, so a cookies.txt write failure must not flip the
            // result — but it is logged, not swallowed (same message family as
            // the startup path in build_app_state).
            if let Err(e) = state.auth.materialize_cookies_file() {
                tracing::warn!(target: "core", "app: Cookie 文件准备失败: {e}");
            }
            Some(status)
        }
        Err(_) => None,
    }
}

/// Clear the shared WebView browsing data and wait until no Bilibili SESSDATA
/// remains, so a previous session cannot auto-login. `clear_all_browsing_data`
/// is async on every platform with no completion signal, so poll the cookie
/// store and retry the clear until it actually takes effect. Best-effort: if it
/// never completes, navigate anyway after a bounded number of attempts.
async fn clear_webview_session(win: &tauri::WebviewWindow) {
    const MAX_ATTEMPTS: usize = 6;
    for attempt in 0..MAX_ATTEMPTS {
        if let Err(e) = win.clear_all_browsing_data() {
            tracing::warn!(target: "core", "auth: 清理浏览数据失败: {e}");
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
        if !cookies::has_bilibili_sessdata(&collect_bilibili_cookies(win)) {
            return;
        }
        tracing::debug!(
            target: "core",
            "auth: 清理后 SESSDATA 仍存在（第 {} 次尝试）",
            attempt + 1
        );
    }
    tracing::warn!(target: "core", "auth: 放弃等待浏览数据清理，继续导航");
}

/// How the login poll ended: a captured status, or the user closing the
/// login window before anything was captured.
enum PollOutcome {
    Status(AuthStatus),
    Cancelled,
}

/// A voluntary close is the user's own choice: it reaches the frontend as
/// the structured cancelled kind (B20), which stays silent instead of
/// toasting — distinct from the timeout, which still surfaces.
fn login_outcome(outcome: PollOutcome) -> AppResult<AuthStatus> {
    match outcome {
        PollOutcome::Status(status) => Ok(status),
        PollOutcome::Cancelled => Err(crate::error::AppError::with_kind(
            crate::error::ErrorKind::Cancelled,
            "登录已取消",
        )),
    }
}

/// Open an embedded Bilibili login WebView, poll for SESSDATA, and return auth status.
///
/// Waits until cookies are captured, the login window is closed, or a timeout elapses.
/// Cookie scraping via WebView APIs is best-effort on some platforms; if status stays
/// logged out, use Settings → Advanced → import Netscape `cookies.txt`.
#[tauri::command]
pub async fn start_bilibili_login(
    app: AppHandle,
    state: State<'_, AppState>,
) -> AppResult<AuthStatus> {
    tracing::info!(target: "core", "auth: 登录开始");
    if let Some(existing) = app.get_webview_window(BILIBILI_LOGIN_LABEL) {
        let _ = existing.set_focus();
        if let Some(status) = try_persist_webview_cookies(&app, &existing) {
            let _ = existing.close();
            let _ = app.emit("auth://status", status.clone());
            tracing::info!(target: "core", "auth: 登录成功");
            return Ok(status);
        }
    } else {
        let login_url = Url::parse(BILIBILI_LOGIN_URL)
            .map_err(|e| AppError::Message(format!("invalid login url: {e}")))?;
        let blank = Url::parse("about:blank")
            .map_err(|e| AppError::Message(format!("invalid blank url: {e}")))?;

        let win =
            WebviewWindowBuilder::new(&app, BILIBILI_LOGIN_LABEL, WebviewUrl::External(blank))
                .title("登录 B 站 — 影取")
                .inner_size(980.0, 720.0)
                // The login page is the one place the app's own cookie handling does
                // not reach: a WebView keeps session cookies in the platform's
                // browsing-data store, and `clear_auth` cannot clean it once this
                // window is gone — which it always is, because a successful login
                // closes it. So "退出登录" removed cookies.txt and left the SESSDATA
                // on disk. Incognito keeps that store in memory, which also covers a
                // crash: there is nothing written to leave behind.
                .incognito(true)
                // The default WebView UA (bare AppleWebKit/WebKitGTK string) is classified by
                // Bilibili's login risk control as an outdated browser.
                .user_agent(bilibili_view::USER_AGENT)
                .build()
                .map_err(|e| AppError::Message(format!("无法打开登录窗口: {e}")))?;

        // The theme switch only reached windows open at the time; theme this
        // new window as well. This command is async (off the main thread), so
        // the AppKit work is dispatched to the main thread.
        let pinned = state
            .window_theme
            .lock()
            .map(|guard| *guard)
            .unwrap_or(WindowTheme::System);
        let themed = win.clone();
        let _ = win.run_on_main_thread(move || {
            if let Err(e) = apply_window_theme(&themed, pinned) {
                tracing::warn!(target: "core", "auth: 登录窗口主题同步失败: {e}");
            }
        });

        // The WebView cookie store survives across windows, so a previous session
        // would auto-complete login the moment the page opens. Clear browsing data
        // and verify it took effect before navigating, so every login starts from
        // the QR / password step.
        clear_webview_session(&win).await;
        win.navigate(login_url)
            .map_err(|e| AppError::Message(format!("无法打开登录页: {e}")))?;
    }

    let app_handle = app.clone();
    let (tx, rx) = tokio::sync::oneshot::channel::<PollOutcome>();
    let tx = std::sync::Arc::new(std::sync::Mutex::new(Some(tx)));
    let tx_poll = std::sync::Arc::clone(&tx);

    tauri::async_runtime::spawn(async move {
        for _ in 0..150 {
            tokio::time::sleep(Duration::from_millis(1200)).await;

            let Some(win) = app_handle.get_webview_window(BILIBILI_LOGIN_LABEL) else {
                // Window closed before we captured cookies: the user said
                // "not now". Distinct from the timeout so the frontend can
                // stay silent instead of nagging about a choice it made.
                // Accepted narrow race: a login completing inside the 1.2s
                // poll gap followed by an immediate close reads as
                // cancelled (incognito cookies die with the window) and
                // stays silent.
                tracing::info!(target: "core", "auth: 登录窗口被用户关闭");
                if let Some(tx) = tx_poll.lock().ok().and_then(|mut g| g.take()) {
                    let _ = tx.send(PollOutcome::Cancelled);
                }
                return;
            };

            if let Some(status) = try_persist_webview_cookies(&app_handle, &win) {
                let _ = win.close();
                let _ = app_handle.emit("auth://status", status.clone());
                if let Some(tx) = tx_poll.lock().ok().and_then(|mut g| g.take()) {
                    let _ = tx.send(PollOutcome::Status(status));
                }
                return;
            }
        }

        if let Some(tx) = tx_poll.lock().ok().and_then(|mut g| g.take()) {
            let status = app_handle
                .try_state::<AppState>()
                .map(|s| s.auth.auth_status())
                .unwrap_or(AuthStatus::LoggedOut);
            let _ = tx.send(PollOutcome::Status(status));
        }
    });

    let outcome = match rx.await {
        Ok(outcome) => outcome,
        Err(_) => PollOutcome::Status(state.auth.auth_status()),
    };
    let status = login_outcome(outcome)?;
    match &status {
        AuthStatus::LoggedIn => tracing::info!(target: "core", "auth: 登录成功"),
        _ => tracing::info!(target: "core", "auth: 登录超时"),
    }
    Ok(status)
}

#[tauri::command]
pub fn preview_name(
    template: String,
    title: String,
    id: String,
    uploader: String,
    ext: String,
    index: u32,
) -> String {
    naming::preview_filename(&template, &title, &id, &uploader, &ext, index)
}

/// Extensions that make a *directory* something the OS launches rather than
/// reveals. A `.app` bundle opens as an application, not as a folder; the rest
/// are the same idea elsewhere in LaunchServices.
const LAUNCHABLE_DIR_EXTS: &[&str] = &[
    "app",
    "bundle",
    "framework",
    "kext",
    "xpc",
    "plugin",
    "prefPane",
    "appex",
    "qlgenerator",
    "mdimporter",
    "saver",
    "workflow",
    "action",
];

fn has_ext_from(path: &Path, known: &[&str]) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| known.iter().any(|k| k.eq_ignore_ascii_case(ext)))
}

fn is_app_output(path: &Path) -> bool {
    has_ext_from(path, naming::OUTPUT_EXTS) || has_ext_from(path, naming::AUDIO_OUTPUT_EXTS)
}

/// Resolve `raw` and require it to be something the app itself produced, under
/// a directory the app itself writes to.
///
/// Handing a path to the system's default handler is the same call as "run it"
/// for a `.app`, a shell script or a `.desktop` entry, and a scheme-bearing
/// string (`https:`, `ms-msdt:`) reaches a protocol handler instead. The
/// plugin's own scope does not help here: it validates the plugin's `open-path`
/// *command*, while the free `open_path` used below goes straight to the opener.
fn ensure_openable(raw: &Path, roots: &[PathBuf]) -> AppResult<PathBuf> {
    let refused = || AppError::Message("无法打开：只允许打开应用保存的下载与日志".into());
    let resolved = raw.canonicalize().map_err(|_| refused())?;
    if !roots.iter().any(|root| resolved.starts_with(root)) {
        return Err(refused());
    }
    let openable = if resolved.is_dir() {
        !has_ext_from(&resolved, LAUNCHABLE_DIR_EXTS)
    } else {
        is_app_output(&resolved)
    };
    if !openable {
        return Err(refused());
    }
    Ok(resolved)
}

/// Cached `openable_roots`. Computing the roots canonicalizes every history
/// output's parent — O(history) disk probes — which is far too heavy to redo
/// on every `open_path` (it froze the window on large histories). Recomputed
/// on first use and invalidated on writes that move the roots: a settings
/// save (the save folder is the root that moves, and a save-folder change
/// re-reads the whole history anyway) and a history delete (the deleted row's
/// output directory must drop out of the openable set).
#[derive(Default)]
pub struct OpenableRootsCache {
    roots: std::sync::Mutex<Option<Vec<PathBuf>>>,
}

impl OpenableRootsCache {
    /// Cached roots, or run `compute` once and remember the result.
    pub fn get_or_compute(&self, compute: impl FnOnce() -> Vec<PathBuf>) -> Vec<PathBuf> {
        let mut slot = match self.roots.lock() {
            Ok(guard) => guard,
            // Poisoned by a panic mid-update: the value is a pure cache, so
            // recompute instead of failing the open.
            Err(poisoned) => poisoned.into_inner(),
        };
        if let Some(roots) = slot.as_ref() {
            return roots.clone();
        }
        let roots = compute();
        *slot = Some(roots.clone());
        roots
    }

    /// Drop the cache so the next open recomputes (a settings save may have
    /// moved the save folder out of the old root set, or a history delete may
    /// have removed the row that made a directory openable).
    pub fn invalidate(&self) {
        let mut slot = match self.roots.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        *slot = None;
    }
}

/// Validate `path` against the cached roots, recomputing them once on a
/// refusal. The cache can predate a finished download: an `open_path` during
/// the download caches roots that do not include the old save folder, and the
/// completed row — the thing that makes that folder a root — is written only
/// at delivery. Without the retry the freshly delivered file stays
/// unopenable until a restart or a settings save.
fn validate_openable(
    path: &Path,
    cache: &OpenableRootsCache,
    compute: impl Fn() -> Vec<PathBuf>,
) -> AppResult<()> {
    let roots = cache.get_or_compute(&compute);
    if ensure_openable(path, &roots).is_ok() {
        return Ok(());
    }
    cache.invalidate();
    ensure_openable(path, &cache.get_or_compute(&compute)).map(|_| ())
}

/// The directories the app writes into: the log folder, the current save
/// folder, and wherever earlier downloads landed — the save folder can have
/// been changed since those rows were written.
fn openable_roots(state: &AppState) -> Vec<PathBuf> {
    fn resolve(dir: &Path, what: &str) -> Option<PathBuf> {
        match dir.canonicalize() {
            Ok(path) => Some(path),
            Err(e) => {
                // Dropped rather than guessed at, but never silently: a root
                // that falls out here makes the paths under it unopenable with
                // no other explanation.
                tracing::warn!(
                    "open_path: 无法解析{what} {}（{e}），其下的路径将无法打开",
                    dir.display()
                );
                None
            }
        }
    }
    let mut roots: Vec<PathBuf> = Vec::new();
    roots.extend(resolve(state.activity_log.logs_dir(), "日志目录"));
    let configured = match state.settings.lock() {
        Ok(settings) => Some(PathBuf::from(&settings.save_dir)),
        Err(_) => {
            tracing::warn!("open_path: settings 锁中毒，保存目录不计入可打开范围");
            None
        }
    };
    if let Some(dir) = &configured {
        roots.extend(resolve(dir, "保存目录"));
    }
    // While a startup fallback is active, this session's downloads land in it
    // even though the configured save_dir is unchanged; both stay openable.
    if let Ok(effective) = state.downloads.effective_save_dir()
        && Some(&effective) != configured.as_ref()
    {
        roots.extend(resolve(&effective, "本次会话的保存目录"));
    }
    let jobs = state.downloads.list().unwrap_or_else(|e| {
        tracing::warn!("open_path: 读取任务列表失败（{e}），历史任务的目录不计入");
        Vec::new()
    });
    for job in jobs {
        if let Some(parent) = job
            .output_path
            .as_deref()
            .and_then(|p| Path::new(p).parent())
        {
            roots.extend(resolve(parent, "历史任务的保存目录"));
        }
    }
    roots
}

/// Async like the other heavy commands; the roots themselves come from the
/// cache, so the per-call cost is one `canonicalize` of the target path.
#[tauri::command]
pub async fn open_path(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    path: String,
) -> AppResult<()> {
    ensure_main_window_label(window.label())?;
    // The webview can only hand back the display string. A row whose file
    // name is not valid UTF-8 recorded the exact OS bytes, so the real file
    // opens instead of the U+FFFD-melted name. Two such rows melting to one
    // display are refused rather than guessed at.
    let opened = state
        .downloads
        .recorded_exact_path(&path)
        .map(|exact| exact.unwrap_or_else(|| PathBuf::from(&path)))?;
    // Validated as resolved, opened as given. `canonicalize` is what makes the
    // root check sound, but on Windows it also returns a `\\?\`-prefixed path,
    // and the opener hands that to ShellExecuteW, which does not understand the
    // form — it would fail to open, and report success while doing it.
    validate_openable(&opened, &state.openable_roots_cache, || {
        openable_roots(&state)
    })?;
    tauri_plugin_opener::open_path(&opened, None::<&str>)
        .map_err(|e| AppError::Message(format!("无法打开路径: {e}")))?;
    Ok(())
}

/// Mirror the theme choice onto the native window. macOS renders window
/// chrome from the window's own appearance only — an app-level setAppearance
/// is accepted by AppKit but ignored for the titlebar — so the window gets
/// the appearance set directly; other platforms take tao's per-window theme.
#[tauri::command]
pub fn set_window_theme(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    theme: Option<String>,
) -> Result<(), String> {
    let theme = WindowTheme::parse(theme.as_deref())?;
    *state
        .window_theme
        .lock()
        .map_err(|_| "theme lock poisoned".to_string())? = theme;
    apply_window_theme_to_all(&window, theme)
}

/// Theme every open window — the main one plus the embedded Bilibili login
/// window when it is up; a failure on one window still themes the rest.
fn apply_window_theme_to_all(
    window: &tauri::WebviewWindow,
    theme: WindowTheme,
) -> Result<(), String> {
    let mut first_error = None;
    for (_, open) in window.app_handle().webview_windows() {
        if let Err(e) = apply_window_theme(&open, theme) {
            first_error.get_or_insert(e);
        }
    }
    match first_error {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

/// Whether the user enabled Increase Contrast in Accessibility settings.
/// AppKit applies the high-contrast appearance variant automatically to
/// system-following windows; a pinned appearance must pick it itself, or
/// those users lose the variant.
#[cfg(target_os = "macos")]
fn increase_contrast_enabled() -> bool {
    use objc2::{class, msg_send, runtime::AnyObject};

    unsafe {
        let workspace: *mut AnyObject = msg_send![class!(NSWorkspace), sharedWorkspace];
        if workspace.is_null() {
            return false;
        }
        let enabled: objc2::runtime::Bool =
            msg_send![workspace, accessibilityDisplayShouldIncreaseContrast];
        enabled.as_bool()
    }
}

/// Applies the appearance straight to the NSWindow's `appearance` property.
///
/// This deliberately bypasses tao's theme bookkeeping (tao only records
/// themes set through its own path): `Window::theme()` and the
/// `tauri://theme-changed` event keep reporting the app-level value, so the
/// window theme must never be read back through tao — `AppState.window_theme`
/// is the source of truth, e.g. for windows created later.
#[cfg(target_os = "macos")]
fn apply_window_theme(window: &tauri::WebviewWindow, theme: WindowTheme) -> Result<(), String> {
    use objc2::{class, msg_send, runtime::AnyObject};

    let high_contrast = increase_contrast_enabled();
    let appearance_name: Option<&std::ffi::CStr> = match theme {
        WindowTheme::Dark => Some(if high_contrast {
            c"NSAppearanceNameAccessibilityDarkAqua"
        } else {
            c"NSAppearanceNameDarkAqua"
        }),
        WindowTheme::Light => Some(if high_contrast {
            c"NSAppearanceNameAccessibilityAqua"
        } else {
            c"NSAppearanceNameAqua"
        }),
        // System: clear the override so the window tracks the system again.
        WindowTheme::System => None,
    };

    unsafe {
        let ns_window = window.ns_window().map_err(|e| e.to_string())? as *mut AnyObject;
        if ns_window.is_null() {
            return Err("ns_window unavailable".into());
        }
        let appearance: *mut AnyObject = match appearance_name {
            Some(name) => {
                let name: *mut AnyObject =
                    msg_send![class!(NSString), stringWithUTF8String: name.as_ptr()];
                msg_send![class!(NSAppearance), appearanceNamed: name]
            }
            None => std::ptr::null_mut(),
        };
        let _: () = msg_send![ns_window, setAppearance: appearance];
        // macOS 26+ accepts the appearance change but defers the titlebar
        // recomposite until the next full content commit (page navigation
        // repaints it); the appearance state itself updates immediately.
        // Force the shadow and the theme-frame view to redraw in case that
        // brings the recomposite forward — a full fix needs an upstream
        // tao/macOS change.
        let _: () = msg_send![ns_window, invalidateShadow];
        let frame: *mut AnyObject = msg_send![ns_window, contentView];
        let frame: *mut AnyObject = msg_send![frame, superview];
        let _: () = msg_send![frame, setNeedsDisplay: objc2::runtime::Bool::new(true)];
        let _: () = msg_send![ns_window, displayIfNeeded];
    }
    Ok(())
}

#[cfg(not(target_os = "macos"))]
fn apply_window_theme(window: &tauri::WebviewWindow, theme: WindowTheme) -> Result<(), String> {
    use tauri::Theme;

    let theme = match theme {
        WindowTheme::Dark => Some(Theme::Dark),
        WindowTheme::Light => Some(Theme::Light),
        WindowTheme::System => None,
    };
    window.set_theme(theme).map_err(|e| e.to_string())
}

/// Convert a user-picked directory into the String settings.json stores.
/// The config holds a String, so a non-UTF-8 pick cannot round-trip: melting it
/// with `to_string` would persist a U+FFFD path the real directory can never
/// match (the same class `apply_save_dir` guards for the default dir). Reject
/// instead so the user picks another folder.
fn picked_dir_to_string(dir: PathBuf) -> Result<String, AppError> {
    dir.into_os_string()
        .into_string()
        .map_err(|_| AppError::Message("该路径包含无法保存的字符，请另选目录".into()))
}

/// Same non-UTF-8 guard as `picked_dir_to_string`, with file-picking copy:
/// a melted path can never be opened — the cookie import fails with ENOENT
/// on the U+FFFD string and the user has no way to know why.
fn picked_file_to_string(path: PathBuf) -> Result<String, AppError> {
    path.into_os_string()
        .into_string()
        .map_err(|_| AppError::Message("该文件路径包含无法使用的字符，请另选文件".into()))
}

#[tauri::command]
pub async fn pick_save_dir(app: AppHandle) -> AppResult<String> {
    let folder =
        tauri::async_runtime::spawn_blocking(move || app.dialog().file().blocking_pick_folder())
            .await
            .map_err(|e| AppError::Message(format!("对话框任务失败: {e}")))?;

    match folder {
        Some(path) => {
            let dir = path
                .into_path()
                .map_err(|e| AppError::Message(format!("对话框路径无效: {e}")))?;
            picked_dir_to_string(dir)
        }
        None => Err(AppError::with_kind(
            crate::error::ErrorKind::Cancelled,
            "已取消选择目录",
        )),
    }
}

#[tauri::command]
pub async fn pick_cookies_file(app: AppHandle) -> AppResult<String> {
    let file = tauri::async_runtime::spawn_blocking(move || {
        app.dialog()
            .file()
            .add_filter("Cookies", &["txt"])
            .blocking_pick_file()
    })
    .await
    .map_err(|e| AppError::Message(format!("对话框任务失败: {e}")))?;

    match file {
        Some(path) => {
            let file = path
                .into_path()
                .map_err(|e| AppError::Message(format!("对话框路径无效: {e}")))?;
            picked_file_to_string(file)
        }
        None => Err(AppError::with_kind(
            crate::error::ErrorKind::Cancelled,
            "已取消选择文件",
        )),
    }
}

// Log-shape invariant (see the comment on `run` in lib.rs): a healthy
// startup produces ZERO log lines. The three tracing sites in this function
// are anomaly-gated (they fire only when a previous session left orphans or
// interrupted rows behind, or the save-dir fallback is active); do not add
// routine lifecycle logging here. The cookie materialization warn lives in
// `startup_cookie_notice` (also anomaly-gated). `startup_silence_guard` in
// lib.rs pins the call sites and their guards.
pub fn build_app_state(app: &AppHandle) -> AppResult<AppState> {
    let app_dir = app
        .path()
        .app_data_dir()
        .map_err(|e| AppError::Message(format!("app data dir: {e}")))?;
    std::fs::create_dir_all(&app_dir)?;

    let cache_dir = app_dir.join("cache");
    std::fs::create_dir_all(&cache_dir)?;
    let cookies_file = cache_dir.join("cookies.txt");

    let mut settings = settings_store::load_settings(&app_dir)?;
    let save_dir_plan = apply_save_dir(&mut settings, default_save_dir(app, &app_dir), &app_dir)?;

    let logs_dir = app_dir.join("logs");
    let activity_log = match crate::activity_log::install(
        logs_dir.clone(),
        crate::activity_log::DEFAULT_MAX_FILE_SIZE,
        crate::activity_log::DEFAULT_RETENTION_DAYS,
    ) {
        Ok(activity_log) => activity_log,
        Err(_e) => {
            // Logging is best-effort infrastructure: never block app launch on
            // a log-directory failure. The viewer commands still work and will
            // surface the missing files in the UI; install already printed
            // the reason and installed a stderr-only subscriber, so nothing
            // here needs its own eprintln.
            crate::activity_log::ActivityLog::disabled(logs_dir)
        }
    };
    // Open the DB only after the subscriber exists so migration records land.
    let (db, db_outcome) = crate::db::Db::open_with_outcome(&app_dir.join("jobs.db"))?;
    let db_notice = (db_outcome == crate::db::OpenOutcome::Recovered)
        .then(|| "数据库文件已损坏，历史记录已重置；原件保留为 jobs.bad。".to_string());
    let auth = std::sync::Arc::new(AuthManager::new(cache_dir));
    // A locked/ACL'd cookies.txt must not block launch, but the failure is not
    // swallowed either: the UI notice is recorded here (and the failure logged),
    // and every resume/retry re-materializes the file and refuses to restart
    // when the rewrite still fails.
    let cookie_notice = startup_cookie_notice(&auth);

    let work_root = app_dir.join("download-work");
    std::fs::create_dir_all(&work_root)?;

    let (ytdlp, digest_targets) = sidecar::resolve_ytdlp_config(app);
    // Hash the resolved bundled binaries off the main thread; the download
    // gate (`ensure_digest_ok`) waits for the verdict before the first
    // spawn. Non-bundled origins (dev-only overrides, PATH) pass exempt.
    sidecar::spawn_digest_verification(digest_targets);
    let progress: Arc<dyn ProgressEmitter> = Arc::new(TauriProgressEmitter::new(app.clone()));
    let mut downloads = DownloadManager::with_ytdlp(
        db,
        settings.clone(),
        ytdlp.clone(),
        Some(cookies_file.clone()),
        progress,
        work_root.clone(),
    )?;
    // The startup fallback lives only in this session's download path; the
    // configured save_dir in settings stays as the user wrote it.
    if save_dir_plan.effective != Path::new(&settings.save_dir) {
        downloads.set_save_dir_override(Some(save_dir_plan.effective.clone()))?;
        tracing::warn!(
            target: "core",
            "app: 保存目录不可用，本次下载改存 {}",
            save_dir_plan.effective.display()
        );
    }

    // A row left Running by the previous session has no runner: surface it as
    // Paused so the UI offers resume instead of a frozen "downloading" bar.
    let reconciled = downloads.reconcile_interrupted_runs()?;
    if reconciled > 0 {
        tracing::info!(target: "core", "app: 中断的下载已转为暂停 {reconciled} 个");
    }
    // The orphan sweep moved off the startup path (disk-bound, before the
    // window): it runs on a background thread behind a latch spawn_runner
    // takes before its first spill. A recovered (reset) session skips the
    // sweep — its keep set is empty and it would delete every interrupted
    // .part work dir; the next healthy launch cleans them.
    if db_outcome != crate::db::OpenOutcome::Recovered {
        downloads.spawn_startup_maintenance();
    }

    let http_client = reqwest::Client::builder()
        .user_agent(bilibili_view::USER_AGENT)
        .connect_timeout(std::time::Duration::from_secs(8))
        .timeout(std::time::Duration::from_secs(8))
        .build()
        .map_err(|e| AppError::Message(format!("创建 HTTP 客户端失败: {e}")))?;
    downloads.enable_offline_package(crate::download::OfflinePackageDeps {
        client: http_client.clone(),
        auth: std::sync::Arc::clone(&auth),
    });

    // B22: one shared settings storage between AppState and the download
    // pipeline; see AppState::settings.
    let settings_handle = downloads.settings_handle();
    let updater = Arc::new(crate::updater::UpdaterService::new(
        app.package_info().version.to_string(),
        crate::updater::update_supported(
            cfg!(debug_assertions),
            cfg!(target_os = "linux"),
            cfg!(target_os = "macos"),
            std::env::var_os("APPIMAGE").is_some(),
            std::env::current_exe().ok().as_deref(),
        ),
        Arc::clone(&settings_handle),
        Arc::new(crate::updater::TauriHost::new(app.clone())),
        Arc::new(crate::updater::PluginBackend::new(app.clone())),
        crate::updater::UpdateTimeouts::default(),
    ));
    Ok(AppState {
        app_dir,
        auth,
        downloads,
        settings: settings_handle,
        updater,
        save_dir_notice: save_dir_plan.notice,
        cookie_notice,
        db_notice,
        ytdlp,
        platform: std::sync::Arc::new(crate::platform::BilibiliPlatform::new()),
        youtube_platform: std::sync::Arc::new(crate::platform::YoutubePlatform::new()),
        http_client,
        active_resolve_id: AtomicU64::new(0),
        resolve_seq: AtomicU64::new(0),
        active_youtube_resolve_id: AtomicU64::new(0),
        activity_log,
        window_theme: std::sync::Mutex::new(WindowTheme::System),
        openable_roots_cache: OpenableRootsCache::default(),
        recent_deleted_jobs: RecentDeletedJobs::new(),
    })
}

/// Versions of the engine sidecars, fixed at build time from the pin files
/// that fetch_sidecars.py downloads from (single source of truth).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EngineVersions {
    pub yt_dlp: String,
    pub ffmpeg: String,
    pub deno: String,
}

#[tauri::command]
pub fn get_engine_versions() -> EngineVersions {
    EngineVersions {
        yt_dlp: env!("SIDECAR_YTDLP_VERSION").to_string(),
        ffmpeg: env!("SIDECAR_FFMPEG_VERSION").to_string(),
        deno: env!("SIDECAR_DENO_VERSION").to_string(),
    }
}

/// Current update state snapshot; the UI renders it and subscribes to
/// `update://status` for changes.
#[tauri::command]
pub fn get_update_status(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
) -> AppResult<crate::updater::UpdateStatus> {
    ensure_main_window_label(window.label())?;
    Ok(state.updater.snapshot())
}

/// Manual "检查更新": failures become `Error{check}` in the state and are
/// also returned as an error so the caller can surface a toast.
#[tauri::command]
pub async fn check_update(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
) -> AppResult<crate::updater::UpdateStatus> {
    ensure_main_window_label(window.label())?;
    let updater = Arc::clone(&state.updater);
    updater.check(true).await
}

/// Start the background download for the known update (no-op when already
/// downloading); progress arrives through `update://status` events.
#[tauri::command]
pub fn start_update_download(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
) -> AppResult<crate::updater::UpdateStatus> {
    ensure_main_window_label(window.label())?;
    state.updater.start_download()
}

/// Install the downloaded update and restart. With `force = false` and
/// active download jobs the result is `Blocked`; the UI asks for
/// confirmation and retries with `force = true`.
#[tauri::command]
pub fn install_update(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    force: bool,
) -> AppResult<crate::updater::InstallOutcome> {
    ensure_main_window_label(window.label())?;
    state.updater.request_install(force)
}

/// Cancel an in-flight update download or drop a ready package without
/// touching the auto-update switch (manual cancel/discard while it is off).
#[tauri::command]
pub fn discard_update(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
) -> AppResult<crate::updater::UpdateStatus> {
    ensure_main_window_label(window.label())?;
    state.updater.discard_pending();
    Ok(state.updater.snapshot())
}

#[cfg(test)]
mod engine_version_tests {
    use super::*;

    /// Independent re-implementation of the build.rs extraction: re-reads the
    /// pin files and recomputes the expected values, so any drift between the
    /// injected env values and the pin files turns these tests red.
    fn ytdlp_tag_from_disk() -> String {
        let text = std::fs::read_to_string(
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../scripts/requirements-sidecars.txt"),
        )
        .expect("scripts/requirements-sidecars.txt must exist next to the crate");
        for line in text.lines() {
            let line = line.trim();
            if line.starts_with('#') || line.is_empty() {
                continue;
            }
            // Same tolerance envelope as build.rs (whitespace around `==`,
            // trailing comments) so a legitimate pin reformat stays green.
            let Some((name, rest)) = line.split_once("==") else {
                continue;
            };
            if name.trim() != "yt-dlp" {
                continue;
            }
            let raw = rest.split('#').next().unwrap_or("").trim();
            let parts: Vec<&str> = raw.split('.').collect();
            assert_eq!(parts.len(), 3, "unexpected yt-dlp pin {raw:?}");
            assert_eq!(parts[0].len(), 4, "unexpected yt-dlp pin {raw:?}");
            return format!("{}.{:0>2}.{:0>2}", parts[0], parts[1], parts[2]);
        }
        panic!("no yt-dlp pin found in scripts/requirements-sidecars.txt");
    }

    fn ffmpeg_version_from_disk() -> String {
        let text = std::fs::read_to_string(
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../scripts/fetch_sidecars.py"),
        )
        .expect("scripts/fetch_sidecars.py must exist next to the crate");
        for line in text.lines() {
            let Some((_, rest)) = line.split_once("FFMPEG_VERSION = \"") else {
                continue;
            };
            let end = rest.find('"').expect("unterminated FFMPEG_VERSION value");
            return rest[..end].to_string();
        }
        panic!("no FFMPEG_VERSION assignment found in scripts/fetch_sidecars.py");
    }

    fn deno_version_from_disk() -> String {
        let text = std::fs::read_to_string(
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../scripts/fetch_sidecars.py"),
        )
        .expect("scripts/fetch_sidecars.py must exist next to the crate");
        for line in text.lines() {
            let trimmed = line.trim_start();
            if trimmed.starts_with('#') {
                continue;
            }
            let Some((name, rest)) = trimmed.split_once('=') else {
                continue;
            };
            if name.trim_end() != "DENO_VERSION" {
                continue;
            }
            let rest = rest
                .trim_start()
                .strip_prefix('"')
                .expect("quoted DENO_VERSION");
            let end = rest.find('"').expect("unterminated DENO_VERSION value");
            return rest[..end].to_string();
        }
        panic!("no DENO_VERSION assignment found in scripts/fetch_sidecars.py");
    }

    #[test]
    fn injected_ytdlp_version_matches_pin_file() {
        assert_eq!(env!("SIDECAR_YTDLP_VERSION"), ytdlp_tag_from_disk());
    }

    #[test]
    fn injected_ffmpeg_version_matches_fetch_script() {
        assert_eq!(env!("SIDECAR_FFMPEG_VERSION"), ffmpeg_version_from_disk());
    }

    #[test]
    fn injected_deno_version_matches_fetch_script() {
        assert_eq!(env!("SIDECAR_DENO_VERSION"), deno_version_from_disk());
    }

    #[test]
    fn injected_versions_have_expected_shapes() {
        let ytdlp = env!("SIDECAR_YTDLP_VERSION");
        let parts: Vec<&str> = ytdlp.split('.').collect();
        assert_eq!(parts.len(), 3, "yt-dlp tag {ytdlp:?}");
        assert_eq!(parts[0].len(), 4, "yt-dlp tag {ytdlp:?}");
        assert_eq!(parts[1].len(), 2, "yt-dlp tag {ytdlp:?}");
        assert_eq!(parts[2].len(), 2, "yt-dlp tag {ytdlp:?}");
        assert!(parts.iter().all(|p| p.chars().all(|c| c.is_ascii_digit())));

        let ffmpeg = env!("SIDECAR_FFMPEG_VERSION");
        let parts: Vec<&str> = ffmpeg.split('.').collect();
        // x.y or x.y.z: FFmpeg's initial branch releases carry no patch
        // number (the 9.1 tag is just "9.1").
        assert!(
            parts.len() == 2 || parts.len() == 3,
            "ffmpeg version {ffmpeg:?}"
        );
        assert!(
            parts
                .iter()
                .all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit())),
            "ffmpeg version {ffmpeg:?}"
        );

        let deno = env!("SIDECAR_DENO_VERSION");
        let parts: Vec<&str> = deno.split('.').collect();
        assert_eq!(parts.len(), 3, "deno version {deno:?}");
        assert!(
            parts
                .iter()
                .all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit())),
            "deno version {deno:?}"
        );
    }
}

#[tauri::command]
pub fn list_log_files(
    state: State<'_, AppState>,
) -> AppResult<(String, Vec<crate::activity_log::LogFileInfo>)> {
    let dir = state.activity_log.logs_dir().to_path_buf();
    let files = crate::activity_log::list_log_files(&dir)?;
    Ok((dir.to_string_lossy().into_owned(), files))
}

#[tauri::command]
pub fn read_log_tail(state: State<'_, AppState>, name: String) -> AppResult<Vec<String>> {
    let name = Path::new(&name);
    let ok = name.components().count() == 1
        && matches!(
            name.components().next(),
            Some(std::path::Component::Normal(_))
        );
    if !ok {
        return Err(AppError::Message("非法日志文件名".into()));
    }
    let path = state.activity_log.logs_dir().join(name);
    crate::activity_log::read_log_tail(
        &path,
        crate::activity_log::TAIL_MAX_LINES,
        crate::activity_log::TAIL_MAX_BYTES,
    )
}

#[tauri::command]
pub fn clear_logs(state: State<'_, AppState>) -> AppResult<usize> {
    let today = chrono::Local::now().date_naive();
    let cleared = crate::activity_log::clear_all_logs(state.activity_log.logs_dir(), today)
        .inspect_err(|e| warn_cmd("log: 清空失败", e))?;
    tracing::info!(target: "core", "log: 清空全部日志（{cleared} 个文件）");
    Ok(cleared)
}

#[tauri::command]
pub fn log_ui_events(events: Vec<crate::activity_log::UiLogEvent>) {
    for event in events.into_iter().take(500) {
        let message: String = event
            .message
            .chars()
            .take(crate::activity_log::MAX_LOG_MESSAGE_CHARS)
            .collect();
        let message = crate::activity_log::clean_log_message(&message);
        let level = crate::activity_log::level_from_str(&event.level);
        match level {
            tracing::Level::ERROR => {
                tracing::error!(target: "ui", "ui:{}: {}", event.category, message)
            }
            tracing::Level::WARN => {
                tracing::warn!(target: "ui", "ui:{}: {}", event.category, message)
            }
            tracing::Level::INFO => {
                tracing::info!(target: "ui", "ui:{}: {}", event.category, message)
            }
            _ => tracing::debug!(target: "ui", "ui:{}: {}", event.category, message),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `open_path` hands its argument straight to the system's default
    /// handler, so the path is resolved against the roots the app itself
    /// writes to before anything is opened.
    #[test]
    fn open_path_reaches_only_the_apps_own_roots() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("save");
        std::fs::create_dir_all(&root).unwrap();
        let inside = root.join("clip.mp4");
        std::fs::write(&inside, b"x").unwrap();
        // A media file outside the roots: without the root check this one
        // passes every other guard, so it is the case that pins it.
        let elsewhere = dir.path().join("elsewhere.mp4");
        std::fs::write(&elsewhere, b"x").unwrap();
        let roots = vec![root.canonicalize().unwrap()];

        assert!(ensure_openable(&inside, &roots).is_ok());
        assert!(ensure_openable(&root, &roots).is_ok());
        for refused in [
            elsewhere.to_str().unwrap(),
            "/etc/passwd",
            "/tmp/../../etc/hosts",
            "https://example.com/evil.mp4",
            "ms-msdt:/id",
            "--version",
            "does-not-exist.mp4",
        ] {
            assert!(
                ensure_openable(Path::new(refused), &roots).is_err(),
                "should have been refused: {refused}"
            );
        }
    }

    /// Opening and executing are the same call: a `.app` directory is launched
    /// rather than revealed, and a `.sh` / `.command` / `.desktop` / `.lnk` is
    /// run. Only what the app itself writes is openable.
    #[test]
    fn open_path_refuses_something_the_app_did_not_produce() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("save");
        let bundle = root.join("payload.app");
        std::fs::create_dir_all(&bundle).unwrap();
        let script = root.join("evil.sh");
        std::fs::write(&script, b"x").unwrap();
        let roots = vec![root.canonicalize().unwrap()];

        assert!(ensure_openable(&bundle, &roots).is_err());
        assert!(ensure_openable(&script, &roots).is_err());
    }

    /// A9: `openable_roots` canonicalizes every history output's parent — O(history)
    /// disk probes per call, which froze the window on every `open_path` in large
    /// histories. The cache must compute once and recompute only when invalidated
    /// (a settings save — the save folder is the root that moves — or a history
    /// delete; the delete paths are pinned in `openable_roots_delete_tests`).
    #[test]
    fn openable_roots_cache_computes_once_until_invalidated() {
        let cache = OpenableRootsCache::default();
        let computes = std::cell::Cell::new(0usize);
        // Copy-able closure (captures only a Cell borrow) so the cache can take
        // it by value per call.
        let compute = || {
            computes.set(computes.get() + 1);
            vec![PathBuf::from("/save")]
        };
        assert_eq!(cache.get_or_compute(compute), vec![PathBuf::from("/save")]);
        assert_eq!(cache.get_or_compute(compute), vec![PathBuf::from("/save")]);
        assert_eq!(computes.get(), 1, "the second read must reuse the cache");
        cache.invalidate();
        assert_eq!(cache.get_or_compute(compute), vec![PathBuf::from("/save")]);
        assert_eq!(
            computes.get(),
            2,
            "a settings change must force a recompute"
        );
    }

    /// The cache can predate a finished download: an `open_path` during the
    /// download caches roots without the old save folder, and the row that
    /// makes that folder a root is written only when the job completes. A
    /// refusal must recompute once instead of staying stale until restart.
    ///
    /// Value: protects=the invalidate-and-retry in `validate_openable`;
    /// fails_when=the refusal path trusts the cached roots (the delivered
    /// file stays unopenable after the save folder moved mid-download);
    /// why_new=the post-0.4.2 review found the completion-time gap; seam=none
    #[test]
    fn openable_validation_recomputes_after_a_stale_refusal() {
        let dir = tempfile::tempdir().unwrap();
        let old_root = dir.path().join("old-save");
        let new_root = dir.path().join("new-save");
        std::fs::create_dir_all(&old_root).unwrap();
        std::fs::create_dir_all(&new_root).unwrap();
        let delivered = new_root.join("clip.mp4");
        std::fs::write(&delivered, b"video").unwrap();
        let old = old_root.canonicalize().unwrap();
        let new = new_root.canonicalize().unwrap();

        let cache = OpenableRootsCache::default();
        // Primed while the download was still running: the old save folder only.
        cache.get_or_compute(|| vec![old]);

        let computes = std::cell::Cell::new(0usize);
        let result = validate_openable(&delivered, &cache, || {
            computes.set(computes.get() + 1);
            vec![new.clone()]
        });
        assert!(
            result.is_ok(),
            "stale roots must be recomputed once: {result:?}"
        );
        assert_eq!(computes.get(), 1, "exactly one recompute per refusal");

        // A genuinely unresolvable path still refuses after the recompute.
        let outside = dir.path().join("outside.mp4");
        std::fs::write(&outside, b"x").unwrap();
        assert!(
            validate_openable(&outside, &cache, || vec![new.clone()]).is_err(),
            "a path outside every root must stay refused"
        );
    }

    /// A9: the heavy commands must be `async fn` — Tauri runs sync commands on
    /// the main thread, where a cancel-all of 20 jobs (serial taskkill + multi-GB
    /// wipes) or a multi-P enqueue freezes the window. The `AsyncFn` bound fails
    /// to build if a command reverts to a blocking `fn` returning `AppResult`.
    /// `bilibili_enqueue_batch` is the already-async canary: if the bound itself
    /// were wrong, that line would fail too.
    #[test]
    fn heavy_commands_are_async() {
        fn assert_async2<A, B, T, F>(_f: F)
        where
            F: AsyncFn(A, B) -> T,
        {
        }
        fn assert_async3<A, B, C, T, F>(_f: F)
        where
            F: AsyncFn(A, B, C) -> T,
        {
        }
        fn assert_async4<A, B, C, D, T, F>(_f: F)
        where
            F: AsyncFn(A, B, C, D) -> T,
        {
        }
        fn assert_async6<A, B, C, D, E, G, T, F>(_f: F)
        where
            F: AsyncFn(A, B, C, D, E, G) -> T,
        {
        }
        assert_async3(bilibili_enqueue_batch);
        assert_async3(youtube_enqueue_batch);
        assert_async4(youtube_list_videos);
        assert_async4(youtube_list_playlists);
        assert_async2(bilibili_favorites_folders);
        assert_async6(bilibili_favorite_videos);
        assert_async4(bilibili_watchlater);
        // The three-argument forms take the injected `window` guard param
        // (see ensure_main_window_label).
        assert_async3(enqueue_download);
        assert_async3(check_download_conflict);
        assert_async2(cancel_job);
        assert_async2(cancel_all_jobs);
        assert_async2(pause_job);
        assert_async2(resume_job);
        assert_async2(pause_all_jobs);
        assert_async2(resume_all_jobs);
        assert_async3(delete_job);
        assert_async3(open_path);
    }

    #[test]
    fn stale_request_id_is_not_current() {
        assert!(is_resolve_current(2, 2));
        assert!(!is_resolve_current(2, 1));
    }

    #[test]
    fn cookies_import_accepts_txt_only() {
        assert!(validate_cookies_import_path(r"C:\x\cookies.txt").is_ok());
        assert!(validate_cookies_import_path("/tmp/COOKIES.TXT").is_ok());
        assert!(validate_cookies_import_path("/tmp/cookies.json").is_err());
        assert!(validate_cookies_import_path("cookies").is_err());
        assert!(validate_cookies_import_path("").is_err());
    }

    #[test]
    fn only_the_main_window_label_is_trusted() {
        assert!(ensure_main_window_label("main").is_ok());
        assert!(ensure_main_window_label("bilibili-login").is_err());
        assert!(ensure_main_window_label("").is_err());
    }

    /// The wiring pin: the high-sensitivity commands must call the label
    /// guard. Counting the call sites in source (the file includes itself)
    /// means deleting any one call — or wiring a new command and
    /// forgetting the guard — changes the count and turns this red.
    /// The undo's cross-surface refresh and its failure re-stash are wiring
    /// the behavioral tests cannot reach (the emit needs an AppHandle), so
    /// they are pinned in source: dropping either silently kills the
    /// other page's refresh or the undo window on failure.
    /// Every resolve used to build two throwaway reqwest clients per call
    /// (connection pool + DNS cache discarded immediately). The shared
    /// client carries the same UA and timeouts, so the pin holds the
    /// single-builder invariant: exactly the one in build_app_state.
    #[test]
    fn resolve_reuses_the_shared_http_client() {
        // Walk the whole src tree — a private builder hiding in wbi.rs,
        // playurl.rs or space.rs leaks a pool per call just the same.
        // CRLF-normalized: Windows checkouts hand file reads CRLF source.
        // The needle is assembled at runtime so this test's own source does
        // not match itself (the walk embeds this file, needles and all).
        fn rs_sources(root: &std::path::Path, out: &mut Vec<String>) {
            for entry in std::fs::read_dir(root).expect("src dir readable").flatten() {
                let path = entry.path();
                if path.is_dir() {
                    rs_sources(&path, out);
                } else if path.extension().is_some_and(|e| e == "rs") {
                    out.push(
                        std::fs::read_to_string(&path)
                            .unwrap_or_default()
                            .replace("\r\n", "\n"),
                    );
                }
            }
        }
        let mut sources = Vec::new();
        rs_sources(std::path::Path::new("src"), &mut sources);
        assert!(!sources.is_empty(), "the src tree must be walkable");
        let needle = ["reqwest::", "Client::builder()"].concat();
        let files_with_builder = sources.iter().filter(|src| src.contains(&needle)).count();
        assert_eq!(
            files_with_builder, 1,
            "exactly one file may build a reqwest client: build_app_state's shared one"
        );
        let hits: usize = sources.iter().map(|src| src.matches(&needle).count()).sum();
        assert_eq!(
            hits, 1,
            "and exactly once — every other path must borrow the shared client"
        );
        // The test-only proxy-free client is the one other constructor; its
        // spelling is counted too, so a third constructor fails here.
        let helper = ["reqwest::Client", "Builder::new()"].concat();
        let helper_files: Vec<&String> =
            sources.iter().filter(|src| src.contains(&helper)).collect();
        assert_eq!(
            helper_files.len(),
            1,
            "exactly one file may construct a second client: the test-only proxy-free helper"
        );
        assert!(
            helper_files[0].contains("fn test_http_client()"),
            "and it must be the cfg(test) helper in lib.rs"
        );
        let helper_hits: usize = sources.iter().map(|src| src.matches(&helper).count()).sum();
        assert_eq!(
            helper_hits, 1,
            "the test-only constructor appears exactly once"
        );
    }

    #[test]
    fn restore_wires_the_restored_event_and_the_failure_restash() {
        // Normalize CRLF first: Windows checkouts hand include_str a
        // \r\n source and a \n needle would silently never match.
        let src = include_str!("commands.rs").replace("\r\n", "\n");
        assert!(
            src.contains("app.emit(\"download://restored\", &id)"),
            "restore must emit download://restored so the other surface reloads"
        );
        let impl_body = src
            .split("async fn restore_deleted_job_impl")
            .nth(1)
            .expect("restore impl present")
            .to_string();
        assert!(
            impl_body.contains("recent_deleted_jobs\n            .record(job"),
            "a failed re-insert must re-stash the row instead of burning the undo window"
        );
        assert!(
            impl_body.contains("恢复失败：{e}"),
            "the failure must surface as Chinese user copy, not a raw SQLite string"
        );
    }

    #[test]
    fn settings_flow_through_one_shared_copy() {
        // Normalize CRLF first: Windows checkouts hand include_str a
        // \r\n source and a \n needle would silently never match.
        let src = include_str!("commands.rs").replace("\r\n", "\n");
        // B22: AppState.settings must be the manager's shared Arc, and the
        // save command must not keep a second write path to it.
        assert!(
            src.contains("pub settings: std::sync::Arc<std::sync::Mutex<AppSettings>>"),
            "AppState.settings must alias the download pipeline's shared storage"
        );
        let build_literal = src
            .split("Ok(AppState {")
            .nth(1)
            .expect("build_app_state's AppState literal present")
            .split("\n}")
            .next()
            .unwrap()
            .to_string();
        assert!(
            build_literal.contains("settings: settings_handle"),
            "build_app_state must wire the manager's settings handle into AppState"
        );
        let save_body = src
            .split("fn save_settings_impl(")
            .nth(1)
            .expect("save_settings_impl present")
            .split("\n}")
            .next()
            .unwrap()
            .to_string();
        assert!(
            save_body.contains("update_settings"),
            "the save command must apply settings through the manager (override + semaphore side effects)"
        );
        assert!(
            !save_body.contains("*state"),
            "save_settings must not write a second settings copy directly — the manager's update_settings owns the single shared storage"
        );
        let wrapper_body = src
            .split("pub fn save_settings(")
            .nth(1)
            .expect("save_settings present")
            .split("\n}")
            .next()
            .unwrap()
            .to_string();
        assert!(
            wrapper_body.contains("save_settings_impl(&state, settings)"),
            "the window-guarded command must delegate its whole body to the impl"
        );
    }

    #[test]
    fn the_resolve_fallback_refuses_to_spawn_when_superseded() {
        // Normalize CRLF first: Windows checkouts hand include_str a
        // \r\n source and a \n needle would silently never match.
        let src = include_str!("commands.rs").replace("\r\n", "\n");
        // B12 (re-pinned for B21: the fallback moved into the run_resolve
        // orchestrator, so the needles name its shapes): the stale-resolve
        // sweep runs at id allocation, but the fallback yt-dlp spawn happens
        // only after the HTTP fast path, which can take seconds. A resolve
        // superseded inside that window would otherwise register afterwards
        // and run a full parse to completion for a consumer that is gone:
        // the spawn must be gated on is_current, and the gate must precede
        // the spawn.
        assert!(
            src.contains("if !is_current() => {\n            return Err(AppError::with_kind("),
            "the fallback yt-dlp spawn must be gated on is_current"
        );
        let before_spawn = src
            .split("ytdlp::resolve_meta(")
            .next()
            .expect("the resolve_meta fallback call is present");
        assert!(
            before_spawn.contains("_ if !is_current()"),
            "the is_current gate must precede the ytdlp::resolve_meta spawn"
        );
    }

    #[test]
    fn the_space_name_cache_evicts_its_oldest_entry_at_the_cap() {
        use std::time::Duration;
        // B21: the cache lives inside BilibiliPlatform now; the eviction
        // order stays deterministically testable through remember_space_name's
        // now seam.
        let platform = crate::platform::BilibiliPlatform::new();
        let t0 = std::time::Instant::now();
        for i in 0..64u64 {
            platform.remember_space_name(i, &format!("s{i}"), t0 + Duration::from_millis(i));
        }
        platform.remember_space_name(999, "new", t0 + Duration::from_millis(999));
        assert!(
            platform.cached_space_name(0, Duration::ZERO).is_none(),
            "the oldest entry is evicted first"
        );
        assert!(
            platform
                .cached_space_name(999, Duration::from_secs(3600))
                .is_some()
        );
        // Re-inserting an existing mid refreshes in place: nothing evicted.
        // The refreshed mid is deliberately not the oldest — with the
        // contains_key guard dropped, a defective implementation would
        // evict the oldest entry (mid 1) here and this would catch it.
        platform.remember_space_name(40, "updated", t0 + Duration::from_millis(500));
        assert!(
            platform
                .cached_space_name(1, Duration::from_secs(3600))
                .is_some(),
            "the oldest entry must survive an in-place refresh of another mid"
        );
        assert_eq!(
            platform
                .cached_space_name(40, Duration::from_secs(3600))
                .as_deref(),
            Some("updated"),
            "an in-place refresh updates the stored name"
        );
    }

    #[test]
    fn login_outcome_maps_cancelled_to_the_cancelled_kind() {
        assert!(login_outcome(PollOutcome::Status(AuthStatus::LoggedIn)).is_ok());
        let cancelled = login_outcome(PollOutcome::Cancelled).unwrap_err();
        let actual = serde_json::to_value(&cancelled).unwrap();
        assert_eq!(
            actual["kind"], "cancelled",
            "the frontend branches on the structured cancelled kind to stay silent on a voluntary close"
        );
        assert_eq!(actual["message"], "登录已取消");
    }

    #[test]
    fn high_sensitivity_commands_check_the_caller_window() {
        // Assembled at runtime so this test's own source does not match
        // itself: include_str embeds this very file, needle and all.
        let needle = ["ensure_main_window_label(", "window.label())"].concat();
        let src = include_str!("commands.rs");
        assert_eq!(
            src.matches(&needle).count(),
            21,
            "exactly twenty-one commands must guard on the caller's window label"
        );
    }

    fn undo_sample(status: JobStatus) -> DownloadJob {
        DownloadJob {
            id: "u1".into(),
            url: "https://www.bilibili.com/video/BV1xx".into(),
            video_id: "BV1xx".into(),
            page_index: 1,
            format_id: "80".into(),
            audio_format: None,
            title: "demo".into(),
            uploader: String::new(),
            output_template: "%(title)s [%(id)s].%(ext)s".into(),
            status,
            progress: 1.0,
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
    fn only_terminal_record_only_rows_are_undoable() {
        assert!(RecentDeletedJobs::undoable_row(undo_sample(JobStatus::Done), false).is_some());
        assert!(RecentDeletedJobs::undoable_row(undo_sample(JobStatus::Failed), false).is_some());
        // The file is gone: nothing left to restore.
        assert!(RecentDeletedJobs::undoable_row(undo_sample(JobStatus::Done), true).is_none());
        // An active row would come back as a phantom (work dir unrecoverable).
        for status in [JobStatus::Pending, JobStatus::Running, JobStatus::Paused] {
            let row = undo_sample(status.clone());
            assert!(
                RecentDeletedJobs::undoable_row(row, false).is_none(),
                "{status:?} rows must not be undoable"
            );
        }
    }

    #[test]
    fn the_graveyard_roundtrips_and_consumes() {
        let graveyard = RecentDeletedJobs::new();
        graveyard.record(
            undo_sample(JobStatus::Done),
            None,
            std::time::Instant::now(),
        );
        let (restored, exact) = graveyard.take("u1", std::time::Instant::now()).unwrap();
        assert_eq!(restored.id, "u1");
        assert_eq!(exact, None);
        // Consumed: a second undo of the same id finds nothing.
        assert!(graveyard.take("u1", std::time::Instant::now()).is_none());
        assert!(graveyard.take("other", std::time::Instant::now()).is_none());
    }

    /// The entry must carry the exact-bytes record: the job model only has
    /// the melted display string, so the snapshot is the undo's only path
    /// back to a non-UTF-8 output.
    #[test]
    fn the_graveyard_keeps_the_exact_output_record() {
        let graveyard = RecentDeletedJobs::new();
        let raw = b"/save/bad-\xff-name.mp4";
        graveyard.record(
            undo_sample(JobStatus::Done),
            Some(raw.to_vec()),
            std::time::Instant::now(),
        );
        let (restored, exact) = graveyard.take("u1", std::time::Instant::now()).unwrap();
        assert_eq!(restored.id, "u1");
        assert_eq!(exact.as_deref(), Some(&raw[..]));
    }

    #[test]
    fn graveyard_entries_expire_and_cap() {
        let graveyard = RecentDeletedJobs::new();
        let t0 = std::time::Instant::now();
        graveyard.record(undo_sample(JobStatus::Done), None, t0);
        // TTL: an entry at/after its expiry is neither taken nor kept.
        assert!(graveyard.take("u1", t0 + RecentDeletedJobs::TTL).is_none());
        graveyard.record(undo_sample(JobStatus::Done), None, t0);
        let mut second = undo_sample(JobStatus::Failed);
        second.id = "u2".into();
        graveyard.record(second, None, t0);
        // Cap: the oldest entry is evicted when the map overflows.
        for i in 0..RecentDeletedJobs::CAP {
            let mut job = undo_sample(JobStatus::Done);
            job.id = format!("x{i}");
            graveyard.record(job, None, t0);
        }
        let entries = graveyard
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert!(entries.len() <= RecentDeletedJobs::CAP);
        assert!(
            !entries.iter().any(|(id, _, _, _)| id == "u1"),
            "the oldest entry must be evicted first"
        );
    }

    /// #137's failure mode: a capability edit silently widening IPC to
    /// another window. The label guard is defense-in-depth; this pins the
    /// JSON contract it backs up.
    #[test]
    fn capabilities_grant_ipc_to_the_main_window_only() {
        let text = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/capabilities/default.json"
        ))
        .unwrap();
        let caps: serde_json::Value = serde_json::from_str(&text).unwrap();
        let windows = caps["windows"].as_array().unwrap();
        assert_eq!(windows.len(), 1);
        assert_eq!(windows[0].as_str().unwrap(), "main");
    }

    #[test]
    fn allocate_resolve_id_is_monotonic() {
        let active = AtomicU64::new(0);
        assert_eq!(allocate_resolve_id(&active), 1);
        assert_eq!(allocate_resolve_id(&active), 2);
        assert_eq!(active.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn superseded_request_should_not_commit() {
        let active = AtomicU64::new(0);
        let first = allocate_resolve_id(&active);
        let second = allocate_resolve_id(&active);
        assert!(is_resolve_current(active.load(Ordering::SeqCst), second));
        assert!(!is_resolve_current(active.load(Ordering::SeqCst), first));
    }

    /// The poisoning fix: an id that arrives over IPC without being
    /// allocated can never become current. `resolve_url` only *reads*
    /// `active` for a supplied id (it allocates for `None`), so a crafted
    /// `u64::MAX` is simply never current and the next allocated id still
    /// works. (The "supplied id never writes" guarantee is structural —
    /// `fetch_max` is deleted outright; it cannot be pinned from a unit
    /// test because `resolve_url` needs an AppHandle. Stated in the PR.)
    #[test]
    fn supplied_id_cannot_poison_the_active_generation() {
        let active = AtomicU64::new(5);
        assert!(!is_resolve_current(active.load(Ordering::SeqCst), u64::MAX));
        assert_eq!(allocate_resolve_id(&active), 6);
        assert!(is_resolve_current(active.load(Ordering::SeqCst), 6));
    }

    #[test]
    fn claimed_ids_are_global_and_platform_buckets_stay_isolated() {
        let seq = AtomicU64::new(0);
        let bili = AtomicU64::new(0);
        let youtube = AtomicU64::new(0);

        let first = allocate_resolve_id(&seq);
        assert_eq!(first, 1);
        assert!(claim_resolve_id(&bili, &seq, first));

        let second = allocate_resolve_id(&seq);
        assert_eq!(second, 2, "ids are globally unique across platforms");
        assert!(claim_resolve_id(&youtube, &seq, second));

        // Claiming YouTube did not supersede Bilibili's active id.
        assert_eq!(bili.load(Ordering::SeqCst), 1);
        assert_eq!(youtube.load(Ordering::SeqCst), 2);

        // A forged id above the allocator is rejected without poisoning the bucket.
        assert!(!claim_resolve_id(&bili, &seq, u64::MAX));
        assert_eq!(bili.load(Ordering::SeqCst), 1);

        // A newer Bilibili id supersedes the old one; YouTube is untouched.
        let third = allocate_resolve_id(&seq);
        assert!(claim_resolve_id(&bili, &seq, third));
        assert!(!claim_resolve_id(&bili, &seq, first));
        assert_eq!(youtube.load(Ordering::SeqCst), 2);
        assert_eq!(bili.load(Ordering::SeqCst), third);
    }

    #[test]
    fn claim_rejects_zero_and_older_ids_without_lowering_the_bucket() {
        let seq = AtomicU64::new(10);
        let active = AtomicU64::new(7);
        assert!(!claim_resolve_id(&active, &seq, 0));
        assert!(!claim_resolve_id(&active, &seq, 5));
        assert_eq!(active.load(Ordering::SeqCst), 7);
        assert!(claim_resolve_id(&active, &seq, 7));
    }

    /// RT-3: the sweep guard snapshots the metadata sequence before
    /// re-checking the claim, so a request preempted while or after the
    /// snapshot is taken gets None and neither sweeps nor proceeds.
    #[test]
    fn claim_sweep_bound_refuses_a_preempted_claim() {
        let active = AtomicU64::new(5);
        let before = crate::ytdlp::meta_seq_snapshot();
        let bound = claim_sweep_bound(&active, 5, crate::ytdlp::meta_seq_snapshot)
            .expect("the current claim may sweep");
        assert!(bound >= before);

        active.store(8, Ordering::SeqCst);
        assert!(
            claim_sweep_bound(&active, 5, crate::ytdlp::meta_seq_snapshot).is_none(),
            "a claim preempted before the sweep must not sweep"
        );
        assert!(
            claim_sweep_bound(&active, 8, crate::ytdlp::meta_seq_snapshot).is_some(),
            "the preempting claim owns the sweep"
        );

        // A newer claim landing while the snapshot is taken must still
        // prevent the older claim from sweeping (snapshot before recheck).
        let racing = AtomicU64::new(5);
        let preempted = claim_sweep_bound(&racing, 5, || {
            racing.store(8, Ordering::SeqCst);
            42
        });
        assert!(
            preempted.is_none(),
            "a claim preempted during the snapshot must not sweep"
        );
    }

    /// RR-1/RR-2: the shared claim helper notes the request on the registry
    /// mirror and re-checks the bucket after the awaited sweep, so a request
    /// preempted during the sweep neither proceeds nor stays current.
    #[test]
    fn claim_request_and_sweep_notes_the_request_and_rechecks_after_the_sweep() {
        let src = include_str!("commands.rs").replace("\r\n", "\n");
        let body = src
            .split("\nasync fn claim_request_and_sweep(")
            .nth(1)
            .expect("claim_request_and_sweep present")
            .split("\n}\n")
            .next()
            .expect("claim_request_and_sweep body");
        let note_pos = body
            .find("children.note_active_request(platform, request_id);")
            .expect("the claim must publish the registry mirror");
        let snapshot_pos = body
            .find("crate::ytdlp::meta_seq_snapshot()")
            .expect("the sweep snapshot must be taken");
        let sweep_pos = body
            .find("kill_stale_resolves(children, Some(platform), Some(sweep_before)).await;")
            .expect("the sweep must be awaited");
        assert!(
            note_pos < snapshot_pos && snapshot_pos < sweep_pos,
            "the mirror must be published before the snapshot and the awaited sweep"
        );
        let after_sweep = &body[sweep_pos..];
        assert!(
            after_sweep.contains("is_resolve_current(active.load(Ordering::SeqCst), request_id)"),
            "a claim preempted during the await must be cancelled"
        );
    }

    /// RR-2: a request whose id is older than the bucket's active id must
    /// not claim, sweep, or cancel the newer request's registered child,
    /// regardless of task scheduling order.
    #[cfg(unix)]
    #[tokio::test]
    async fn stale_list_claim_cannot_sweep_a_newer_requests_child() {
        let children: crate::ytdlp::DownloadChildren =
            std::sync::Arc::new(crate::ytdlp::ChildRegistry::new());
        let active = AtomicU64::new(0);
        let seq = AtomicU64::new(0);
        let old_id = allocate_resolve_id(&seq);
        let new_id = allocate_resolve_id(&seq);
        assert!(old_id < new_id);
        // The newer request is polled first and owns the bucket.
        assert_eq!(
            claim_request_and_sweep(
                &children,
                &active,
                &seq,
                "youtube",
                Some(new_id),
                "列表请求已取消（有更新的请求）"
            )
            .await
            .unwrap(),
            new_id
        );
        // Advance META_SEQ (as a real child run would), then register the
        // newer request's child with a lower sequence: a stale claim that
        // wrongly swept before its own claim check would delete this entry,
        // so the survival assertion below can actually fail.
        let mut bump = tokio::process::Command::new("printf");
        bump.arg("x");
        crate::ytdlp::run_registered_output(
            &children,
            "test",
            bump,
            std::time::Duration::from_secs(5),
            crate::ytdlp::WAIT_EXIT_GRACE,
        )
        .await
        .unwrap();
        let child = tokio::process::Command::new("sleep")
            .arg("30")
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        crate::ytdlp::register_child(&children, "meta:list:youtube:0", 0, child).unwrap();
        assert!(
            crate::ytdlp::meta_seq_snapshot() > 0,
            "the sweep bound must be strictly above the registered seq"
        );

        let err = claim_request_and_sweep(
            &children,
            &active,
            &seq,
            "youtube",
            Some(old_id),
            "列表请求已取消（有更新的请求）",
        )
        .await
        .unwrap_err();
        assert!(
            matches!(
                err,
                AppError::Ipc {
                    kind: crate::error::ErrorKind::Cancelled,
                    ..
                }
            ),
            "a stale list claim must be cancelled, got: {err:?}"
        );
        assert_eq!(
            active.load(Ordering::SeqCst),
            new_id,
            "a late older claim must not lower the bucket"
        );
        assert!(
            children.lock().unwrap().contains_key("meta:list:youtube:0"),
            "a stale claim must not sweep the newer request's child"
        );
    }

    /// DR-2/DR-8: the list commands claim their own platform buckets before
    /// doing work, and the Bilibili space list gates its fallback on the same
    /// claim and hands the guard to the fallback child.
    #[test]
    fn list_and_space_commands_claim_their_platform_buckets_and_gate_the_fallback() {
        let src = include_str!("commands.rs").replace("\r\n", "\n");
        let body = |name: &str| {
            src.split(&format!("fn {name}("))
                .nth(1)
                .unwrap_or_else(|| panic!("{name} present"))
                .split("\n}\n")
                .next()
                .expect("function body")
        };
        for name in ["youtube_list_videos_impl", "youtube_list_playlists_impl"] {
            let body = body(name);
            assert!(
                body.contains("let active = &state.active_youtube_resolve_id;"),
                "{name} must use the YouTube resolve bucket"
            );
            assert!(
                body.contains("\"youtube\",") && body.contains("claim_request_and_sweep("),
                "{name} must claim through the shared helper on the YouTube platform"
            );
            assert!(
                body.contains("let is_current ="),
                "{name} must build the claim predicate for its fetch"
            );
            assert!(
                body.contains("&is_current,"),
                "{name} must pass the claim guard into the fetch"
            );
        }
        let space = body("space_list_videos");
        assert!(
            space.contains("let active = &state.active_resolve_id;"),
            "space_list_videos must use the Bilibili resolve bucket"
        );
        let claim_pos = space
            .find("claim_request_and_sweep(")
            .expect("space list must claim");
        let cookies_pos = space
            .find("usable_cookies()")
            .expect("space list reads cookies");
        assert!(
            claim_pos < cookies_pos,
            "the space list claim must precede its cookie snapshot and primary request"
        );
        assert!(
            space.contains("\"bilibili\","),
            "the space list must claim on the Bilibili platform name"
        );
        let gate_pos = space
            .find("if !is_current()")
            .expect("the fallback must be gated on the claim");
        let materialize_pos = space
            .find("materialize_cookies_file()")
            .expect("fallback materializes the jar");
        let fallback_pos = space.find("fetch_via_ytdlp(").expect("fallback invocation");
        assert!(
            gate_pos < materialize_pos && materialize_pos < fallback_pos,
            "the claim gate must precede materializing and spawning the fallback"
        );
        assert!(
            space.contains("&is_current,"),
            "the fallback child must receive the claim guard"
        );
        let space_rs = include_str!("space.rs").replace("\r\n", "\n");
        let fallback = space_rs
            .split("\npub async fn fetch_via_ytdlp(")
            .nth(1)
            .expect("space fetch_via_ytdlp present")
            .split("\n}\n")
            .next()
            .expect("fetch_via_ytdlp body");
        assert!(fallback.contains("run_registered_output_checked("));
        assert!(fallback.contains("Some(is_current)"));
    }

    /// DR-8: a playlist-page request carrying a stale id after a newer claim
    /// is cancelled without spawning anything.
    #[cfg(unix)]
    #[tokio::test]
    async fn stale_playlist_request_after_a_newer_claim_is_cancelled() {
        use std::os::unix::fs::PermissionsExt;
        let (root, mut state) =
            super::openable_roots_delete_tests::state_with_history(|_| Vec::new());
        let script = root.path().join("fake-yt-dlp");
        let deno = root.path().join("deno");
        std::fs::write(&deno, b"x").unwrap();
        std::fs::write(
            &script,
            "#!/bin/sh\nprintf '%s' '{\"title\":\"up\",\"uploader\":\"up\",\"entries\":[]}'\n",
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        state.ytdlp.yt_dlp_path = script;
        state.ytdlp.deno_path = Some(deno);
        let old_id = allocate_resolve_id(&state.resolve_seq);
        let new_id = allocate_resolve_id(&state.resolve_seq);

        let page = youtube_list_playlists_impl(
            &state,
            "https://www.youtube.com/@someone/playlists",
            1,
            Some(new_id),
        )
        .await
        .unwrap();
        assert!(page.items.is_empty());

        let late = youtube_list_playlists_impl(
            &state,
            "https://www.youtube.com/@someone/playlists",
            1,
            Some(old_id),
        )
        .await
        .unwrap_err();
        assert!(
            matches!(
                late,
                AppError::Ipc {
                    kind: crate::error::ErrorKind::Cancelled,
                    ..
                }
            ),
            "a stale playlist request must be cancelled: {late:?}"
        );
        assert!(state.downloads.child_registry().lock().unwrap().is_empty());
    }

    #[test]
    fn the_claim_sweep_rechecks_current_and_is_sequence_bounded() {
        let src = include_str!("commands.rs").replace("\r\n", "\n");
        let (before_sweep, after_sweep) = src
            .split_once("crate::ytdlp::kill_stale_resolves(")
            .expect("the stale-resolve sweep call is present");
        assert!(
            before_sweep.contains("claim_sweep_bound(active, request_id, || {")
                && before_sweep.contains("children.note_active_request(platform, request_id);")
                && before_sweep.contains("crate::ytdlp::meta_seq_snapshot()"),
            "the sweep must be armed by the post-claim recheck, noting the mirror before the snapshot"
        );
        let call_args = after_sweep
            .split(".await;")
            .next()
            .expect("the sweep call is awaited");
        assert!(
            call_args.contains("Some(sweep_before)"),
            "the production sweep must carry the claim-time sequence bound: {call_args}"
        );
    }

    /// Event contract: a cache-write failure must end the request in a
    /// `formats_failed` emission before the Err propagates. Returning Err with
    /// no event (the pre-fix `?`) left a card already rendered from a partial
    /// on its formats spinner forever: no error, no retry, download disabled.
    #[test]
    fn cache_write_failure_emits_formats_failed_before_err() {
        let emitted: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
        let result =
            finish_resolve_on_cache_write(Err(AppError::Message("db locked".into())), |message| {
                emitted.lock().unwrap().push(message.to_string())
            });
        assert!(result.is_err());
        assert_eq!(*emitted.lock().unwrap(), vec!["db locked".to_string()]);
    }

    /// Success must not fake a failure event; `complete` is emitted by the
    /// caller once every cache key is written.
    #[test]
    fn cache_write_success_emits_no_formats_failed() {
        let emitted: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
        let result = finish_resolve_on_cache_write(Ok(()), |message| {
            emitted.lock().unwrap().push(message.to_string())
        });
        assert!(result.is_ok());
        assert!(emitted.lock().unwrap().is_empty());
    }

    #[test]
    fn page_url_uses_one_based_bilibili_p() {
        let base = "https://www.bilibili.com/video/BV1xx";
        assert_eq!(page_url(base, 1), base);
        assert_eq!(
            page_url(base, 2),
            "https://www.bilibili.com/video/BV1xx?p=2"
        );
        assert_eq!(
            page_url("https://www.bilibili.com/video/BV1xx?p=9", 3),
            "https://www.bilibili.com/video/BV1xx?p=3"
        );
        assert_eq!(
            page_url("https://www.bilibili.com/video/BV1xx?p=2", 1),
            "https://www.bilibili.com/video/BV1xx"
        );
    }

    #[test]
    fn fallback_save_dir_joins_downloads_under_app_dir() {
        let app_dir = PathBuf::from("/tmp/videofetch-app-data");
        assert_eq!(fallback_save_dir(&app_dir), app_dir.join("downloads"));
    }

    #[test]
    fn ensure_playlist_index_appends_for_multi_page() {
        let t = "%(title)s [%(id)s].%(ext)s";
        assert_eq!(ensure_playlist_index_template(t, false), t);
        assert_eq!(
            ensure_playlist_index_template(t, true),
            "%(title)s [%(id)s] [P%(playlist_index)02d].%(ext)s"
        );
        let already = "%(title)s [P%(playlist_index)s].%(ext)s";
        assert_eq!(ensure_playlist_index_template(already, true), already);
        let title_only = "%(title)s.%(ext)s";
        assert_eq!(
            ensure_playlist_index_template(title_only, false),
            title_only
        );
        assert_eq!(
            ensure_playlist_index_template(title_only, true),
            "%(title)s [P%(playlist_index)02d].%(ext)s"
        );
    }

    /// A template that already names the page through a width or default form
    /// of the token is complete: appending a second marker would render the
    /// page twice and break the name the settings preview showed.
    #[test]
    fn ensure_playlist_index_keeps_every_form_of_the_token() {
        for already in [
            "%(playlist_index)03d_%(title)s.%(ext)s",
            "%(playlist_index|0)03d_%(title)s.%(ext)s",
            "%(title)s [%(playlist_index|unknown)s].%(ext)s",
            "%(title)s/%(playlist_index)02d.%(ext)s",
        ] {
            assert_eq!(
                ensure_playlist_index_template(already, true),
                already,
                "the token in {already} already names the page"
            );
        }
        // A literal mention outside a token is not a page marker.
        let literal = "%(title)s playlist_index.%(ext)s";
        assert_eq!(
            ensure_playlist_index_template(literal, true),
            "%(title)s playlist_index [P%(playlist_index)02d].%(ext)s"
        );
    }

    /// The appended token must be a form the page-index bake and the preview
    /// both render, or the delivered name and the prediction diverge again.
    #[test]
    fn ensure_playlist_index_token_bakes_to_the_predicted_name() {
        let template = ensure_playlist_index_template("%(title)s.%(ext)s", true);
        assert_eq!(template, "%(title)s [P%(playlist_index)02d].%(ext)s");
        let baked = naming::bake_page_index(&template, 12);
        assert_eq!(
            naming::preview_filename(&baked, "T", "BV1", "up", "mp4", 1),
            naming::preview_filename(&template, "T", "BV1", "up", "mp4", 12),
            "the baked template must predict the same name as the job template"
        );
        assert_eq!(
            naming::preview_filename(&template, "T", "BV1", "up", "mp4", 12),
            "T [P12].mp4"
        );
    }
}

/// A9 follow-up: history deletes are writes that shrink the openable set. A
/// deleted job's output directory is a root only because its row named it, so
/// once the row is gone the cached roots must drop it — the same
/// invalidate-on-write `save_settings` does, pinned here for both delete
/// command paths.
#[cfg(test)]
mod openable_roots_delete_tests {
    use super::*;
    use crate::db::Db;
    use crate::download::{ChannelProgressEmitter, Downloader};
    use crate::ytdlp::{ChildRegistry, ProgressUpdate};
    use async_trait::async_trait;
    use std::sync::Mutex;

    /// Never invoked: these tests insert terminal rows and delete them, so no
    /// runner ever starts.
    struct UnusedDownloader;

    #[async_trait]
    impl Downloader for UnusedDownloader {
        async fn run(
            &self,
            _job: &DownloadJob,
            _token: u64,
            _on_progress: Box<dyn Fn(ProgressUpdate) + Send>,
        ) -> Result<PathBuf, String> {
            panic!("no download may start in these tests");
        }
    }

    /// A finished history row: the kind whose output directory enters the
    /// openable roots through the history scan.
    fn finished_job(id: &str, output_path: &Path) -> DownloadJob {
        DownloadJob {
            uploader: String::new(),
            id: id.into(),
            url: format!("https://www.bilibili.com/video/{id}"),
            video_id: id.into(),
            page_index: 1,
            format_id: "80".into(),
            audio_format: None,
            title: "demo".into(),
            output_template: "%(title)s [%(id)s].%(ext)s".into(),
            status: JobStatus::Done,
            progress: 1.0,
            error: None,
            output_path: Some(output_path.to_string_lossy().into()),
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

    /// App state whose history holds the rows `make_jobs` builds from the
    /// temp root. The rows land in the DB before any runner could see them.
    pub(super) fn state_with_history(
        make_jobs: impl FnOnce(&Path) -> Vec<DownloadJob>,
    ) -> (tempfile::TempDir, AppState) {
        state_seeded(|root, db| {
            for job in make_jobs(root) {
                db.insert_job(&job).unwrap();
            }
        })
    }

    /// App state whose history `seed` fills through the raw `Db` (for rows
    /// that need more than `insert_job`, such as an exact-bytes record).
    fn state_seeded(seed: impl FnOnce(&Path, &Db)) -> (tempfile::TempDir, AppState) {
        let root = tempfile::tempdir().unwrap();
        let db = Db::open_with_outcome(&root.path().join("jobs.db"))
            .unwrap()
            .0;
        seed(root.path(), &db);
        let (emitter, _rx) = ChannelProgressEmitter::new();
        let settings = AppSettings {
            save_dir: root.path().join("save").to_string_lossy().into(),
            ..AppSettings::default()
        };
        let downloads = DownloadManager::new(
            db,
            settings.clone(),
            Arc::new(UnusedDownloader),
            Arc::new(emitter),
            Arc::new(ChildRegistry::new()),
            root.path().join("work"),
        )
        .unwrap();
        let settings_handle = downloads.settings_handle();
        let updater = crate::updater::UpdaterService::inert_test(Arc::clone(&settings_handle));
        let state = AppState {
            app_dir: root.path().to_path_buf(),
            auth: std::sync::Arc::new(AuthManager::new(root.path().join("cache"))),
            downloads,
            settings: settings_handle,
            updater,
            save_dir_notice: None,
            cookie_notice: None,
            db_notice: None,
            ytdlp: YtDlpConfig {
                yt_dlp_path: root.path().join("yt-dlp"),
                ffmpeg_path: None,
                deno_path: None,
            },
            platform: std::sync::Arc::new(crate::platform::BilibiliPlatform::new()),
            youtube_platform: std::sync::Arc::new(crate::platform::YoutubePlatform::new()),
            http_client: crate::test_http_client(),
            active_resolve_id: AtomicU64::new(0),
            resolve_seq: AtomicU64::new(0),
            active_youtube_resolve_id: AtomicU64::new(0),
            activity_log: crate::activity_log::ActivityLog::disabled(root.path().join("logs")),
            window_theme: Mutex::new(WindowTheme::System),
            openable_roots_cache: OpenableRootsCache::default(),
            recent_deleted_jobs: RecentDeletedJobs::new(),
        };
        (root, state)
    }

    /// One job whose output lands outside every other root: `elsewhere` is
    /// openable only while its history row exists.
    fn stray_output_job() -> (tempfile::TempDir, AppState) {
        state_with_history(|root| {
            let stray = root.join("elsewhere");
            std::fs::create_dir_all(&stray).unwrap();
            vec![finished_job("job-1", &stray.join("clip.mp4"))]
        })
    }

    #[tokio::test]
    async fn record_only_delete_then_restore_roundtrips_the_row() {
        let (_root, state) = state_with_history(|root| {
            let stray = root.join("elsewhere");
            std::fs::create_dir_all(&stray).unwrap();
            let mut job = finished_job("job-1", &stray.join("clip.mp4"));
            job.updated_at = Some("2026-12-15 11:04:04".into());
            vec![job]
        });
        delete_job_impl(&state, "job-1", false).await.unwrap();
        assert!(state.downloads.list().unwrap().is_empty());
        let restored = restore_deleted_job_impl(&state, "job-1").await.unwrap();
        assert_eq!(restored.id, "job-1");
        assert_eq!(
            restored.updated_at.as_deref(),
            Some("2026-12-15 11:04:04"),
            "undo must keep the original terminal timestamp so an old failure \
             cannot resurface as newly failed"
        );
        let rows = state.downloads.list().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, "job-1");
        assert_eq!(
            rows[0].updated_at.as_deref(),
            Some("2026-12-15 11:04:04"),
            "the restored row keeps updated_at in the database"
        );
        // Consumed: a second undo of the same id finds nothing.
        assert!(restore_deleted_job_impl(&state, "job-1").await.is_err());
    }

    /// The undo writes the exact-bytes record back after the re-insert; that
    /// write must not stamp `updated_at`, or an undone non-UTF-8 completion
    /// re-dates itself as the newest one while a UTF-8 twin keeps its time
    /// (the queue orders done rows by `updated_at`).
    #[tokio::test]
    async fn undo_restoring_an_exact_record_keeps_the_completion_time() {
        let (_root, state) = state_seeded(|_root, db| {
            let mut row = finished_job("exact-timed", Path::new("/save/melted.mp4"));
            row.updated_at = Some("2026-12-15 11:04:04".into());
            db.insert_job(&row).unwrap();
            db.restore_output_path_exact("exact-timed", b"/save/bad-\xff-name.mp4")
                .unwrap();
        });

        delete_job_impl(&state, "exact-timed", false).await.unwrap();
        restore_deleted_job_impl(&state, "exact-timed")
            .await
            .unwrap();

        let restored = state.downloads.find("exact-timed").unwrap().unwrap();
        assert_eq!(
            restored.updated_at.as_deref(),
            Some("2026-12-15 11:04:04"),
            "the record write-back must not re-date the completion"
        );
        assert!(
            state
                .downloads
                .recorded_exact_path_for("exact-timed")
                .is_some(),
            "the exact-bytes record must still be written back"
        );
    }

    #[tokio::test]
    async fn file_deletes_are_not_undoable() {
        let (_root, state) = stray_output_job();
        delete_job_impl(&state, "job-1", true).await.unwrap();
        assert!(
            restore_deleted_job_impl(&state, "job-1").await.is_err(),
            "a delete that removed the file must not leave an undo behind"
        );
    }

    /// A row whose output name is not UTF-8 can only carry its melted display
    /// string; the real path lives in the exact-bytes record, so the undo
    /// must carry that record or the restored row could neither open nor
    /// delete its own file. (APFS refuses invalid UTF-8 names, so the on-disk
    /// half uses a real file whose display string stands in for the melt.)
    #[cfg(unix)]
    #[tokio::test]
    async fn undo_restores_the_exact_output_path_record() {
        use std::os::unix::ffi::OsStrExt;
        let raw = b"/save/bad-\xff-name.mp4";
        let melted = String::from_utf8_lossy(raw).into_owned();
        let (root, state) = state_seeded(|root, db| {
            let file = root.join("save").join("real output.mp4");
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(&file, b"x").unwrap();

            let mut raw_row = finished_job("exact-raw", Path::new(&melted));
            raw_row.output_path = Some(melted.clone());
            db.insert_job(&raw_row).unwrap();
            db.set_output_path_exact("exact-raw", Some(raw)).unwrap();

            // The webview only ever carries the display string; the record
            // is what names the file on disk.
            let mut file_row = finished_job("exact-file", &file);
            file_row.output_path = Some("melted display.mp4".into());
            db.insert_job(&file_row).unwrap();
            db.set_output_path_exact("exact-file", Some(file.as_os_str().as_bytes()))
                .unwrap();
        });

        for id in ["exact-raw", "exact-file"] {
            delete_job_impl(&state, id, false).await.unwrap();
            restore_deleted_job_impl(&state, id).await.unwrap();
        }
        assert_eq!(state.downloads.list().unwrap().len(), 2);

        // The record's raw bytes survive the graveyard intact.
        let exact = state
            .downloads
            .recorded_exact_path(&melted)
            .expect("one restored row answers to the display")
            .expect("the restored row must keep its exact-bytes record");
        assert_eq!(exact.as_os_str().as_bytes(), &raw[..]);

        // Delete-with-file resolves the display string through the record.
        let real = root.path().join("save").join("real output.mp4");
        assert!(real.is_file(), "precondition: the output exists");
        state.downloads.delete("exact-file", true).await.unwrap();
        assert!(
            !real.exists(),
            "delete-with-file must remove the output the record names"
        );
    }

    #[tokio::test]
    async fn delete_job_invalidates_openable_roots_cache() {
        let (_root, state) = stray_output_job();
        let computes = std::cell::Cell::new(0usize);
        let compute = || {
            computes.set(computes.get() + 1);
            openable_roots(&state)
        };
        let before = state.openable_roots_cache.get_or_compute(compute);
        assert!(
            before.iter().any(|r| r.ends_with("elsewhere")),
            "precondition: the history row's directory is an openable root"
        );
        assert_eq!(computes.get(), 1);

        delete_job_impl(&state, "job-1", false).await.unwrap();

        let after = state.openable_roots_cache.get_or_compute(compute);
        assert_eq!(
            computes.get(),
            2,
            "delete_job must drop the cached roots so they recompute"
        );
        assert!(
            !after.iter().any(|r| r.ends_with("elsewhere")),
            "the deleted job's directory must leave the openable set"
        );
    }

    #[test]
    fn clear_finished_jobs_invalidates_openable_roots_cache() {
        let (_root, state) = stray_output_job();
        let computes = std::cell::Cell::new(0usize);
        let compute = || {
            computes.set(computes.get() + 1);
            openable_roots(&state)
        };
        let before = state.openable_roots_cache.get_or_compute(compute);
        assert!(
            before.iter().any(|r| r.ends_with("elsewhere")),
            "precondition: the history row's directory is an openable root"
        );
        assert_eq!(computes.get(), 1);

        clear_finished_jobs_impl(&state).unwrap();

        let after = state.openable_roots_cache.get_or_compute(compute);
        assert_eq!(
            computes.get(),
            2,
            "clear_finished_jobs must drop the cached roots so they recompute"
        );
        assert!(
            !after.iter().any(|r| r.ends_with("elsewhere")),
            "the cleared job's directory must leave the openable set"
        );
    }
}

#[cfg(test)]
mod detect_url_tests {
    use super::*;

    fn classify(url: &str) -> models::UrlKind {
        crate::platform::BilibiliPlatform::new().classify_url(url)
    }

    #[test]
    fn detect_url_classifies_three_kinds() {
        assert_eq!(
            classify("https://space.bilibili.com/470995011?spm_id_from=x"),
            models::UrlKind::Space { mid: 470995011 }
        );
        assert_eq!(
            classify("https://www.bilibili.com/video/BV1xx411c7mD"),
            models::UrlKind::Video
        );
        assert_eq!(
            classify("https://example.com/nope"),
            models::UrlKind::Unknown
        );
    }

    #[test]
    fn detect_url_invalid_space_mid() {
        assert_eq!(
            classify("https://space.bilibili.com/abc"),
            models::UrlKind::InvalidSpace
        );
        assert_eq!(
            classify("https://space.bilibili.com/"),
            models::UrlKind::InvalidSpace
        );
        assert_eq!(
            classify("https://space.bilibili.com/470995011/video"),
            models::UrlKind::Space { mid: 470995011 }
        );
    }
}

#[cfg(test)]
mod space_batch_tests {
    use super::*;
    use crate::download::EnqueueKind;

    #[test]
    fn record_batch_outcome_counts_kinds() {
        let mut r = models::BatchEnqueueResult {
            enqueued: 0,
            skipped_existing: 0,
            skipped_active: 0,
            failed: Vec::new(),
        };
        record_batch_outcome(&mut r, EnqueueKind::Enqueued);
        record_batch_outcome(&mut r, EnqueueKind::AlreadyExists);
        record_batch_outcome(&mut r, EnqueueKind::DuplicateActive);
        record_batch_outcome(&mut r, EnqueueKind::Enqueued);
        assert_eq!(r.enqueued, 2);
        assert_eq!(r.skipped_existing, 1);
        assert_eq!(r.skipped_active, 1);
        assert!(r.failed.is_empty());
    }

    #[test]
    fn bilibili_batch_args_validation() {
        let items = |n: usize| {
            (0..n)
                .map(|i| models::BatchEnqueueItem {
                    bvid: format!("BV{i}"),
                    title: "t".into(),
                    cover: None,
                    duration_secs: None,
                    uploader: None,
                })
                .collect::<Vec<_>>()
        };
        assert!(validate_bilibili_batch_args(&items(1), "vh1080", None).is_ok());
        assert!(validate_bilibili_batch_args(&items(1), "bestvideo+bestaudio/best", None).is_ok());
        assert!(validate_bilibili_batch_args(&items(1), "worstvideo", None).is_err());
        assert!(validate_bilibili_batch_args(&items(0), "vh1080", None).is_err());
        assert!(validate_bilibili_batch_args(&items(1), "bestaudio", None).is_err());
        assert!(validate_bilibili_batch_args(&items(1), "bestaudio", Some("flac")).is_ok());
        assert!(
            validate_bilibili_batch_args(&items(1), "bestaudio[abr<=192]", Some("flac")).is_err()
        );
        assert_eq!(MAX_BILIBILI_BATCH_ITEMS, 500);
        assert!(
            validate_bilibili_batch_args(&items(MAX_BILIBILI_BATCH_ITEMS), "vh1080", None).is_ok()
        );
        let cap =
            validate_bilibili_batch_args(&items(MAX_BILIBILI_BATCH_ITEMS + 1), "vh1080", None)
                .unwrap_err()
                .to_string();
        assert_eq!(cap, "一次最多批量下载 500 个视频");
    }

    #[test]
    fn batch_rejects_bad_audio_format_values() {
        assert!(normalize_audio_format(Some("flac".into())).is_ok());
        assert!(normalize_audio_format(Some("ogg".into())).is_err());
    }

    /// Older callers omit `uploader`; serde must default it to the empty
    /// string and the batch job must fall back to that empty expansion
    /// instead of failing to deserialize.
    #[test]
    fn batch_item_uploader_defaults_to_empty_when_absent() {
        let args: BilibiliBatchArgs = serde_json::from_value(serde_json::json!({
            "items": [{ "bvid": "BV1xx", "title": "demo" }],
            "format_id": "80",
        }))
        .unwrap();
        assert_eq!(args.uploader, "");
        let job = batch_item_to_job(&args, &args.items[0], &None, "%(title)s [%(id)s].%(ext)s");
        assert_eq!(job.uploader, "");
    }

    /// Per-item uploaders (favorites/Watch Later can mix creators) take
    /// precedence; blank/missing items fall back to the batch args uploader,
    /// and both empty stays the empty-string expansion.
    #[test]
    fn batch_item_uploader_prefers_item_then_args_and_trims() {
        let args: BilibiliBatchArgs = serde_json::from_value(serde_json::json!({
            "items": [{ "bvid": "BV1xx", "title": "demo", "uploader": "  Item UP  " }],
            "format_id": "80",
            "uploader": "Args UP",
        }))
        .unwrap();
        assert_eq!(args.items[0].uploader.as_deref(), Some("  Item UP  "));
        assert_eq!(effective_batch_uploader(&args, &args.items[0]), "Item UP");
        let job = batch_item_to_job(
            &args,
            &args.items[0],
            &None,
            "%(uploader)s/%(title)s [%(id)s].%(ext)s",
        );
        assert_eq!(job.uploader, "Item UP");

        let blank_item: BilibiliBatchArgs = serde_json::from_value(serde_json::json!({
            "items": [{ "bvid": "BV1xx", "title": "demo", "uploader": "   " }],
            "format_id": "80",
            "uploader": "  Args UP  ",
        }))
        .unwrap();
        assert_eq!(
            effective_batch_uploader(&blank_item, &blank_item.items[0]),
            "Args UP"
        );
        let job = batch_item_to_job(
            &blank_item,
            &blank_item.items[0],
            &None,
            "%(uploader)s/%(title)s [%(id)s].%(ext)s",
        );
        assert_eq!(job.uploader, "Args UP");

        let both_blank: BilibiliBatchArgs = serde_json::from_value(serde_json::json!({
            "items": [{ "bvid": "BV1xx", "title": "demo" }],
            "format_id": "80",
            "uploader": "  ",
        }))
        .unwrap();
        assert_eq!(
            effective_batch_uploader(&both_blank, &both_blank.items[0]),
            ""
        );
        assert!(both_blank.items[0].uploader.is_none());
    }

    /// The supplied uploader must reach the job so the skip-existing
    /// prediction expands `%(uploader)s` like the single-video path.
    #[test]
    fn batch_item_job_carries_the_supplied_uploader() {
        let args: BilibiliBatchArgs = serde_json::from_value(serde_json::json!({
            "items": [{ "bvid": "BV1xx", "title": "demo" }],
            "format_id": "80",
            "uploader": "up",
        }))
        .unwrap();
        let job = batch_item_to_job(
            &args,
            &args.items[0],
            &None,
            "%(uploader)s/%(title)s [%(id)s].%(ext)s",
        );
        assert_eq!(job.uploader, "up");
    }

    fn enqueue_args(video_id: &str, pages: Vec<u32>) -> EnqueueArgs {
        EnqueueArgs {
            url: format!("https://www.bilibili.com/video/{video_id}"),
            video_id: video_id.to_string(),
            title: "合集".into(),
            page_indexes: pages,
            format_id: "80".into(),
            audio_format: None,
            output_template: None,
            save_as_copy: false,
            uploader: "up".into(),
            thumbnail_url: None,
            duration_secs: None,
        }
    }

    #[tokio::test]
    async fn enqueue_download_multi_page_rows_share_one_batch_id() {
        let (_root, state) = super::openable_roots_delete_tests::state_with_history(|_| Vec::new());
        let last = enqueue_download_impl(&state, enqueue_args("BV1xx411c7mD", vec![1, 2, 3]))
            .await
            .unwrap();
        let batch_id = last
            .batch_id
            .clone()
            .expect("multi-P must carry a batch id");
        let rows = state.downloads.list().unwrap();
        assert_eq!(rows.len(), 3);
        for row in &rows {
            assert_eq!(row.batch_id.as_deref(), Some(batch_id.as_str()));
            assert_eq!(row.platform, "bilibili");
        }
    }

    #[tokio::test]
    async fn enqueue_download_single_page_has_no_batch_id() {
        let (_root, state) = super::openable_roots_delete_tests::state_with_history(|_| Vec::new());
        let job = enqueue_download_impl(&state, enqueue_args("BV1xx411c7mD", vec![1]))
            .await
            .unwrap();
        assert!(job.batch_id.is_none(), "a single page stays standalone");
        assert_eq!(job.platform, "bilibili");
        let rows = state.downloads.list().unwrap();
        assert_eq!(rows.len(), 1);
        assert!(rows[0].batch_id.is_none());
    }

    #[tokio::test]
    async fn enqueue_youtube_canonicalizes_single_video_and_sets_platform() {
        let (_root, state) = super::openable_roots_delete_tests::state_with_history(|_| Vec::new());
        let mut args = enqueue_args("dQw4w9WgXcQ", vec![1]);
        args.url = "https://youtu.be/dQw4w9WgXcQ?t=42&list=PL1".into();
        args.format_id = "299+bestaudio[ext=m4a]/299+bestaudio/best".into();
        let job = enqueue_download_impl(&state, args).await.unwrap();
        assert_eq!(job.platform, "youtube");
        assert_eq!(job.url, "https://www.youtube.com/watch?v=dQw4w9WgXcQ");
        assert!(job.batch_id.is_none());
    }

    #[tokio::test]
    async fn enqueue_youtube_rejects_multi_page_and_flac() {
        let (_root, state) = super::openable_roots_delete_tests::state_with_history(|_| Vec::new());
        let mut multi = enqueue_args("dQw4w9WgXcQ", vec![1, 2]);
        multi.url = "https://www.youtube.com/watch?v=dQw4w9WgXcQ".into();
        let err = enqueue_download_impl(&state, multi).await.unwrap_err();
        assert!(err.to_string().contains("单页"), "got: {err}");

        let mut flac = enqueue_args("dQw4w9WgXcQ", vec![1]);
        flac.url = "https://www.youtube.com/watch?v=dQw4w9WgXcQ".into();
        flac.format_id = "bestaudio".into();
        flac.audio_format = Some("flac".into());
        let err = enqueue_download_impl(&state, flac).await.unwrap_err();
        assert!(err.to_string().contains("没有 Hi-Res"), "got: {err}");
    }

    #[tokio::test]
    async fn enqueue_youtube_rejects_mismatched_video_id() {
        let (_root, state) = super::openable_roots_delete_tests::state_with_history(|_| Vec::new());
        let mut args = enqueue_args("wrongid1234", vec![1]);
        args.url = "https://www.youtube.com/watch?v=dQw4w9WgXcQ".into();
        let err = enqueue_download_impl(&state, args).await.unwrap_err();
        assert!(err.to_string().contains("不匹配"), "got: {err}");
    }

    /// The BV id keys dedup, skip-existing and the row while yt-dlp downloads
    /// the URL, so a Bilibili pair that disagrees is refused like YouTube's.
    #[tokio::test]
    async fn enqueue_bilibili_rejects_mismatched_video_id() {
        let (_root, state) = super::openable_roots_delete_tests::state_with_history(|_| Vec::new());
        let mut args = enqueue_args("BV1yy411c7mE", vec![1]);
        args.url = "https://www.bilibili.com/video/BV1xx411c7mD?p=2".into();
        let err = enqueue_download_impl(&state, args).await.unwrap_err();
        assert!(err.to_string().contains("不匹配"), "got: {err}");
        assert!(
            state.downloads.list().unwrap().is_empty(),
            "a refused pair must not leave a row"
        );
    }

    /// A b23.tv short link carries no BV id before yt-dlp resolves it, so
    /// the frontend's id stays the only key there; an agreeing pair passes.
    #[tokio::test]
    async fn enqueue_bilibili_short_link_keeps_the_supplied_video_id() {
        let (_root, state) = super::openable_roots_delete_tests::state_with_history(|_| Vec::new());
        let mut args = enqueue_args("BV1xx411c7mD", vec![1]);
        args.url = "https://b23.tv/abcdef".into();
        let job = enqueue_download_impl(&state, args).await.unwrap();
        assert_eq!(job.video_id, "BV1xx411c7mD");

        let (_root, state) = super::openable_roots_delete_tests::state_with_history(|_| Vec::new());
        let job = enqueue_download_impl(&state, enqueue_args("BV1xx411c7mD", vec![2]))
            .await
            .unwrap();
        assert_eq!(
            job.video_id, "BV1xx411c7mD",
            "an agreeing pair is keyed by the BV id"
        );
    }

    /// The link's BV id is the authoritative key: a direct BV link enqueued
    /// with an empty payload id must not persist an empty key, and a link that
    /// carries no BV id (b23.tv, before yt-dlp resolves it) has no key at all
    /// without a supplied one.
    #[tokio::test]
    async fn enqueue_bilibili_derives_the_id_from_the_link_and_refuses_an_id_less_pair() {
        let (_root, state) = super::openable_roots_delete_tests::state_with_history(|_| Vec::new());
        let mut args = enqueue_args("BV1xx411c7mD", vec![1]);
        args.video_id = String::new();
        let job = enqueue_download_impl(&state, args).await.unwrap();
        assert_eq!(
            job.video_id, "BV1xx411c7mD",
            "the link's BV id keys the row"
        );

        let (_root, state) = super::openable_roots_delete_tests::state_with_history(|_| Vec::new());
        let mut args = enqueue_args("BV1xx411c7mD", vec![1]);
        args.video_id = String::new();
        args.url = "https://b23.tv/abcdef".into();
        let err = enqueue_download_impl(&state, args).await.unwrap_err();
        assert!(err.to_string().contains("缺少视频 ID"), "got: {err}");
        assert!(
            state.downloads.list().unwrap().is_empty(),
            "a keyless pair must not leave a row"
        );
    }

    fn conflict_args(url: &str, video_id: &str) -> CheckConflictArgs {
        CheckConflictArgs {
            video_id: video_id.into(),
            page_indexes: vec![1],
            format_id: "80".into(),
            audio_format: None,
            title: "合集".into(),
            uploader: "up".into(),
            platform: Some("bilibili".into()),
            url: Some(url.into()),
        }
    }

    /// The id predicts every conflict below, so the check refuses the same
    /// pairs enqueue refuses instead of predicting from the payload's id.
    #[tokio::test]
    async fn check_download_conflict_refuses_a_mismatched_or_keyless_bilibili_pair() {
        let (_root, state) = super::openable_roots_delete_tests::state_with_history(|_| Vec::new());
        let err = check_download_conflict_impl(
            &state,
            conflict_args(
                "https://www.bilibili.com/video/BV1xx411c7mD",
                "BV1yy411c7mE",
            ),
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("不匹配"), "got: {err}");

        let err = check_download_conflict_impl(&state, conflict_args("https://b23.tv/abcdef", ""))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("缺少视频 ID"), "got: {err}");
    }

    /// The BV shape is exact and case-sensitive wherever the id comes from,
    /// and the supplied-id fallback is legitimate only for a b23.tv short
    /// link, an av page or a legacy payload without a URL. Any other URL must
    /// carry the BV id itself: a malformed or lowercase `bv` path and the
    /// home page are refused instead of keying the job on an id that is not
    /// one.
    ///
    /// Value: protects=the BV-shape check and the fallback's scope in
    /// resolve_bilibili_video_id; fails_when=the fallback accepts any
    /// non-empty id for a URL without a BV id (AV, home page, lowercase) or
    /// the loose path extraction keys the job on `BV1`; why_new=the tests
    /// above cover only a valid BV id and a b23.tv link; seam=none
    #[test]
    fn bilibili_video_id_requires_the_bv_shape_wherever_it_comes_from() {
        let resolve = resolve_bilibili_video_id;
        // A malformed id in the path is refused, never derived as the key.
        for (url, id) in [
            ("https://www.bilibili.com/video/BV1", ""),
            ("https://www.bilibili.com/video/BV1xx411c7m", "BV1xx411c7m"),
            ("https://www.bilibili.com/video/BV1xx411c7mDX", ""),
        ] {
            let err = resolve(Some(url), id).unwrap_err();
            assert!(err.to_string().contains("有效的视频链接"), "{url}: {err}");
        }
        // Lowercase is refused, not rewritten: Bilibili serves no `bv` page.
        let err = resolve(
            Some("https://www.bilibili.com/video/bv1xx411c7mD"),
            "BV1xx411c7mD",
        )
        .unwrap_err();
        assert!(err.to_string().contains("有效的视频链接"), "{err}");
        let err = resolve(Some("https://b23.tv/abcdef"), "bv1xx411c7md").unwrap_err();
        assert!(err.to_string().contains("视频 ID 无效"), "{err}");
        // The home page names no video: a well-formed stale id cannot key it.
        let err = resolve(Some("https://www.bilibili.com/"), "BV1xx411c7mD").unwrap_err();
        assert!(err.to_string().contains("有效的视频链接"), "{err}");
        // Only the video paths count as an av page: an `av…` segment on a
        // list page is not a single video, and a bare b23.tv host is not a
        // share link either.
        for url in [
            "https://www.bilibili.com/list/av1",
            "https://b23.tv/",
            "https://www.bilibili.com/video/av170001/extra",
        ] {
            let err = resolve(Some(url), "BV1xx411c7mD").unwrap_err();
            assert!(err.to_string().contains("有效的视频链接"), "{url}: {err}");
        }
        // An av page is a single video whose BV id the resolve supplies.
        assert_eq!(
            resolve(Some("https://www.bilibili.com/av170001"), "BV1xx411c7mD").unwrap(),
            "BV1xx411c7mD"
        );
        assert_eq!(
            resolve(
                Some("https://www.bilibili.com/video/av170001/"),
                "BV1xx411c7mD"
            )
            .unwrap(),
            "BV1xx411c7mD"
        );
        assert_eq!(
            resolve(
                Some("https://www.bilibili.com/video/av170001"),
                "BV1xx411c7mD"
            )
            .unwrap(),
            "BV1xx411c7mD"
        );
        let err = resolve(Some("https://www.bilibili.com/video/av170001"), "av170001").unwrap_err();
        assert!(err.to_string().contains("视频 ID 无效"), "{err}");
        let err = resolve(Some("https://www.bilibili.com/video/av170001"), "").unwrap_err();
        assert!(err.to_string().contains("缺少视频 ID"), "{err}");
        // A b23.tv share code that looks like a BV id is not one: the
        // supplied id stays the key and is not cross-checked against the code.
        assert_eq!(
            resolve(Some("https://b23.tv/BV1GJ411x7h7"), "BV1xx411c7mD").unwrap(),
            "BV1xx411c7mD"
        );
        let err = resolve(Some("https://b23.tv/abcdef"), "not-a-bvid").unwrap_err();
        assert!(err.to_string().contains("视频 ID 无效"), "{err}");
        // A legacy conflict payload carries no URL: the id must still be a BV id.
        assert_eq!(resolve(None, "BV1xx411c7mD").unwrap(), "BV1xx411c7mD");
        let err = resolve(None, "BV1").unwrap_err();
        assert!(err.to_string().contains("视频 ID 无效"), "{err}");
        let err = resolve(None, "").unwrap_err();
        assert!(err.to_string().contains("缺少视频 ID"), "{err}");
    }

    /// Through the commands: a malformed BV path, a lowercase bv path and the
    /// home page are refused at enqueue and at the conflict check, and the
    /// refused enqueue leaves no row; an av page is keyed by the supplied BV
    /// id and refuses an `av` number as that id.
    #[tokio::test]
    async fn enqueue_and_conflict_refuse_bilibili_urls_that_name_no_video() {
        let (_root, state) = super::openable_roots_delete_tests::state_with_history(|_| Vec::new());
        for (url, id) in [
            ("https://www.bilibili.com/video/BV1", ""),
            (
                "https://www.bilibili.com/video/bv1xx411c7mD",
                "BV1xx411c7mD",
            ),
            ("https://www.bilibili.com/", "BV1xx411c7mD"),
        ] {
            let mut args = enqueue_args("BV1xx411c7mD", vec![1]);
            args.url = url.into();
            args.video_id = id.into();
            let err = enqueue_download_impl(&state, args).await.unwrap_err();
            assert!(err.to_string().contains("有效的视频链接"), "{url}: {err}");
            let err = check_download_conflict_impl(&state, conflict_args(url, id))
                .await
                .unwrap_err();
            assert!(err.to_string().contains("有效的视频链接"), "{url}: {err}");
        }
        assert!(
            state.downloads.list().unwrap().is_empty(),
            "a refused URL must not leave a row"
        );

        let mut args = enqueue_args("av170001", vec![1]);
        args.url = "https://www.bilibili.com/video/av170001".into();
        let err = enqueue_download_impl(&state, args).await.unwrap_err();
        assert!(err.to_string().contains("视频 ID 无效"), "{err}");

        let mut args = enqueue_args("BV1xx411c7mD", vec![1]);
        args.url = "https://www.bilibili.com/video/av170001".into();
        let job = enqueue_download_impl(&state, args).await.unwrap();
        assert_eq!(job.video_id, "BV1xx411c7mD");
        assert_eq!(job.url, "https://www.bilibili.com/video/av170001");
    }

    /// An empty payload id with a direct BV link is keyed by the link's BV id,
    /// so the prediction still sees that video's queue row. The row is seeded
    /// directly: an enqueued one is picked up by a runner on another thread
    /// and could already be terminal when the check reads it.
    #[tokio::test]
    async fn check_download_conflict_derives_the_id_from_the_link() {
        let queued: DownloadJob = serde_json::from_value(serde_json::json!({
            "id": "queued",
            "url": "https://www.bilibili.com/video/BV1xx411c7mD",
            "video_id": "BV1xx411c7mD",
            "page_index": 1,
            "format_id": "80",
            "title": "合集",
            "output_template": "%(title)s [%(id)s].%(ext)s",
            "status": "pending",
            "progress": 0.0,
            "error": null,
            "output_path": null
        }))
        .unwrap();
        let (_root, state) =
            super::openable_roots_delete_tests::state_with_history(|_| vec![queued]);
        let conflict = check_download_conflict_impl(
            &state,
            conflict_args("https://www.bilibili.com/video/BV1xx411c7mD", ""),
        )
        .await
        .unwrap();
        assert!(
            conflict.downloading,
            "the link's BV id must predict against the queued row"
        );
    }

    /// The failure details render the per-item text verbatim, so a raw SQLite cause
    /// must arrive mapped to the same Chinese copy a thrown error gets.
    #[tokio::test]
    async fn bilibili_batch_failures_carry_the_mapped_user_copy() {
        let (root, state) = super::openable_roots_delete_tests::state_with_history(|_| Vec::new());
        // Hold the write lock from a second connection: the item's first DB
        // statement fails with SQLITE_BUSY once the 5 s busy timeout rusqlite
        // arms on open expires.
        let blocker = rusqlite::Connection::open(root.path().join("jobs.db")).unwrap();
        blocker.execute_batch("BEGIN EXCLUSIVE").unwrap();
        let args: BilibiliBatchArgs = serde_json::from_value(serde_json::json!({
            "format_id": "vh1080",
            "uploader": "up",
            "items": [{ "bvid": "BV1xx411c7mD", "title": "demo" }]
        }))
        .unwrap();
        let result = bilibili_enqueue_batch_impl(&state, args).await.unwrap();
        blocker.execute_batch("ROLLBACK").unwrap();
        assert_eq!(result.enqueued, 0);
        assert_eq!(result.failed.len(), 1);
        let failure = &result.failed[0];
        assert!(
            failure.error.starts_with("数据库错误"),
            "a raw SQLite message leaked into 失败明细: {}",
            failure.error
        );
    }

    /// The YouTube loop renders the same verbatim field and must use the
    /// same mapping; the behaviour is pinned by the lock test below, and this
    /// source pin guards the call site against a third loop regressing.
    #[test]
    fn youtube_batch_failures_use_the_mapped_user_copy() {
        let src = include_str!("commands.rs").replace("\r\n", "\n");
        let needle = ["error: e.", "user_message(),"].concat();
        assert_eq!(
            src.matches(&needle).count(),
            2,
            "both batch loops must map per-item failures to user copy"
        );
        let raw = ["error: e.", "to_string(),"].concat();
        assert!(
            !src.contains(&raw),
            "no batch loop may hand a raw Display string to the UI"
        );
    }

    /// Same injection as the Bilibili lock test: the write lock held by a
    /// second connection makes the item's first DB statement fail busy, and
    /// the rendered failure must be the mapped copy, not the raw SQLite text.
    #[tokio::test]
    async fn youtube_batch_failures_carry_the_mapped_user_copy() {
        let (root, state) = super::openable_roots_delete_tests::state_with_history(|_| Vec::new());
        let blocker = rusqlite::Connection::open(root.path().join("jobs.db")).unwrap();
        blocker.execute_batch("BEGIN EXCLUSIVE").unwrap();
        let args: YoutubeBatchArgs = serde_json::from_value(serde_json::json!({
            "format_id": "vh1080",
            "uploader": "List Owner",
            "items": [{ "video_id": "dQw4w9WgXcQ", "title": "demo" }]
        }))
        .unwrap();
        let result = youtube_enqueue_batch_impl(&state, args).await.unwrap();
        blocker.execute_batch("ROLLBACK").unwrap();
        assert_eq!(result.enqueued, 0);
        assert_eq!(result.failed.len(), 1);
        let failure = &result.failed[0];
        assert_eq!(failure.video_id, "dQw4w9WgXcQ");
        assert!(
            failure.error.starts_with("数据库错误"),
            "a raw SQLite message leaked into 失败明细: {}",
            failure.error
        );
    }

    #[tokio::test]
    async fn bilibili_enqueue_batch_shares_one_batch_id_across_enqueued_rows_only() {
        let (_root, state) = super::openable_roots_delete_tests::state_with_history(|_| Vec::new());
        let args: BilibiliBatchArgs = serde_json::from_value(serde_json::json!({
            "format_id": "vh1080",
            "uploader": "up",
            "items": [
                { "bvid": "BV1xx411c7mD", "title": "视频一" },
                { "bvid": "not-a-bvid", "title": "坏项" },
                { "bvid": "BV1yy411c7mE", "title": "视频二" }
            ]
        }))
        .unwrap();
        let result = bilibili_enqueue_batch_impl(&state, args).await.unwrap();
        assert_eq!(result.enqueued, 2);
        assert_eq!(result.failed.len(), 1, "invalid bvid is rejected");

        let rows = state.downloads.list().unwrap();
        assert_eq!(rows.len(), 2, "failed items never reach the DB");
        let batch = rows[0]
            .batch_id
            .clone()
            .expect("space rows carry a batch id");
        assert!(batch.starts_with("batch-"));
        for row in &rows {
            assert_eq!(row.batch_id.as_deref(), Some(batch.as_str()));
            assert_eq!(row.platform, "bilibili");
        }
    }

    #[tokio::test]
    async fn bilibili_enqueue_batch_rejects_missing_uploader_with_uploader_template() {
        let (_root, state) = super::openable_roots_delete_tests::state_with_history(|_| Vec::new());
        state.settings.lock().unwrap().filename_template =
            "%(uploader)s/%(title)s [%(id)s].%(ext)s".into();
        let args: BilibiliBatchArgs = serde_json::from_value(serde_json::json!({
            "format_id": "vh1080",
            "uploader": "",
            "items": [{ "bvid": "BV1xx411c7mD", "title": "demo" }],
        }))
        .unwrap();
        let result = bilibili_enqueue_batch_impl(&state, args).await.unwrap();
        assert_eq!(result.enqueued, 0);
        assert_eq!(result.failed.len(), 1);
        assert!(result.failed[0].error.contains("UP 主信息"));
        assert!(state.downloads.list().unwrap().is_empty());
    }

    #[tokio::test]
    async fn mixed_uploader_batch_writes_each_jobs_uploader_with_args_fallback() {
        let (_root, state) = super::openable_roots_delete_tests::state_with_history(|_| Vec::new());
        let args: BilibiliBatchArgs = serde_json::from_value(serde_json::json!({
            "format_id": "vh1080",
            "uploader": "Space Owner",
            "items": [
                { "bvid": "BV1xx411c7mD", "title": "视频一", "uploader": "UP A" },
                { "bvid": "BV1yy411c7mE", "title": "视频二", "uploader": "   " },
                { "bvid": "BV1zz411c7mF", "title": "视频三" }
            ]
        }))
        .unwrap();
        let result = bilibili_enqueue_batch_impl(&state, args).await.unwrap();
        assert_eq!(result.enqueued, 3);
        let rows = state.downloads.list().unwrap();
        let uploader_for = |video_id: &str| {
            rows.iter()
                .find(|row| row.video_id == video_id)
                .unwrap()
                .uploader
                .as_str()
        };
        assert_eq!(uploader_for("BV1xx411c7mD"), "UP A");
        assert_eq!(uploader_for("BV1yy411c7mE"), "Space Owner");
        assert_eq!(uploader_for("BV1zz411c7mF"), "Space Owner");
    }

    #[test]
    fn multi_page_enqueues_mint_one_batch_id_and_singles_none() {
        assert!(batch_id_for_pages(1).is_none());
        let a = batch_id_for_pages(2).expect("multi-P must mint a batch id");
        let b = batch_id_for_pages(3).expect("multi-P must mint a batch id");
        assert!(a.starts_with("batch-"));
        assert_ne!(a, b, "each enqueue call mints its own batch id");
    }

    #[test]
    fn bilibili_batch_id_encodes_the_source_feature_prefix() {
        assert!(bilibili_batch_id(None).starts_with("batch-space-"));
        assert!(bilibili_batch_id(Some("space")).starts_with("batch-space-"));
        assert!(bilibili_batch_id(Some("favorites")).starts_with("batch-favorites-"));
        assert!(bilibili_batch_id(Some("watchlater")).starts_with("batch-watchlater-"));
        assert!(bilibili_batch_id(Some("unknown")).starts_with("batch-space-"));
    }

    #[test]
    fn batch_item_job_is_bilibili_and_waits_for_the_batch_id() {
        let args: BilibiliBatchArgs = serde_json::from_value(serde_json::json!({
            "items": [{ "bvid": "BV1xx", "title": "demo" }],
            "format_id": "80",
        }))
        .unwrap();
        let job = batch_item_to_job(&args, &args.items[0], &None, "%(title)s [%(id)s].%(ext)s");
        assert_eq!(job.platform, "bilibili");
        assert!(
            job.batch_id.is_none(),
            "bilibili_enqueue_batch assigns the shared batch id"
        );
    }

    #[test]
    fn youtube_batch_args_validation() {
        let items = vec![models::YoutubeBatchItem {
            video_id: "dQw4w9WgXcQ".into(),
            title: "t".into(),
            cover: None,
            duration_secs: None,
            uploader: None,
        }];
        assert!(validate_youtube_batch_args(&items, "vh1080", None).is_ok());
        assert!(validate_youtube_batch_args(&items, "bestvideo+bestaudio/best", None).is_ok());
        assert!(validate_youtube_batch_args(&items, "vh720", None).is_ok());
        assert!(validate_youtube_batch_args(&items, "vh480", None).is_ok());
        assert!(validate_youtube_batch_args(&items, "bestaudio", Some("m4a")).is_ok());
        assert!(validate_youtube_batch_args(&items, "bestaudio", Some("mp3")).is_ok());
        assert!(validate_youtube_batch_args(&items, "worstvideo", None).is_err());
        assert!(validate_youtube_batch_args(&[], "vh1080", None).is_err());
        assert!(validate_youtube_batch_args(&items, "bestaudio", None).is_err());
        let flac = validate_youtube_batch_args(&items, "bestaudio", Some("flac"))
            .unwrap_err()
            .to_string();
        assert!(flac.contains("没有 Hi-Res"), "got: {flac}");
        let video_flac = validate_youtube_batch_args(&items, "vh1080", Some("flac"))
            .unwrap_err()
            .to_string();
        assert!(video_flac.contains("没有 Hi-Res"), "got: {video_flac}");
        assert!(validate_youtube_batch_args(&items, "vh1080", Some("m4a")).is_err());
        let at_cap = vec![items[0].clone(); 500];
        assert_eq!(MAX_YOUTUBE_BATCH_ITEMS, 500);
        assert!(validate_youtube_batch_args(&at_cap, "vh1080", None).is_ok());
        let many = vec![items[0].clone(); 501];
        let cap = validate_youtube_batch_args(&many, "vh1080", None)
            .unwrap_err()
            .to_string();
        assert!(cap.contains("最多批量下载"), "got: {cap}");
    }

    #[test]
    fn record_youtube_batch_outcome_counts_kinds() {
        let mut r = models::YoutubeBatchEnqueueResult {
            enqueued: 0,
            skipped_existing: 0,
            skipped_active: 0,
            failed: Vec::new(),
        };
        record_youtube_batch_outcome(&mut r, EnqueueKind::Enqueued);
        record_youtube_batch_outcome(&mut r, EnqueueKind::AlreadyExists);
        record_youtube_batch_outcome(&mut r, EnqueueKind::DuplicateActive);
        record_youtube_batch_outcome(&mut r, EnqueueKind::Enqueued);
        assert_eq!(r.enqueued, 2);
        assert_eq!(r.skipped_existing, 1);
        assert_eq!(r.skipped_active, 1);
    }

    #[tokio::test]
    async fn youtube_enqueue_batch_shares_batch_id_and_reports_invalid_items() {
        let (_root, state) = super::openable_roots_delete_tests::state_with_history(|_| Vec::new());
        let args: YoutubeBatchArgs = serde_json::from_value(serde_json::json!({
            "format_id": "vh1080",
            "uploader": "List Owner",
            "items": [
                { "video_id": "dQw4w9WgXcQ", "title": "一", "cover": "https://i.ytimg.com/vi/dQw4w9WgXcQ/hqdefault.jpg", "duration_secs": 212 },
                { "video_id": "bad", "title": "坏项" },
                { "video_id": "ABCDEFGHIJK", "title": "", "uploader": "Other Channel", "cover": "https://evil.example/cover.jpg" }
            ]
        }))
        .unwrap();
        let result = youtube_enqueue_batch_impl(&state, args).await.unwrap();
        assert_eq!(result.enqueued, 2);
        assert_eq!(result.failed.len(), 1);
        assert_eq!(result.failed[0].video_id, "bad");

        let rows = state.downloads.list().unwrap();
        assert_eq!(rows.len(), 2);
        let selector = "bestvideo[height<=1080][ext=mp4]+bestaudio[ext=m4a]/bestvideo[height<=1080]+bestaudio[ext=m4a]/bestvideo[height<=1080]+bestaudio/best[height<=1080]";
        let batch = rows[0].batch_id.clone().expect("batch rows carry an id");
        assert!(batch.starts_with("batch-"));
        let first = rows.iter().find(|j| j.video_id == "dQw4w9WgXcQ").unwrap();
        assert_eq!(first.platform, "youtube");
        assert_eq!(first.url, "https://www.youtube.com/watch?v=dQw4w9WgXcQ");
        assert_eq!(first.format_id, selector);
        assert_eq!(first.uploader, "List Owner");
        assert_eq!(
            first.thumbnail_url.as_deref(),
            Some("https://i.ytimg.com/vi/dQw4w9WgXcQ/hqdefault.jpg")
        );
        assert_eq!(first.duration_secs, Some(212));
        assert_eq!(first.batch_id.as_deref(), Some(batch.as_str()));
        let second = rows.iter().find(|j| j.video_id == "ABCDEFGHIJK").unwrap();
        assert_eq!(second.title, "ABCDEFGHIJK");
        assert_eq!(second.uploader, "Other Channel");
        assert_eq!(second.thumbnail_url, None, "off-host cover is dropped");
        assert_eq!(second.batch_id.as_deref(), Some(batch.as_str()));
    }

    /// SW-8: per-item uploader wins after trimming; blank/missing items fall
    /// back to the trimmed batch uploader, and both blank stays empty.
    #[test]
    fn youtube_batch_item_uploader_trims_and_falls_back() {
        let args: YoutubeBatchArgs = serde_json::from_value(serde_json::json!({
            "format_id": "vh1080",
            "uploader": "  List Owner  ",
            "items": [
                { "video_id": "AAAAAAAAAAA", "title": "a", "uploader": "  Item Channel  " },
                { "video_id": "BBBBBBBBBBB", "title": "b", "uploader": "   " },
                { "video_id": "CCCCCCCCCCC", "title": "c" }
            ]
        }))
        .unwrap();
        let selector = crate::ytdlp::youtube_batch_format_selector("vh1080").unwrap();
        let job = |i: usize| {
            youtube_batch_item_to_job(
                &args,
                &args.items[i],
                &None,
                "%(uploader)s/%(title)s [%(id)s].%(ext)s",
                &selector,
            )
        };
        assert_eq!(job(0).uploader, "Item Channel");
        assert_eq!(job(1).uploader, "List Owner");
        assert_eq!(job(2).uploader, "List Owner");

        let blank: YoutubeBatchArgs = serde_json::from_value(serde_json::json!({
            "format_id": "vh1080",
            "uploader": "   ",
            "items": [{ "video_id": "AAAAAAAAAAA", "title": "a", "uploader": "  " }]
        }))
        .unwrap();
        assert_eq!(
            youtube_batch_item_to_job(
                &blank,
                &blank.items[0],
                &None,
                "%(uploader)s/%(title)s [%(id)s].%(ext)s",
                &selector,
            )
            .uploader,
            ""
        );
    }

    #[tokio::test]
    async fn youtube_enqueue_batch_rejects_missing_uploader_with_uploader_template() {
        let (_root, state) = super::openable_roots_delete_tests::state_with_history(|_| Vec::new());
        state.settings.lock().unwrap().filename_template =
            "%(uploader)s/%(title)s [%(id)s].%(ext)s".into();
        let args: YoutubeBatchArgs = serde_json::from_value(serde_json::json!({
            "format_id": "vh1080",
            "uploader": "   ",
            "items": [
                { "video_id": "dQw4w9WgXcQ", "title": "missing" },
                { "video_id": "ABCDEFGHIJK", "title": "blank item", "uploader": "   " }
            ]
        }))
        .unwrap();
        let result = youtube_enqueue_batch_impl(&state, args).await.unwrap();
        assert_eq!(result.enqueued, 0);
        assert_eq!(result.failed.len(), 2);
        assert!(
            result
                .failed
                .iter()
                .all(|failed| failed.error.contains("UP 主信息"))
        );
        assert!(state.downloads.list().unwrap().is_empty());

        // Without skip-existing the prediction is not consulted, so the item
        // is allowed through with its empty expansion.
        state.settings.lock().unwrap().skip_existing = false;
        let allowed: YoutubeBatchArgs = serde_json::from_value(serde_json::json!({
            "format_id": "vh1080",
            "uploader": "",
            "items": [{ "video_id": "dQw4w9WgXcQ", "title": "allowed" }]
        }))
        .unwrap();
        let result = youtube_enqueue_batch_impl(&state, allowed).await.unwrap();
        assert_eq!(result.enqueued, 1);
        assert!(result.failed.is_empty());
        assert_eq!(state.downloads.list().unwrap()[0].uploader, "");
    }

    #[tokio::test]
    async fn youtube_enqueue_batch_trims_uploader_for_uploader_template() {
        let (_root, state) = super::openable_roots_delete_tests::state_with_history(|_| Vec::new());
        state.settings.lock().unwrap().filename_template =
            "%(uploader)s/%(title)s [%(id)s].%(ext)s".into();
        let args: YoutubeBatchArgs = serde_json::from_value(serde_json::json!({
            "format_id": "vh1080",
            "uploader": "  List Owner  ",
            "items": [
                { "video_id": "dQw4w9WgXcQ", "title": "item", "uploader": "  Item Channel  " },
                { "video_id": "ABCDEFGHIJK", "title": "fallback" }
            ]
        }))
        .unwrap();
        let result = youtube_enqueue_batch_impl(&state, args).await.unwrap();
        assert_eq!(result.enqueued, 2);
        assert!(result.failed.is_empty());
        let rows = state.downloads.list().unwrap();
        let uploader_for = |video_id: &str| {
            rows.iter()
                .find(|row| row.video_id == video_id)
                .unwrap()
                .uploader
                .as_str()
        };
        assert_eq!(uploader_for("dQw4w9WgXcQ"), "Item Channel");
        assert_eq!(uploader_for("ABCDEFGHIJK"), "List Owner");
    }

    fn yt_batch_test_job(
        id: &str,
        video_id: &str,
        status: JobStatus,
        output_path: Option<PathBuf>,
    ) -> DownloadJob {
        DownloadJob {
            uploader: String::new(),
            id: id.into(),
            url: format!("https://www.youtube.com/watch?v={video_id}"),
            video_id: video_id.into(),
            page_index: 1,
            format_id: "bestaudio".into(),
            audio_format: None,
            title: "demo".into(),
            output_template: "%(title)s [%(id)s].%(ext)s".into(),
            status,
            progress: 0.0,
            error: None,
            output_path: output_path.map(|p| p.to_string_lossy().into()),
            thumbnail_url: None,
            duration_secs: None,
            file_size: None,
            created_at: None,
            batch_id: None,
            platform: "youtube".into(),
            updated_at: None,
            package: None,
        }
    }

    #[tokio::test]
    async fn youtube_enqueue_batch_counts_existing_active_and_coexists_with_single_jobs() {
        let (_root, state) = super::openable_roots_delete_tests::state_with_history(|root| {
            let save = root.join("save");
            std::fs::create_dir_all(&save).unwrap();
            let existing = save.join("existing.mp4");
            std::fs::write(&existing, b"video").unwrap();
            let mut bili_same = yt_batch_test_job(
                "bili-same",
                "CCCCCCCCCCC",
                JobStatus::Done,
                Some(existing.clone()),
            );
            bili_same.platform = "bilibili".into();
            vec![
                yt_batch_test_job("done-yt", "AAAAAAAAAAA", JobStatus::Done, Some(existing)),
                yt_batch_test_job("active-yt", "BBBBBBBBBBB", JobStatus::Pending, None),
                bili_same,
            ]
        });
        let args: YoutubeBatchArgs = serde_json::from_value(serde_json::json!({
            "format_id": "vh720",
            "uploader": "Owner",
            "items": [
                { "video_id": "AAAAAAAAAAA", "title": "existing" },
                { "video_id": "BBBBBBBBBBB", "title": "active" },
                { "video_id": "CCCCCCCCCCC", "title": "new" }
            ]
        }))
        .unwrap();
        let result = youtube_enqueue_batch_impl(&state, args).await.unwrap();
        assert_eq!(result.enqueued, 1);
        assert_eq!(result.skipped_existing, 1);
        assert_eq!(result.skipped_active, 1);
        assert!(result.failed.is_empty());
        let rows = state.downloads.list().unwrap();
        assert_eq!(
            rows.len(),
            4,
            "existing rows coexist with the new batch row"
        );
        assert!(rows.iter().any(|j| j.id == "done-yt"));
        assert!(rows.iter().any(|j| j.id == "active-yt"));
        assert!(
            rows.iter().any(|j| j.id == "bili-same"),
            "a same-id Bilibili row must not suppress the YouTube batch item"
        );
        let new_row = rows.iter().find(|j| j.video_id == "CCCCCCCCCCC").unwrap();
        assert_eq!(new_row.platform, "youtube");
        assert!(new_row.batch_id.is_some());
    }

    #[test]
    fn platform_scope_parser_accepts_known_platforms_and_rejects_unknown() {
        assert_eq!(parse_platform_scope(None).unwrap(), None);
        assert_eq!(parse_platform_scope(Some(" ".into())).unwrap(), None);
        assert_eq!(
            parse_platform_scope(Some("bilibili".into())).unwrap(),
            Some("bilibili")
        );
        assert_eq!(
            parse_platform_scope(Some("youtube".into())).unwrap(),
            Some("youtube")
        );
        assert_eq!(
            parse_platform_scope(Some(" youtube ".into())).unwrap(),
            Some("youtube")
        );
        assert!(parse_platform_scope(Some("vimeo".into())).is_err());
    }

    #[test]
    fn finished_status_parser_accepts_done_failed_and_rejects_others() {
        assert_eq!(parse_finished_status(None).unwrap(), None);
        assert_eq!(parse_finished_status(Some(" ".into())).unwrap(), None);
        assert_eq!(
            parse_finished_status(Some("done".into())).unwrap(),
            Some(JobStatus::Done)
        );
        assert_eq!(
            parse_finished_status(Some(" failed ".into())).unwrap(),
            Some(JobStatus::Failed)
        );
        for raw in ["all", "pending", "running", "paused", "cancelled"] {
            assert!(
                parse_finished_status(Some(raw.into())).is_err(),
                "{raw} must be rejected"
            );
        }
    }

    #[tokio::test]
    async fn clear_finished_jobs_scoped_to_status_keeps_other_finished_rows() {
        let (_root, state) = super::openable_roots_delete_tests::state_with_history(|_| {
            let done = yt_batch_test_job("d-done", "AAAAAAAAAAA", JobStatus::Done, None);
            let failed = yt_batch_test_job("f-failed", "BBBBBBBBBBB", JobStatus::Failed, None);
            let pending = yt_batch_test_job("p-pending", "CCCCCCCCCCC", JobStatus::Pending, None);
            vec![done, failed, pending]
        });
        let result = clear_finished_jobs_from_args(&state, None, Some("failed".into())).unwrap();
        assert_eq!(result.cleared, 1);
        let mut remaining: Vec<String> = state
            .downloads
            .list()
            .unwrap()
            .into_iter()
            .map(|j| j.id)
            .collect();
        remaining.sort();
        assert_eq!(
            remaining,
            vec!["d-done".to_string(), "p-pending".to_string()]
        );
    }

    #[tokio::test]
    async fn clear_finished_jobs_from_args_combines_platform_and_status_scopes() {
        let (_root, state) = super::openable_roots_delete_tests::state_with_history(|_| {
            let mut b_failed =
                yt_batch_test_job("b-failed", "AAAAAAAAAAA", JobStatus::Failed, None);
            b_failed.platform = "bilibili".into();
            let mut b_done = yt_batch_test_job("b-done", "BBBBBBBBBBB", JobStatus::Done, None);
            b_done.platform = "bilibili".into();
            let y_failed = yt_batch_test_job("y-failed", "CCCCCCCCCCC", JobStatus::Failed, None);
            let y_done = yt_batch_test_job("y-done", "DDDDDDDDDDD", JobStatus::Done, None);
            vec![b_failed, b_done, y_failed, y_done]
        });
        // Arguments arrive as raw IPC strings: both scopes must reach the
        // delete, so youtube+failed clears exactly y-failed.
        let result =
            clear_finished_jobs_from_args(&state, Some(" youtube ".into()), Some("failed".into()))
                .unwrap();
        assert_eq!(result.cleared, 1);
        let mut remaining: Vec<String> = state
            .downloads
            .list()
            .unwrap()
            .into_iter()
            .map(|j| j.id)
            .collect();
        remaining.sort();
        assert_eq!(
            remaining,
            vec![
                "b-done".to_string(),
                "b-failed".to_string(),
                "y-done".to_string()
            ]
        );
        // Unknown scopes fail before touching any row.
        assert!(clear_finished_jobs_from_args(&state, Some("vimeo".into()), None).is_err());
        assert!(clear_finished_jobs_from_args(&state, None, Some("paused".into())).is_err());
        assert_eq!(state.downloads.list().unwrap().len(), 3);
    }

    #[tokio::test]
    async fn scoped_pause_and_cancel_commands_leave_other_platform_untouched() {
        let (_root, state) = super::openable_roots_delete_tests::state_with_history(|_| {
            let mut b_open = yt_batch_test_job("b-open", "AAAAAAAAAAA", JobStatus::Pending, None);
            b_open.platform = "bilibili".into();
            let y_open = yt_batch_test_job("y-open", "BBBBBBBBBBB", JobStatus::Pending, None);
            let mut b_cancel =
                yt_batch_test_job("b-cancel", "CCCCCCCCCCC", JobStatus::Pending, None);
            b_cancel.platform = "bilibili".into();
            let y_cancel = yt_batch_test_job("y-cancel", "DDDDDDDDDDD", JobStatus::Pending, None);
            vec![b_open, y_open, b_cancel, y_cancel]
        });
        let paused = pause_all_jobs_impl(&state, Some(" youtube ".into()))
            .await
            .unwrap();
        assert!(paused.errors.is_empty());
        assert_eq!(paused.paused, 2, "both YouTube pending rows pause");
        let jobs = state.downloads.list().unwrap();
        let status = |id: &str| jobs.iter().find(|j| j.id == id).unwrap().status.clone();
        assert_eq!(status("b-open"), JobStatus::Pending);
        assert_eq!(status("b-cancel"), JobStatus::Pending);
        assert_eq!(status("y-open"), JobStatus::Paused);
        assert_eq!(status("y-cancel"), JobStatus::Paused);

        let cancelled = cancel_all_jobs_impl(&state, Some("youtube".into()))
            .await
            .unwrap();
        assert!(cancelled.errors.is_empty());
        assert_eq!(
            cancelled.cancelled, 2,
            "paused y-open plus pending y-cancel"
        );
        let jobs = state.downloads.list().unwrap();
        let status = |id: &str| jobs.iter().find(|j| j.id == id).unwrap().status.clone();
        assert_eq!(status("b-open"), JobStatus::Pending);
        assert_eq!(status("b-cancel"), JobStatus::Pending);
        assert_eq!(status("y-open"), JobStatus::Failed);
        assert_eq!(status("y-cancel"), JobStatus::Failed);
    }

    #[tokio::test]
    async fn clear_finished_jobs_scoped_to_platform() {
        let (_root, state) = super::openable_roots_delete_tests::state_with_history(|_| {
            let mut bili = yt_batch_test_job("b-done", "AAAAAAAAAAA", JobStatus::Done, None);
            bili.platform = "bilibili".into();
            let yt = yt_batch_test_job("y-done", "BBBBBBBBBBB", JobStatus::Done, None);
            vec![bili, yt]
        });
        let result = clear_finished_jobs_from_args(&state, Some("youtube".into()), None).unwrap();
        assert_eq!(result.cleared, 1);
        let remaining: Vec<String> = state
            .downloads
            .list()
            .unwrap()
            .into_iter()
            .map(|j| j.id)
            .collect();
        assert_eq!(remaining, vec!["b-done".to_string()]);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn youtube_list_videos_command_canonicalizes_and_fetches_via_fake_ytdlp() {
        use std::os::unix::fs::PermissionsExt;

        let (root, mut state) =
            super::openable_roots_delete_tests::state_with_history(|_| Vec::new());
        let script = root.path().join("fake-yt-dlp");
        let args_file = root.path().join("list-args.txt");
        let deno = root.path().join("deno");
        std::fs::write(&deno, b"x").unwrap();
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"{}\"\nprintf '%s' '{{\"title\":\"demo\",\"uploader\":\"up\",\"playlist_count\":120,\"entries\":[{{\"id\":\"dQw4w9WgXcQ\",\"title\":\"one\"}}]}}'\n",
                args_file.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        state.ytdlp.yt_dlp_path = script;
        state.ytdlp.deno_path = Some(deno.clone());

        let page = youtube_list_videos_impl(
            &state,
            "https://www.youtube.com/playlist?list=PL123&si=abc",
            2,
            None,
        )
        .await
        .unwrap();
        assert_eq!(page.title, "demo");
        assert_eq!(page.uploader, "up");
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.total, Some(120));
        assert!(page.has_more, "page 2 ends at 100 < 120");
        let recorded = std::fs::read_to_string(&args_file).unwrap();
        let args: Vec<&str> = recorded.lines().collect();
        assert!(args.contains(&"--flat-playlist"));
        assert!(args.contains(&"-J"));
        assert!(args.windows(2).any(|w| w == ["--playlist-items", "51:100"]));
        assert!(args.contains(&"https://www.youtube.com/playlist?list=PL123"));
        assert!(!args.contains(&"--cookies"));
        assert!(!args.contains(&"--no-playlist"));
        let js_pos = args.iter().position(|a| *a == "--js-runtimes").unwrap();
        assert_eq!(args[js_pos + 1], format!("deno:{}", deno.display()));
        assert!(
            !root.path().join("cache").join("cookies.txt").exists(),
            "YouTube list fetch must not materialize Bilibili cookies"
        );

        let err = youtube_list_videos_impl(
            &state,
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
            1,
            None,
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(err.contains("播放列表"), "got: {err}");
        let err = youtube_list_videos_impl(
            &state,
            "https://www.youtube.com/playlist?list=PL123",
            0,
            None,
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(err.contains("页码"), "got: {err}");
        let err = youtube_list_videos_impl(
            &state,
            "https://www.youtube.com/@someone/playlists",
            1,
            None,
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(
            err.contains("播放列表"),
            "the playlists tab is a playlist listing, not a video list: {err}"
        );
    }

    /// RR-1 / RR-2: a newer list request supersedes the in-flight YouTube
    /// list child (even one waiting on the runtime gate or sleeping in
    /// yt-dlp), and an older request id arriving late is cancelled without
    /// touching it.
    #[cfg(unix)]
    #[tokio::test]
    async fn newer_list_request_supersedes_the_in_flight_list_child() {
        use std::os::unix::fs::PermissionsExt;
        use std::sync::Arc;

        let (root, mut state) =
            super::openable_roots_delete_tests::state_with_history(|_| Vec::new());
        let script = root.path().join("fake-yt-dlp");
        let deno = root.path().join("deno");
        std::fs::write(&deno, b"x").unwrap();
        std::fs::write(
            &script,
            "#!/bin/sh\n\
             d=$(dirname \"$0\")\n\
             n=0\n\
             while [ -e \"$d/spawn-$n.done\" ]; do n=$((n+1)); done\n\
             : > \"$d/spawn-$n.done\"\n\
             if [ \"$n\" = \"0\" ]; then sleep 30; fi\n\
             printf '%s' '{\"title\":\"demo\",\"uploader\":\"up\",\"entries\":[]}'\n",
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        state.ytdlp.yt_dlp_path = script;
        state.ytdlp.deno_path = Some(deno);
        let state = Arc::new(state);
        let old_id = allocate_resolve_id(&state.resolve_seq);
        let new_id = allocate_resolve_id(&state.resolve_seq);

        let first_state = Arc::clone(&state);
        let first = tokio::spawn(async move {
            youtube_list_videos_impl(
                &first_state,
                "https://www.youtube.com/playlist?list=PL123",
                1,
                Some(old_id),
            )
            .await
        });
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(30);
        let first_started = root.path().join("spawn-0.done");
        while !first_started.exists()
            || !state
                .downloads
                .child_registry()
                .lock()
                .unwrap()
                .keys()
                .any(|key| key.starts_with("meta:list:youtube:"))
        {
            assert!(
                tokio::time::Instant::now() < deadline,
                "the first list fetch never registered its yt-dlp child"
            );
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }

        let second = youtube_list_videos_impl(
            &state,
            "https://www.youtube.com/playlist?list=PL456",
            1,
            Some(new_id),
        )
        .await
        .unwrap();
        assert!(second.items.is_empty());

        let first_err = tokio::time::timeout(std::time::Duration::from_secs(5), first)
            .await
            .expect("the superseded list child must be killed promptly, not sleep 30s")
            .expect("join the first list fetch")
            .unwrap_err();
        let first_text = first_err.to_string();
        assert!(
            first_text.contains("回收") || first_text.contains("取消"),
            "the superseded request must end cancelled/reaped: {first_text}"
        );
        assert!(
            state.downloads.child_registry().lock().unwrap().is_empty(),
            "no list child may remain registered"
        );

        let late = youtube_list_videos_impl(
            &state,
            "https://www.youtube.com/playlist?list=PL789",
            1,
            Some(old_id),
        )
        .await
        .unwrap_err();
        assert!(
            matches!(
                late,
                AppError::Ipc {
                    kind: crate::error::ErrorKind::Cancelled,
                    ..
                }
            ),
            "an older request id arriving after the newer claim must be cancelled: {late:?}"
        );
        assert!(
            state.downloads.child_registry().lock().unwrap().is_empty(),
            "the stale request must not spawn or replace a child"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn youtube_list_playlists_command_canonicalizes_and_fetches_via_fake_ytdlp() {
        use std::os::unix::fs::PermissionsExt;

        let (root, mut state) =
            super::openable_roots_delete_tests::state_with_history(|_| Vec::new());
        let script = root.path().join("fake-yt-dlp");
        let args_file = root.path().join("playlists-args.txt");
        let deno = root.path().join("deno");
        std::fs::write(&deno, b"x").unwrap();
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"{}\"\nprintf '%s' '{{\"title\":\"up - Playlists\",\"uploader\":\"up\",\"entries\":[{{\"id\":\"PL123\",\"title\":\"one\",\"url\":\"https://www.youtube.com/playlist?list=PL123\"}}]}}'\n",
                args_file.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        state.ytdlp.yt_dlp_path = script;
        state.ytdlp.deno_path = Some(deno.clone());

        let page = youtube_list_playlists_impl(
            &state,
            "https://www.youtube.com/@someone/playlists?si=abc",
            1,
            None,
        )
        .await
        .unwrap();
        assert_eq!(page.title, "up - Playlists");
        assert_eq!(page.uploader, "up");
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.items[0].list_id, "PL123");
        assert_eq!(page.items[0].title, "one");
        let recorded = std::fs::read_to_string(&args_file).unwrap();
        let args: Vec<&str> = recorded.lines().collect();
        assert!(args.windows(2).any(|w| w == ["--playlist-items", "1:50"]));
        assert!(args.contains(&"https://www.youtube.com/@someone/playlists"));
        assert!(!args.contains(&"--cookies"));
        assert!(!args.contains(&"--no-playlist"));
        assert!(
            !root.path().join("cache").join("cookies.txt").exists(),
            "playlist listing must not materialize Bilibili cookies"
        );

        for url in [
            "https://www.youtube.com/@someone/videos",
            "https://www.youtube.com/playlist?list=PL123",
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
        ] {
            let err = youtube_list_playlists_impl(&state, url, 1, None)
                .await
                .unwrap_err()
                .to_string();
            assert!(err.contains("不支持"), "got: {err} for {url}");
        }
        let err = youtube_list_playlists_impl(
            &state,
            "https://www.youtube.com/@someone/playlists",
            0,
            None,
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(err.contains("页码"), "got: {err}");
    }

    #[tokio::test]
    async fn youtube_enqueue_batch_builds_exact_audio_jobs() {
        let (_root, state) = super::openable_roots_delete_tests::state_with_history(|_| Vec::new());
        let args: YoutubeBatchArgs = serde_json::from_value(serde_json::json!({
            "format_id": "bestaudio",
            "audio_format": "m4a",
            "uploader": "Owner",
            "items": [{ "video_id": "dQw4w9WgXcQ", "title": "audio" }]
        }))
        .unwrap();
        let result = youtube_enqueue_batch_impl(&state, args).await.unwrap();
        assert_eq!(result.enqueued, 1);
        let rows = state.downloads.list().unwrap();
        assert_eq!(rows[0].format_id, "bestaudio");
        assert_eq!(rows[0].audio_format.as_deref(), Some("m4a"));
        assert_eq!(rows[0].platform, "youtube");
    }
}

#[cfg(test)]
mod window_theme_tests {
    use super::*;

    #[test]
    fn parse_accepts_only_known_modes() {
        assert!(matches!(WindowTheme::parse(None), Ok(WindowTheme::System)));
        assert!(matches!(
            WindowTheme::parse(Some("dark")),
            Ok(WindowTheme::Dark)
        ));
        assert!(matches!(
            WindowTheme::parse(Some("light")),
            Ok(WindowTheme::Light)
        ));
        assert!(WindowTheme::parse(Some("auto")).is_err());
    }

    /// Guards the NSWorkspace selector spelling: the query runs on every
    /// theme switch, so a typo would crash the app at runtime rather than
    /// fail visibly.
    #[cfg(target_os = "macos")]
    #[test]
    fn increase_contrast_query_hits_a_real_selector() {
        let _ = increase_contrast_enabled();
    }
}

#[cfg(test)]
mod save_dir_tests {
    use super::*;

    fn app_dir_under(root: &Path) -> PathBuf {
        let app_dir = root.join("app-data");
        std::fs::create_dir_all(&app_dir).unwrap();
        app_dir
    }

    /// A path whose parent is a regular file: `create_dir_all` always fails,
    /// the way a temporarily unmounted external/network drive does.
    fn never_creatable(root: &Path) -> PathBuf {
        let blocker = root.join("blocker");
        std::fs::write(&blocker, b"").unwrap();
        blocker.join("save")
    }

    /// A transiently unavailable save_dir must not rewrite the persisted
    /// config: if it did, a drive unmounted at startup would silently move
    /// every future download into app data until the user noticed.
    /// The pure derivation behind `get_save_dir_notice`: the startup notice
    /// shows only while the session fallback is still active; once the user
    /// changes the save dir the hint must disappear with the condition
    /// instead of claiming the app-data fallback for the rest of the session.
    #[test]
    fn save_dir_notice_hides_once_the_override_is_dropped() {
        let notice = Some(SAVE_DIR_UNAVAILABLE_NOTICE.to_string());
        assert_eq!(save_dir_notice_for(notice.clone(), true), notice);
        assert_eq!(
            save_dir_notice_for(notice, false),
            None,
            "a dropped override means the fallback is over; the hint must not survive it"
        );
        assert_eq!(save_dir_notice_for(None, true), None);
    }

    #[test]
    fn transient_save_dir_failure_does_not_rewrite_or_persist_settings() {
        let dir = tempfile::tempdir().unwrap();
        let app_dir = app_dir_under(dir.path());
        let configured = never_creatable(dir.path());
        let mut settings = AppSettings {
            save_dir: configured.to_string_lossy().into_owned(),
            ..Default::default()
        };
        // A real user config on disk: the fallback must not replace it there.
        settings_store::save_settings(&app_dir, &settings).unwrap();

        let plan = apply_save_dir(&mut settings, dir.path().join("Downloads"), &app_dir)
            .expect("session fallback must still start the app");

        // The configured value survives in memory and on disk...
        assert_eq!(settings.save_dir, configured.to_string_lossy());
        let on_disk = settings_store::load_settings(&app_dir).expect("settings must load");
        assert_eq!(on_disk.save_dir, configured.to_string_lossy());
        // ...while this session downloads into the app-data fallback.
        assert_eq!(plan.effective, app_dir.join("downloads"));
        assert!(plan.effective.is_dir());
        assert_eq!(plan.notice.as_deref(), Some(SAVE_DIR_UNAVAILABLE_NOTICE));
    }

    /// A path segment valid in the OS's native encoding but not in UTF-8:
    /// raw bytes on Unix, an unpaired UTF-16 surrogate on Windows. `to_string_lossy`
    /// melts either into U+FFFD.
    fn non_utf8_name() -> std::ffi::OsString {
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStringExt;
            std::ffi::OsString::from_vec(b"Downloads-\xff".to_vec())
        }
        #[cfg(windows)]
        {
            use std::os::windows::ffi::OsStringExt;
            std::ffi::OsString::from_wide(&[u16::from(b'D'), 0xD800])
        }
    }

    /// `to_string_lossy` melts a non-UTF-8 Downloads path into a U+FFFD string
    /// that never matches the real directory; persisting that melt (or the
    /// fallback it then collides with) makes the wrong path sticky across
    /// startups.
    #[test]
    fn non_utf8_default_save_dir_is_not_melted_into_settings() {
        let dir = tempfile::tempdir().unwrap();
        let app_dir = app_dir_under(dir.path());
        let raw = dir.path().join(non_utf8_name());
        // Whether the fs accepts the name is platform-dependent (APFS
        // requires valid UTF-8); the bug is about what gets recorded and used
        // either way.
        let raw_usable = std::fs::create_dir_all(&raw).is_ok();
        // First run: no configured save_dir, the default must not be melted.
        let mut settings = AppSettings::default();

        let plan =
            apply_save_dir(&mut settings, raw.clone(), &app_dir).expect("startup must not fail");

        // Nothing melted is recorded, in memory or on disk.
        assert!(settings.save_dir.is_empty());
        let on_disk = settings_store::load_settings(&app_dir).expect("settings must load");
        assert!(on_disk.save_dir.is_empty());
        assert!(!on_disk.save_dir.contains('\u{FFFD}'));
        // The session uses the real path bytes (when the fs accepts them) or
        // the app-data fallback — never a melted U+FFFD copy.
        let melted = PathBuf::from(raw.to_string_lossy().into_owned());
        assert_ne!(
            plan.effective, melted,
            "save path must not be melted into U+FFFD"
        );
        // The empty-save_dir state the settings placeholder stands in for
        // has exactly two shapes, and the notice distinguishes them: no
        // notice means the session downloads to the unprintable default,
        // a notice means it fell back to the app-data dir — the fact the
        // frontend's placeholder suppression keys on (saveDirDisplay.ts).
        if raw_usable {
            assert_eq!(plan.effective, raw);
            assert_eq!(plan.notice, None);
        } else {
            assert_eq!(plan.effective, app_dir.join("downloads"));
            assert!(plan.notice.is_some());
        }
    }

    /// The melt guard must not regress into never-persisting: a first-run
    /// default that IS valid UTF-8 is still recorded (memory + disk), so the
    /// next startup reuses the recorded directory instead of re-deriving a
    /// default that may no longer be the user's Downloads folder.
    #[test]
    fn utf8_first_run_default_save_dir_is_persisted() {
        let dir = tempfile::tempdir().unwrap();
        let app_dir = app_dir_under(dir.path());
        let default_dir = dir.path().join("Downloads");
        // First run: no configured save_dir.
        let mut settings = AppSettings::default();

        let plan = apply_save_dir(&mut settings, default_dir.clone(), &app_dir)
            .expect("startup must not fail");

        // The default is recorded in memory and on disk...
        assert_eq!(settings.save_dir, default_dir.to_string_lossy());
        let on_disk = settings_store::load_settings(&app_dir).expect("settings must load");
        assert_eq!(on_disk.save_dir, default_dir.to_string_lossy());
        // ...and this session downloads there without a fallback notice.
        assert_eq!(plan.effective, default_dir);
        assert!(plan.effective.is_dir());
        assert_eq!(plan.notice, None);
    }

    /// A UTF-8 pick must survive the conversion unchanged: this exact string
    /// is what the frontend persists as `save_dir`.
    #[test]
    fn picked_dir_to_string_keeps_utf8_path() {
        let dir = PathBuf::from("/tmp/下载目录");
        assert_eq!(
            picked_dir_to_string(dir).expect("utf-8 path must convert"),
            "/tmp/下载目录"
        );
    }

    /// Melting a non-UTF-8 pick with `to_string` would hand the frontend a
    /// U+FFFD path to persist as `save_dir`; the picker must reject instead so
    /// the user chooses another folder.
    #[test]
    fn picked_dir_to_string_rejects_non_utf8_path_without_melting() {
        let raw = PathBuf::from(non_utf8_name());
        let err = picked_dir_to_string(raw)
            .expect_err("non-UTF-8 pick must not be converted via lossy melt");
        let msg = err.to_string();
        assert_eq!(msg, "该路径包含无法保存的字符，请另选目录");
        // The error text must not carry a melted path either.
        assert!(!msg.contains('\u{FFFD}'));
    }

    /// Same guard for the cookie-file picker: a melted path can never be
    /// opened, so the import would fail with a bare ENOENT on the U+FFFD
    /// string and the user would have no way to know why.
    #[test]
    fn picked_file_to_string_rejects_non_utf8_path_without_melting() {
        let raw = PathBuf::from(non_utf8_name());
        let err = picked_file_to_string(raw)
            .expect_err("non-UTF-8 pick must not be converted via lossy melt");
        let msg = err.to_string();
        assert_eq!(msg, "该文件路径包含无法使用的字符，请另选文件");
        assert!(!msg.contains('\u{FFFD}'));
    }
}

/// Restart entry points (resume/retry) must rematerialize `cookies.txt` before
/// a runner spawns yt-dlp: a session whose startup materialization failed (AV
/// lock / ACL) would otherwise run the whole download logged-out while the UI
/// still shows logged in.
#[cfg(test)]
mod restart_cookie_tests {
    use super::*;
    use crate::download::{ChannelProgressEmitter, Downloader};
    use crate::ytdlp::{ChildRegistry, ProgressUpdate};
    use async_trait::async_trait;
    use std::sync::Mutex;
    use tokio::time::sleep;

    /// Records whether `cookies.txt` existed at each `run()` start (in run
    /// order) and optionally parks or fails runs so tests can shape the job
    /// lifecycle around the restart entry points.
    struct CookieProbeDownloader {
        cookies_file: PathBuf,
        seen: Arc<Mutex<Vec<bool>>>,
        /// Number of initial runs that park forever (dropped when aborted).
        park_budget: Arc<Mutex<usize>>,
        fail: bool,
        scratch: tempfile::TempDir,
    }

    #[async_trait]
    impl Downloader for CookieProbeDownloader {
        async fn run(
            &self,
            job: &DownloadJob,
            _token: u64,
            _on_progress: Box<dyn Fn(ProgressUpdate) + Send>,
        ) -> Result<PathBuf, String> {
            self.seen.lock().unwrap().push(self.cookies_file.exists());
            let park = {
                let mut budget = self.park_budget.lock().unwrap();
                let park = *budget > 0;
                if park {
                    *budget -= 1;
                }
                park
            };
            if park {
                std::future::pending::<()>().await;
            }
            if self.fail {
                return Err("mock failure".into());
            }
            let path = self.scratch.path().join(format!("{}.mp4", job.id));
            std::fs::write(&path, b"mock").map_err(|e| e.to_string())?;
            Ok(path)
        }
    }

    struct TestApp {
        state: AppState,
        seen: Arc<Mutex<Vec<bool>>>,
        cookies_file: PathBuf,
        _root: tempfile::TempDir,
    }

    fn test_app(park_budget: usize, fail: bool) -> TestApp {
        let root = tempfile::tempdir().unwrap();
        let cache_dir = root.path().join("cache");
        std::fs::create_dir_all(&cache_dir).unwrap();
        let save_dir = root.path().join("save");
        std::fs::create_dir_all(&save_dir).unwrap();
        let cookies_file = cache_dir.join("cookies.txt");
        let seen = Arc::new(Mutex::new(Vec::new()));
        let downloader = Arc::new(CookieProbeDownloader {
            cookies_file: cookies_file.clone(),
            seen: Arc::clone(&seen),
            park_budget: Arc::new(Mutex::new(park_budget)),
            fail,
            scratch: tempfile::tempdir().unwrap(),
        });
        let db = crate::db::Db::open_with_outcome(&root.path().join("jobs.db"))
            .unwrap()
            .0;
        let (emitter, _rx) = ChannelProgressEmitter::new();
        let settings = AppSettings {
            save_dir: save_dir.to_string_lossy().into(),
            concurrency: 1,
            skip_existing: false,
            ..AppSettings::default()
        };
        let downloads = DownloadManager::new(
            db,
            settings.clone(),
            downloader,
            Arc::new(emitter),
            Arc::new(ChildRegistry::new()),
            root.path().join("work"),
        )
        .unwrap();
        let settings_handle = downloads.settings_handle();
        let updater = crate::updater::UpdaterService::inert_test(Arc::clone(&settings_handle));
        let state = AppState {
            openable_roots_cache: Default::default(),
            recent_deleted_jobs: RecentDeletedJobs::new(),
            save_dir_notice: None,
            cookie_notice: None,
            db_notice: None,
            app_dir: root.path().to_path_buf(),
            auth: std::sync::Arc::new(AuthManager::new(cache_dir)),
            downloads,
            settings: settings_handle,
            updater,
            ytdlp: YtDlpConfig {
                yt_dlp_path: root.path().join("yt-dlp"),
                ffmpeg_path: None,
                deno_path: None,
            },
            platform: std::sync::Arc::new(crate::platform::BilibiliPlatform::new()),
            youtube_platform: std::sync::Arc::new(crate::platform::YoutubePlatform::new()),
            http_client: crate::test_http_client(),
            active_resolve_id: AtomicU64::new(0),
            resolve_seq: AtomicU64::new(0),
            active_youtube_resolve_id: AtomicU64::new(0),
            activity_log: crate::activity_log::ActivityLog::disabled(root.path().join("logs")),
            window_theme: Mutex::new(WindowTheme::System),
        };
        TestApp {
            state,
            seen,
            cookies_file,
            _root: root,
        }
    }

    /// Store a logged-in SESSDATA without writing `cookies.txt`: exactly the
    /// state a launch leaves behind when startup materialization fails.
    fn login_without_cookies_file(state: &AppState) {
        state
            .auth
            .save_cookies_from_webview(vec![Cookie {
                domain: ".bilibili.com".into(),
                include_subdomains: true,
                path: "/".into(),
                secure: true,
                expiration: 0,
                name: "SESSDATA".into(),
                value: "abc123".into(),
            }])
            .unwrap();
    }

    fn probe_job(id: &str, video_id: &str) -> DownloadJob {
        DownloadJob {
            uploader: String::new(),
            id: id.into(),
            url: format!("https://www.bilibili.com/video/{video_id}"),
            video_id: video_id.into(),
            page_index: 1,
            format_id: "80".into(),
            audio_format: None,
            title: "demo".into(),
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

    async fn wait_for_status(state: &AppState, id: &str, status: JobStatus) {
        // 6 s, not 2 s: a loaded Windows runner once took the resume-all test
        // past a 2 s budget (2 extra runner spawns + DB writes) and failed a
        // PR that touched none of it.
        for _ in 0..600 {
            if let Ok(jobs) = state.downloads.list()
                && let Some(job) = jobs.iter().find(|j| j.id == id)
                && job.status == status
            {
                return;
            }
            sleep(Duration::from_millis(10)).await;
        }
        panic!("job {id} never reached the expected status");
    }

    async fn wait_for_runs(seen: &Arc<Mutex<Vec<bool>>>, count: usize) {
        // Same 6 s budget as wait_for_status: four sequential mock runs on a
        // busy Windows runner did not fit in 2 s.
        for _ in 0..600 {
            if seen.lock().unwrap().len() >= count {
                return;
            }
            sleep(Duration::from_millis(10)).await;
        }
        panic!("downloader never reached {count} runs");
    }

    fn job_status(state: &AppState, id: &str) -> JobStatus {
        state
            .downloads
            .list()
            .unwrap()
            .iter()
            .find(|j| j.id == id)
            .unwrap()
            .status
            .clone()
    }

    fn youtube_probe_job(id: &str) -> DownloadJob {
        let mut job = probe_job(id, "dQw4w9WgXcQ");
        job.platform = "youtube".into();
        job.url = "https://www.youtube.com/watch?v=dQw4w9WgXcQ".into();
        job
    }

    /// Enqueue one job, let its first run park as Running, then pause it: the
    /// Paused row a crash-and-restart leaves behind.
    async fn paused_job_with(app: &TestApp, job: DownloadJob) {
        let id = job.id.clone();
        let runs_before = app.seen.lock().unwrap().len();
        app.state.downloads.enqueue(job, false).unwrap();
        wait_for_status(&app.state, &id, JobStatus::Running).await;
        // The row turns Running one step before the downloader records its
        // start; pausing inside that window aborts the runner before `seen`
        // grows, so wait for the recorded run first (a loaded Windows runner
        // once left len()==1 where a test asserted 2).
        wait_for_runs(&app.seen, runs_before + 1).await;
        app.state.downloads.pause(&id).await.unwrap();
        assert_eq!(job_status(&app.state, &id), JobStatus::Paused);
    }

    async fn paused_job(app: &TestApp, id: &str, video_id: &str) {
        paused_job_with(app, probe_job(id, video_id)).await;
    }

    /// Enqueue one job that fails on its own: the Failed row retry picks up.
    async fn failed_job_with(app: &TestApp, job: DownloadJob) {
        let id = job.id.clone();
        app.state.downloads.enqueue(job, false).unwrap();
        wait_for_status(&app.state, &id, JobStatus::Failed).await;
    }

    async fn failed_job(app: &TestApp, id: &str, video_id: &str) {
        failed_job_with(app, probe_job(id, video_id)).await;
    }

    #[tokio::test]
    async fn resume_job_rematerializes_cookies_before_spawning_ytdlp() {
        let app = test_app(1, false);
        login_without_cookies_file(&app.state);
        paused_job(&app, "job-r1", "BV1r1").await;
        assert!(
            !app.cookies_file.exists(),
            "precondition: startup materialization left no cookies.txt"
        );

        let resumed = resume_job_impl(&app.state, "job-r1").await.unwrap();
        assert_eq!(resumed.status, JobStatus::Pending);
        assert!(
            app.cookies_file.exists(),
            "resume must rematerialize cookies.txt before spawning yt-dlp"
        );

        wait_for_runs(&app.seen, 2).await;
        let seen = app.seen.lock().unwrap().clone();
        assert_eq!(seen.len(), 2);
        assert!(!seen[0], "setup run must record the missing cookies file");
        assert!(
            seen[1],
            "the resumed run must observe the rematerialized cookies file"
        );
    }

    #[tokio::test]
    async fn resume_job_skips_bilibili_cookie_materialize_for_youtube() {
        let app = test_app(1, false);
        login_without_cookies_file(&app.state);
        paused_job_with(&app, youtube_probe_job("job-yt-r1")).await;
        // A directory where cookies.txt belongs makes Bilibili materialize fail.
        std::fs::create_dir(&app.cookies_file).unwrap();

        let resumed = resume_job_impl(&app.state, "job-yt-r1").await.unwrap();
        assert_eq!(resumed.status, JobStatus::Pending);
        wait_for_runs(&app.seen, 2).await;
    }

    #[tokio::test]
    async fn resume_job_surfaces_cookie_materialize_failure_instead_of_running_guest() {
        let app = test_app(1, false);
        login_without_cookies_file(&app.state);
        paused_job(&app, "job-r2", "BV1r2").await;
        // Stand-in for an AV lock / ACL: the cookies path cannot be written.
        std::fs::create_dir(&app.cookies_file).unwrap();

        let err = resume_job_impl(&app.state, "job-r2").await.unwrap_err();
        assert!(
            err.to_string().contains("Cookie 文件准备失败"),
            "expected an explicit cookie error, got: {err}"
        );
        // The job must not have restarted: no guest run, row untouched.
        assert_eq!(job_status(&app.state, "job-r2"), JobStatus::Paused);
        assert_eq!(app.seen.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn retry_job_rematerializes_cookies_before_spawning_ytdlp() {
        let app = test_app(0, true);
        login_without_cookies_file(&app.state);
        failed_job(&app, "job-t1", "BV1t1").await;
        assert!(!app.cookies_file.exists());

        let retried = retry_job_impl(&app.state, "job-t1").unwrap();
        assert_eq!(retried.status, JobStatus::Pending);
        assert!(
            app.cookies_file.exists(),
            "retry must rematerialize cookies.txt before spawning yt-dlp"
        );

        wait_for_runs(&app.seen, 2).await;
        let seen = app.seen.lock().unwrap().clone();
        assert_eq!(seen.len(), 2);
        assert!(!seen[0], "setup run must record the missing cookies file");
        assert!(
            seen[1],
            "the retried run must observe the rematerialized cookies file"
        );
    }

    #[tokio::test]
    async fn retry_job_skips_bilibili_cookie_materialize_for_youtube() {
        let app = test_app(0, true);
        login_without_cookies_file(&app.state);
        failed_job_with(&app, youtube_probe_job("job-yt-t1")).await;
        std::fs::create_dir(&app.cookies_file).unwrap();

        let retried = retry_job_impl(&app.state, "job-yt-t1").unwrap();
        assert_eq!(retried.status, JobStatus::Pending);
    }

    #[tokio::test]
    async fn retry_job_surfaces_cookie_materialize_failure_instead_of_running_guest() {
        let app = test_app(0, true);
        login_without_cookies_file(&app.state);
        failed_job(&app, "job-t2", "BV1t2").await;
        std::fs::create_dir(&app.cookies_file).unwrap();

        let err = retry_job_impl(&app.state, "job-t2").unwrap_err();
        assert!(
            err.to_string().contains("Cookie 文件准备失败"),
            "expected an explicit cookie error, got: {err}"
        );
        assert_eq!(job_status(&app.state, "job-t2"), JobStatus::Failed);
        assert_eq!(app.seen.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn resume_all_jobs_rematerializes_cookies_before_spawning_ytdlp() {
        let app = test_app(2, false);
        login_without_cookies_file(&app.state);
        paused_job(&app, "job-a1", "BV1a1").await;
        paused_job(&app, "job-a2", "BV1a2").await;
        assert!(!app.cookies_file.exists());

        let result = resume_all_jobs_impl(&app.state).await.unwrap();
        assert_eq!(result.resumed, 2);
        assert!(
            app.cookies_file.exists(),
            "resume-all must rematerialize cookies.txt before spawning yt-dlp"
        );

        wait_for_runs(&app.seen, 4).await;
        let seen = app.seen.lock().unwrap().clone();
        assert_eq!(seen.len(), 4);
        assert!(
            seen[2..].iter().all(|&s| s),
            "every resumed run must observe the rematerialized cookies file: {seen:?}"
        );
    }

    #[tokio::test]
    async fn resume_all_skips_bilibili_cookie_materialize_for_youtube_only_queue() {
        let app = test_app(1, false);
        login_without_cookies_file(&app.state);
        paused_job_with(&app, youtube_probe_job("job-yt-a1")).await;
        std::fs::create_dir(&app.cookies_file).unwrap();

        let result = resume_all_jobs_impl(&app.state).await.unwrap();
        assert_eq!(result.resumed, 1);
        assert!(result.errors.is_empty());
        wait_for_runs(&app.seen, 2).await;
    }

    #[tokio::test]
    async fn resume_all_resumes_youtube_when_bilibili_cookie_materialize_fails() {
        let app = test_app(2, false);
        login_without_cookies_file(&app.state);
        paused_job(&app, "job-mix-bili", "BV1mix").await;
        paused_job_with(&app, youtube_probe_job("job-mix-yt")).await;
        std::fs::create_dir(&app.cookies_file).unwrap();

        let result = resume_all_jobs_impl(&app.state).await.unwrap();
        assert_eq!(
            result.resumed, 1,
            "YouTube must resume despite Bilibili failure"
        );
        assert!(
            !result.errors.is_empty(),
            "the Bilibili failure must be reported"
        );
        assert_eq!(job_status(&app.state, "job-mix-bili"), JobStatus::Paused);
        // resume() spawns the runner before returning, so the resumed row does
        // not linger at Pending: wait for the terminal state instead of
        // sampling the transition.
        wait_for_status(&app.state, "job-mix-yt", JobStatus::Done).await;
    }

    #[tokio::test]
    async fn resume_all_scoped_to_youtube_ignores_bilibili_cookie_failure() {
        let app = test_app(2, false);
        login_without_cookies_file(&app.state);
        paused_job(&app, "job-scope-bili", "BV1scope").await;
        paused_job_with(&app, youtube_probe_job("job-scope-yt")).await;
        std::fs::create_dir(&app.cookies_file).unwrap();

        let result = resume_all_jobs_for_impl(&app.state, Some("youtube"))
            .await
            .unwrap();
        assert_eq!(result.resumed, 1);
        assert!(result.errors.is_empty());
        assert_eq!(job_status(&app.state, "job-scope-bili"), JobStatus::Paused);
        wait_for_status(&app.state, "job-scope-yt", JobStatus::Done).await;

        let err = resume_all_jobs_for_impl(&app.state, Some("bilibili"))
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("Cookie 文件准备失败"),
            "got: {err}"
        );
        assert_eq!(job_status(&app.state, "job-scope-bili"), JobStatus::Paused);
    }

    #[tokio::test]
    async fn resume_all_jobs_surfaces_cookie_materialize_failure_instead_of_running_guest() {
        let app = test_app(2, false);
        login_without_cookies_file(&app.state);
        paused_job(&app, "job-a3", "BV1a3").await;
        paused_job(&app, "job-a4", "BV1a4").await;
        std::fs::create_dir(&app.cookies_file).unwrap();

        let err = resume_all_jobs_impl(&app.state).await.unwrap_err();
        assert!(
            err.to_string().contains("Cookie 文件准备失败"),
            "expected an explicit cookie error, got: {err}"
        );
        assert_eq!(job_status(&app.state, "job-a3"), JobStatus::Paused);
        assert_eq!(job_status(&app.state, "job-a4"), JobStatus::Paused);
        assert_eq!(app.seen.lock().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn youtube_batch_enqueue_never_materializes_bilibili_cookies() {
        let app = test_app(0, true);
        login_without_cookies_file(&app.state);
        // A directory where cookies.txt belongs makes Bilibili materialize fail.
        std::fs::create_dir(&app.cookies_file).unwrap();
        let args: YoutubeBatchArgs = serde_json::from_value(serde_json::json!({
            "format_id": "vh720",
            "uploader": "Owner",
            "items": [{ "video_id": "dQw4w9WgXcQ", "title": "demo" }]
        }))
        .unwrap();
        let result = youtube_enqueue_batch_impl(&app.state, args).await.unwrap();
        assert_eq!(result.enqueued, 1);
        assert!(
            app.cookies_file.is_dir(),
            "Bilibili cookie file must stay untouched"
        );
    }
}

/// Startup cookie materialization must leave a user-visible notice when it
/// fails: the login chip keeps reading "logged in" from the cookie store while
/// `cookies.txt` is missing, and the user would otherwise only discover the
/// problem when a download attempt errors out. The notice text is the pin —
/// dropping the set in `startup_cookie_notice` must turn these red.
#[cfg(test)]
mod startup_cookie_notice_tests {
    use super::*;

    fn logged_in_auth(root: &Path) -> AuthManager {
        let cache_dir = root.join("cache");
        std::fs::create_dir_all(&cache_dir).unwrap();
        let auth = AuthManager::new(cache_dir);
        auth.save_cookies_from_webview(vec![Cookie {
            domain: ".bilibili.com".into(),
            include_subdomains: true,
            path: "/".into(),
            secure: true,
            expiration: 0,
            name: "SESSDATA".into(),
            value: "abc123".into(),
        }])
        .unwrap();
        auth
    }

    #[test]
    fn materialize_failure_sets_the_startup_notice() {
        let root = tempfile::tempdir().unwrap();
        let auth = logged_in_auth(root.path());
        // A directory where cookies.txt belongs makes the rewrite fail the
        // same way an AV lock does: launch must set the notice, not swallow it.
        std::fs::create_dir_all(root.path().join("cache").join("cookies.txt")).unwrap();
        let notice =
            startup_cookie_notice(&auth).expect("materialize failure must set the startup notice");
        assert_eq!(
            notice, COOKIE_MATERIALIZE_NOTICE,
            "the notice must carry the agreed UI copy"
        );
    }

    #[test]
    fn materialize_success_sets_no_notice() {
        let root = tempfile::tempdir().unwrap();
        let auth = logged_in_auth(root.path());
        assert_eq!(startup_cookie_notice(&auth), None);
        assert!(
            root.path().join("cache").join("cookies.txt").exists(),
            "precondition: the rewrite succeeded"
        );
    }

    #[test]
    fn logged_out_sets_no_notice() {
        let root = tempfile::tempdir().unwrap();
        let cache_dir = root.path().join("cache");
        std::fs::create_dir_all(&cache_dir).unwrap();
        let auth = AuthManager::new(cache_dir);
        assert_eq!(startup_cookie_notice(&auth), None);
    }
}

/// Tripwire for the cookie-materialize handling in `try_persist_webview_cookies`.
/// The login-window persist path is best-effort (unlike resume/retry, which
/// raise explicit errors): a cookies.txt write failure must not flip a login
/// that already succeeded, but it must not be swallowed silently either — the
/// startup path logs the same "app: Cookie 文件准备失败" family, and this
/// path has to match. A capture-based test cannot pin this (the function needs
/// a real Wry `AppHandle`/`WebviewWindow`), so this asserts the call sites in
/// the function body, same style as `startup_silence_guard` in lib.rs.
#[cfg(test)]
mod webview_cookie_persist_guard {
    /// Brace-counted body of the function declared at `signature` (a string
    /// that must appear exactly at a line start, leading `\n` included).
    /// Same helper as `startup_silence_guard` in lib.rs.
    fn fn_body<'a>(source: &'a str, signature: &str) -> &'a str {
        let start = source
            .find(signature)
            .unwrap_or_else(|| panic!("signature not found: {signature}"));
        let open = source[start..]
            .find('{')
            .map(|i| start + i)
            .unwrap_or_else(|| panic!("no body after: {signature}"));
        let mut depth = 0usize;
        for (i, c) in source[open..].char_indices() {
            match c {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        return &source[open..open + i + 1];
                    }
                }
                _ => {}
            }
        }
        panic!("unbalanced braces after: {signature}");
    }

    #[test]
    fn materialize_failure_is_logged_not_swallowed() {
        let commands = include_str!("commands.rs");
        let body = fn_body(commands, "\nfn try_persist_webview_cookies");

        assert!(
            !body.contains("let _ = state.auth.materialize_cookies_file()"),
            "a materialize_cookies_file failure must not be swallowed with `let _ =` \
             (external review #162 Minor 3): log it like the startup path does."
        );
        assert!(
            body.contains("if let Err(e) = state.auth.materialize_cookies_file()"),
            "materialize_cookies_file failure must be handled on its Err arm \
             (external review #162 Minor 3)."
        );
        assert!(
            body.contains("tracing::warn!") && body.contains("app: Cookie 文件准备失败"),
            "the failure must log a tracing::warn! in the same message family as the \
             startup path (\"app: Cookie 文件准备失败\"); keep it consistent with the \
             startup warn in build_app_state and the explicit errors in resume/retry."
        );
        // Control flow stays best-effort: the Ok arm still reports login success
        // even when the cookies file cannot be written after the store save.
        // Whitespace-collapsed so rustfmt line breaks do not matter: the gated
        // warn must sit in front of an unconditional `Some(status)` tail.
        let flat = body.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(
            flat.contains(
                "if let Err(e) = state.auth.materialize_cookies_file() { \
                 tracing::warn!(target: \"core\", \"app: Cookie 文件准备失败: {e}\"); \
                 } Some(status)"
            ),
            "materialize stays best-effort here: the saved login must still be \
             reported via Some(status) when the file write fails, with the warn \
             gated on the Err arm in between."
        );
    }
}

/// B21: the generic resolve orchestrator, driven end to end by a
/// FakePlatform — the first time the resolve flow's invariants (is_current
/// gating and its asymmetry, event sequence, cache TTL short-circuit) are
/// testable without HTTP or an AppHandle (the gap the supplied-id test
/// documented for years).
#[cfg(test)]
mod resolve_orchestrator_tests {
    use super::*;
    use crate::download::{ChannelProgressEmitter, Downloader};
    use crate::models::UrlKind;
    use crate::platform::{FastResolve, ResolveCtx, ResolveEvents, VideoPlatform};
    use crate::ytdlp::ChildRegistry;
    use crate::ytdlp::ProgressUpdate;
    use std::sync::Mutex as StdMutex;
    use std::sync::atomic::{AtomicU64, Ordering};

    /// Never invoked: the orchestrator tests never enqueue a download.
    struct UnusedDownloader;

    #[async_trait::async_trait]
    impl Downloader for UnusedDownloader {
        async fn run(
            &self,
            _job: &DownloadJob,
            _token: u64,
            _on_progress: Box<dyn Fn(ProgressUpdate) + Send>,
        ) -> Result<PathBuf, String> {
            panic!("no download may start in these tests");
        }
    }

    struct CapturedEvents {
        metas: StdMutex<Vec<(&'static str, u64)>>,
        formats_failed: StdMutex<Vec<String>>,
    }

    impl CapturedEvents {
        fn new() -> Self {
            Self {
                metas: StdMutex::new(Vec::new()),
                formats_failed: StdMutex::new(Vec::new()),
            }
        }

        fn meta_events(&self) -> Vec<(&'static str, u64)> {
            self.metas.lock().unwrap().clone()
        }
    }

    impl ResolveEvents for CapturedEvents {
        fn emit_meta(&self, event: &'static str, request_id: u64, _meta: &VideoMeta) {
            self.metas.lock().unwrap().push((event, request_id));
        }

        fn emit_formats_failed(&self, _request_id: u64, error: &str) {
            self.formats_failed.lock().unwrap().push(error.to_string());
        }
    }

    fn fake_meta() -> VideoMeta {
        VideoMeta {
            id: "FAKE1".into(),
            title: "fake title".into(),
            uploader: None,
            thumbnail: None,
            duration_secs: None,
            webpage_url: "https://fake.example/watch".into(),
            pages: vec![],
            formats: vec![],
            audio_formats: vec![],
            platform: "fake".into(),
        }
    }

    /// Serves a canned fast-path result and counts invocations. Invokes the
    /// callbacks exactly the way the bilibili implementation does: the gate
    /// once, on the partial; progress per sample batch.
    struct FakePlatform {
        fast_formats: bool,
        fast_calls: AtomicU64,
        /// When set, the fake flips the orchestrator's active id to this
        /// value right after a successful partial gate — simulating a newer
        /// resolve landing while the fast path is mid-flight.
        supersede_active_to: Option<(Arc<AtomicU64>, u64)>,
    }

    impl FakePlatform {
        fn new(fast_formats: bool) -> Self {
            Self {
                fast_formats,
                fast_calls: AtomicU64::new(0),
                supersede_active_to: None,
            }
        }

        fn calls(&self) -> u64 {
            self.fast_calls.load(Ordering::SeqCst)
        }
    }

    #[async_trait::async_trait]
    impl VideoPlatform for FakePlatform {
        fn classify_url(&self, _url: &str) -> UrlKind {
            UrlKind::Video
        }

        fn cache_scope(&self, _has_cookies: bool) -> &'static str {
            crate::resolve_cache::SCOPE_GUEST
        }

        fn cache_lookup_keys(&self, url: &str, scope: &str) -> Vec<String> {
            // Same shape family as the store keys — bilibili's lookup/store
            // pair overlap the same way (url-form + id-form).
            vec![format!("fake:{url}:{scope}"), format!("fake:FAKE1:{scope}")]
        }

        fn cache_store_keys(&self, _url: &str, video_id: &str, scope: &str) -> Vec<String> {
            vec![format!("fake:{video_id}:{scope}")]
        }

        fn merge_fallback(&self, mut partial: VideoMeta, fallback: VideoMeta) -> VideoMeta {
            partial.formats = fallback.formats;
            partial.audio_formats = fallback.audio_formats;
            partial
        }

        fn log_subject(&self, url: &str) -> Option<String> {
            Some(url.to_string())
        }

        async fn fast_metadata(
            &self,
            _ctx: &ResolveCtx<'_>,
            url: &str,
            emit_partial: &(dyn Fn(VideoMeta) -> bool + Send + Sync),
            emit_formats_progress: &(dyn Fn(VideoMeta) + Send + Sync),
        ) -> Option<FastResolve> {
            self.fast_calls.fetch_add(1, Ordering::SeqCst);
            let meta = VideoMeta {
                title: url.into(),
                ..fake_meta()
            };
            // The impl calls the gate exactly once, on the partial, the way
            // bilibili calls it when the view resolves.
            if !emit_partial(meta.clone()) {
                return None;
            }
            if let Some((active, target)) = &self.supersede_active_to {
                active.store(*target, Ordering::SeqCst);
            }
            if self.fast_formats {
                let progress = VideoMeta {
                    formats: vec![models::FormatOption {
                        format_id: "80".into(),
                        label: "fake".into(),
                        height: Some(1080),
                        fps: Some(30),
                        tbr: Some(2000.0),
                        hires: false,
                    }],
                    ..meta.clone()
                };
                emit_formats_progress(progress);
                Some(FastResolve {
                    meta,
                    formats: Some((vec![], vec![])),
                })
            } else {
                Some(FastResolve {
                    meta,
                    formats: None,
                })
            }
        }
    }

    struct Harness {
        downloads: DownloadManager,
        events: CapturedEvents,
        active: Arc<AtomicU64>,
        seq: Arc<AtomicU64>,
        ytdlp_cfg: YtDlpConfig,
        _root: tempfile::TempDir,
    }

    fn harness() -> Harness {
        let root = tempfile::tempdir().unwrap();
        let db = crate::db::Db::open_with_outcome(&root.path().join("jobs.db"))
            .unwrap()
            .0;
        let (emitter, _rx) = ChannelProgressEmitter::new();
        let settings = AppSettings {
            save_dir: root.path().join("save").to_string_lossy().into(),
            ..AppSettings::default()
        };
        let downloads = DownloadManager::new(
            db,
            settings,
            Arc::new(UnusedDownloader),
            Arc::new(emitter),
            Arc::new(ChildRegistry::new()),
            root.path().join("work"),
        )
        .unwrap();
        Harness {
            downloads,
            events: CapturedEvents::new(),
            active: Arc::new(AtomicU64::new(0)),
            seq: Arc::new(AtomicU64::new(0)),
            ytdlp_cfg: YtDlpConfig {
                yt_dlp_path: root.path().join("no-such-yt-dlp"),
                ffmpeg_path: None,
                deno_path: None,
            },
            _root: root,
        }
    }

    async fn run(
        platform: &FakePlatform,
        harness: &Harness,
        force: bool,
        request_id: Option<u64>,
    ) -> AppResult<VideoMeta> {
        let client = crate::test_http_client();
        let ctx = ResolveCtx {
            client: &client,
            cookie_header: None,
            session_rejected: None,
        };
        run_resolve(ResolveTask {
            platform,
            kind: platform::Platform::Bilibili,
            events: &harness.events,
            downloads: &harness.downloads,
            active: harness.active.as_ref(),
            seq: harness.seq.as_ref(),
            ytdlp_cfg: &harness.ytdlp_cfg,
            cookies_path: None,
            ctx: &ctx,
            url: "https://fake.example/watch/FAKE1".into(),
            force,
            request_id,
            now: 1_800_000_000,
        })
        .await
    }

    #[tokio::test]
    async fn stale_supplied_request_id_is_cancelled_before_fast_path_or_sweep() {
        let h = harness();
        h.downloads
            .upsert_resolve_cache("fake:FAKE1:guest_g4", &fake_meta(), 1_800_000_000)
            .unwrap();
        let platform = FakePlatform::new(true);
        h.seq.store(5, Ordering::SeqCst);
        h.active.store(5, Ordering::SeqCst);

        // Even a fresh cache entry must not answer a superseded request.
        let cached_err = run(&platform, &h, false, Some(3)).await.unwrap_err();
        assert!(
            matches!(
                cached_err,
                AppError::Ipc {
                    kind: crate::error::ErrorKind::Cancelled,
                    ..
                }
            ),
            "a stale id must cancel before cache lookup, got: {cached_err:?}"
        );

        let err = run(&platform, &h, true, Some(3)).await.unwrap_err();

        assert!(
            matches!(
                err,
                AppError::Ipc {
                    kind: crate::error::ErrorKind::Cancelled,
                    ..
                }
            ),
            "a superseded supplied id must be cancelled, got: {err:?}"
        );
        assert_eq!(
            platform.calls(),
            0,
            "the stale request must not run the fast path"
        );
        assert_eq!(
            h.active.load(Ordering::SeqCst),
            5,
            "the newer active id must stay in place"
        );
        assert!(h.events.meta_events().is_empty());
    }

    /// RT-3: run_resolve's sweep is bounded by the claim-time metadata
    /// sequence, so a child registered after the snapshot (a newer request's)
    /// survives while an older registration is reaped.
    #[cfg(unix)]
    #[tokio::test]
    async fn resolve_sweep_spares_a_newer_requests_child() {
        let h = harness();
        let children = h.downloads.child_registry();

        // Bump META_SEQ so sequence 0 is provably older than any snapshot.
        let mut bump = tokio::process::Command::new("printf");
        bump.arg("x");
        crate::ytdlp::run_registered_output(
            children,
            "test",
            bump,
            Duration::from_secs(5),
            crate::ytdlp::WAIT_EXIT_GRACE,
        )
        .await
        .unwrap();
        let older_key = "meta:resolve:bilibili:0".to_string();
        let newer_key = format!("meta:resolve:bilibili:{}", u64::MAX);
        let spawn = || {
            tokio::process::Command::new("sleep")
                .arg("30")
                .kill_on_drop(true)
                .spawn()
                .unwrap()
        };
        crate::ytdlp::register_child(children, &older_key, 0, spawn()).unwrap();
        crate::ytdlp::register_child(children, &newer_key, 0, spawn()).unwrap();

        let platform = FakePlatform::new(true);
        h.seq.store(1, Ordering::SeqCst);
        h.active.store(1, Ordering::SeqCst);
        let meta = run(&platform, &h, true, Some(1)).await.unwrap();
        assert_eq!(meta.id, "FAKE1");

        let remaining: Vec<String> = children.lock().unwrap().keys().cloned().collect();
        assert!(
            !remaining.contains(&older_key),
            "the older registration must be swept: {remaining:?}"
        );
        assert!(
            remaining.contains(&newer_key),
            "a newer request's child must survive the older claim's sweep: {remaining:?}"
        );
        assert!(crate::ytdlp::kill_registered_child(children, &newer_key, 0).await);
    }

    #[test]
    fn youtube_conflict_video_id_prefers_url_and_falls_back_to_valid_id() {
        assert_eq!(
            resolve_youtube_conflict_video_id(
                Some("https://www.youtube.com/watch?v=dQw4w9WgXcQ"),
                "dQw4w9WgXcQ"
            )
            .unwrap(),
            "dQw4w9WgXcQ"
        );
        // Legacy payload without a URL still checks by a valid 11-char id.
        assert_eq!(
            resolve_youtube_conflict_video_id(None, "dQw4w9WgXcQ").unwrap(),
            "dQw4w9WgXcQ"
        );
        assert!(
            resolve_youtube_conflict_video_id(None, "short").is_err(),
            "an invalid id without URL must be rejected"
        );
        assert!(
            resolve_youtube_conflict_video_id(
                Some("https://www.youtube.com/watch?v=dQw4w9WgXcQ"),
                "aaaaaaaaaaa"
            )
            .is_err(),
            "mismatched supplied id must be rejected"
        );
        assert!(
            resolve_youtube_conflict_video_id(
                Some("https://www.bilibili.com/video/BV1xx411c7mD"),
                "dQw4w9WgXcQ"
            )
            .is_err(),
            "a foreign-platform URL must not fall back to the supplied id"
        );
        assert!(
            resolve_youtube_conflict_video_id(
                Some("https://www.youtube.com/playlist?list=PL1"),
                "dQw4w9WgXcQ"
            )
            .is_err(),
            "an unparseable YouTube URL must not fall back to the supplied id"
        );
    }

    /// A fresh cache hit must short-circuit everything: no fast-path call,
    /// no events (the pre-B21 inline flow returned before any emit too).
    #[tokio::test]
    async fn a_fresh_cache_hit_skips_the_fast_path_and_emits_nothing() {
        let h = harness();
        let cached = fake_meta();
        h.downloads
            .upsert_resolve_cache("fake:FAKE1:guest_g4", &cached, 1_800_000_000)
            .unwrap();
        let platform = FakePlatform::new(true);

        let meta = run(&platform, &h, false, None).await.unwrap();

        assert_eq!(meta.id, "FAKE1");
        assert_eq!(platform.calls(), 0, "the fast path must not run");
        assert!(
            h.events.meta_events().is_empty(),
            "a cache hit emits nothing: {:?}",
            h.events.meta_events()
        );
    }

    /// The happy fast path: partial (gated through), progress (ungated),
    /// complete, and the cache write the next resolve's hit reads.
    #[tokio::test]
    async fn a_fast_resolve_emits_partial_progress_complete_and_writes_cache() {
        let h = harness();
        let platform = FakePlatform::new(true);

        let meta = run(&platform, &h, true, None).await.unwrap();

        assert_eq!(meta.id, "FAKE1");
        let events = h.events.meta_events();
        let names: Vec<&'static str> = events.iter().map(|(e, _)| *e).collect();
        assert_eq!(
            names,
            [
                RESOLVE_PARTIAL_EVENT,
                RESOLVE_FORMATS_PROGRESS_EVENT,
                RESOLVE_COMPLETE_EVENT
            ],
            "the event sequence must be partial → progress → complete: {names:?}"
        );
        let (_, complete_id) = events.last().unwrap();
        assert_eq!(*complete_id, 1, "the orchestrator allocated id 1");
        assert!(
            h.downloads
                .get_resolve_cache("fake:FAKE1:guest_g4")
                .unwrap()
                .is_some(),
            "the resolve must write its cache entry"
        );
    }

    /// B12's gate, now pinned behaviorally: a resolve whose id is already
    /// stale returns cancelled before the fallback spawn (the sidecar path
    /// in this harness does not exist — a spawn would surface a different
    /// error), the partial event stays gated off, and no complete fires.
    #[tokio::test]
    async fn a_superseded_resolve_cancels_with_the_partial_gated_off() {
        let h = harness();
        let platform = FakePlatform::new(false);

        let err = run(&platform, &h, true, Some(99)).await.unwrap_err();

        assert!(
            err.to_string().contains("解析已取消"),
            "the stale resolve must be cancelled, got: {err}"
        );
        let events = h.events.meta_events();
        assert!(
            !events.iter().any(|(e, _)| *e == RESOLVE_PARTIAL_EVENT),
            "the partial event is gated on is_current: {events:?}"
        );
        assert!(
            !events.iter().any(|(e, _)| *e == RESOLVE_COMPLETE_EVENT),
            "a cancelled resolve never completes: {events:?}"
        );
    }

    /// The gating asymmetry, pinned: a resolve superseded mid-flight
    /// (after the partial gate passed) still emits its progress events —
    /// they are ungated, the frontend filters stale request ids — but the
    /// complete event never fires and the run ends cancelled.
    #[tokio::test]
    async fn a_midflight_superseded_resolve_keeps_progress_but_never_completes() {
        let h = harness();
        let platform = FakePlatform {
            fast_formats: true,
            fast_calls: AtomicU64::new(0),
            supersede_active_to: Some((Arc::clone(&h.active), 999)),
        };

        let err = run(&platform, &h, true, None).await.unwrap_err();

        assert!(err.to_string().contains("解析已取消"));
        let events = h.events.meta_events();
        assert_eq!(
            events,
            vec![
                (RESOLVE_PARTIAL_EVENT, 1),
                (RESOLVE_FORMATS_PROGRESS_EVENT, 1)
            ],
            "partial (was current) and progress (ungated) fire; complete never does: {events:?}"
        );
    }

    /// The fallback with a partial present: a failed yt-dlp run keeps the
    /// rendered card (Ok) and tells the UI formats failed — the killed
    /// resolve's contract, now driven by the fake.
    #[tokio::test]
    async fn a_failed_fallback_with_a_partial_emits_formats_failed_and_keeps_the_card() {
        let h = harness();
        let platform = FakePlatform::new(false);

        let meta = run(&platform, &h, true, None).await.unwrap();

        assert_eq!(meta.id, "FAKE1", "the partial must survive the failure");
        assert!(
            !h.events.formats_failed.lock().unwrap().is_empty(),
            "formats_failed must tell the UI formats finished loading"
        );
        let events = h.events.meta_events();
        assert!(
            !events.iter().any(|(e, _)| *e == RESOLVE_COMPLETE_EVENT),
            "a fallback failure never completes: {events:?}"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn youtube_resolve_runs_through_the_ytdlp_path_and_uses_platform_cache_keys() {
        use std::os::unix::fs::PermissionsExt;

        let mut h = harness();
        let dir = h._root.path();
        let script = dir.join("fake-yt-dlp");
        let deno = dir.join("deno");
        let args_file = dir.join("args.txt");
        std::fs::write(&deno, b"x").unwrap();
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"{}\"\n\
                 printf '%s' '{{\"id\":\"dQw4w9WgXcQ\",\"title\":\"demo\",\
                 \"webpage_url\":\"https://www.youtube.com/watch?v=dQw4w9WgXcQ\",\
                 \"live_status\":\"not_live\",\"formats\":[\
                 {{\"format_id\":\"299\",\"height\":1080,\"fps\":60,\"vcodec\":\"avc1.64002A\",\"acodec\":\"none\",\"tbr\":3557.8,\"protocol\":\"https\"}},\
                 {{\"format_id\":\"251\",\"vcodec\":\"none\",\"acodec\":\"opus\",\"abr\":128.7,\"tbr\":128.7,\"protocol\":\"https\"}}                 ]}}'\n",
                args_file.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        h.ytdlp_cfg.yt_dlp_path = script;
        h.ytdlp_cfg.deno_path = Some(deno);

        let platform = crate::platform::YoutubePlatform::new();
        let client = crate::test_http_client();
        let ctx = ResolveCtx {
            client: &client,
            cookie_header: None,
            session_rejected: None,
        };
        let meta = run_resolve(ResolveTask {
            platform: &platform,
            kind: platform::Platform::YouTube,
            events: &h.events,
            downloads: &h.downloads,
            active: &h.active,
            seq: &h.seq,
            ytdlp_cfg: &h.ytdlp_cfg,
            cookies_path: None,
            ctx: &ctx,
            url: "https://youtu.be/dQw4w9WgXcQ?t=1&list=PL1".into(),
            force: true,
            request_id: None,
            now: 1_800_000_000,
        })
        .await
        .unwrap();
        assert_eq!(meta.platform, "youtube");
        assert_eq!(meta.id, "dQw4w9WgXcQ");
        assert!(
            !meta.formats.is_empty(),
            "normalized video formats expected"
        );
        assert!(
            meta.formats
                .iter()
                .all(|f| f.format_id.contains('+') || f.format_id.contains('/')),
            "video selectors are backend-built: {:?}",
            meta.formats
        );
        assert_eq!(
            meta.audio_formats
                .iter()
                .map(|f| f.format_id.as_str())
                .collect::<Vec<_>>(),
            ["251"]
        );
        assert!(
            h.downloads
                .get_resolve_cache("youtube:dQw4w9WgXcQ:guest_g4")
                .unwrap()
                .is_some(),
            "YouTube cache must use its platform-prefixed key with guest scope"
        );
        let recorded = std::fs::read_to_string(&args_file).unwrap();
        assert!(recorded.contains("--no-playlist"));
        assert!(!recorded.contains("--cookies"));
        assert!(recorded.contains("https://www.youtube.com/watch?v=dQw4w9WgXcQ"));
        assert!(
            h.events
                .meta_events()
                .iter()
                .any(|(event, _)| *event == RESOLVE_COMPLETE_EVENT),
            "YouTube resolve must emit complete"
        );
    }
}

#[cfg(test)]
mod bilibili_favorites_command_tests {
    use super::*;
    use crate::bilibili_favorites::test_support::TestServer;
    use std::fs;

    const SENTINEL: &str = "sentinel-cookie-value";

    fn logged_in_auth(cache: &Path) -> AuthManager {
        let auth = AuthManager::new(cache.to_path_buf());
        auth.save_cookies_from_webview(vec![Cookie {
            domain: ".bilibili.com".into(),
            include_subdomains: true,
            path: "/".into(),
            secure: true,
            expiration: 0,
            name: "SESSDATA".into(),
            value: SENTINEL.into(),
        }])
        .unwrap();
        auth
    }

    #[tokio::test]
    async fn marked_possibly_expired_auth_rejects_cookie_header_without_network() {
        let dir = tempfile::tempdir().unwrap();
        let auth = logged_in_auth(dir.path());
        assert!(auth.mark_possibly_expired(auth.session_revision()));
        let err = bilibili_cookie_header(&auth).unwrap_err();
        assert!(
            crate::bilibili_favorites::is_login_required_error(&err),
            "a persisted possibly_expired marker must keep favorites gated"
        );
        assert_eq!(auth.auth_status(), AuthStatus::PossiblyExpired);
    }

    fn nav_body() -> String {
        serde_json::json!({
            "code": 0,
            "data": {
                "isLogin": true,
                "mid": 42,
                "uname": "tester",
                "wbi_img": {
                    "img_url": "https://i0.hdslb.com/bfs/wbi/7cd084941338484aae1ad9425b84077c.png",
                    "sub_url": "https://i0.hdslb.com/bfs/wbi/4932caff0ff746eab6f01bf08b70ac45.png"
                }
            }
        })
        .to_string()
    }

    fn folders_body() -> String {
        serde_json::json!({
            "code": 0,
            "data": {"list": [{"id": 99, "title": "收藏夹", "media_count": 1, "attr": 1}]}
        })
        .to_string()
    }

    fn watchlater_body() -> String {
        serde_json::json!({
            "code": 0,
            "data": {
                "count": 1,
                "list": [{
                    "bvid": "BV1xx411c7mD",
                    "title": "稍后",
                    "pic": "//i0.hdslb.com/a.jpg",
                    "duration": 61,
                    "owner": {"name": "UP"},
                    "state": 0,
                    "stat": {"view": 5},
                    "add_at": 1700
                }]
            }
        })
        .to_string()
    }

    fn video_body() -> String {
        serde_json::json!({
            "code": 0,
            "data": {
                "info": {"media_count": 1},
                "has_more": false,
                "medias": [{
                    "bvid": "BV1xx411c7mD",
                    "title": "demo",
                    "duration": 10
                }]
            }
        })
        .to_string()
    }

    #[tokio::test]
    async fn favorites_read_commands_do_not_touch_existing_cookies_file() {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path().join("cache");
        fs::create_dir_all(&cache).unwrap();
        let auth = logged_in_auth(&cache);
        let jar = cache.join("cookies.txt");
        fs::write(&jar, "original-jar-contents").unwrap();
        let before = fs::metadata(&jar).unwrap().modified().unwrap();

        let server = TestServer::start(vec![
            (200, nav_body()),
            (200, folders_body()),
            (200, nav_body()),
            (200, video_body()),
        ]);
        let client = crate::test_http_client();
        let folders = bilibili_favorites_folders_for(&client, &auth, server.base_url())
            .await
            .unwrap();
        assert_eq!(folders.len(), 1);
        assert_eq!(folders[0].id, 99);
        assert!(folders[0].is_private);

        let page = bilibili_favorite_videos_for(
            &client,
            &auth,
            server.base_url(),
            99,
            1,
            Some("mtime".into()),
            Some("猫".into()),
        )
        .await
        .unwrap();
        assert_eq!(page.items.len(), 1);

        for _ in 0..4 {
            let request = server.next();
            assert_eq!(
                request.cookie.as_deref(),
                Some("SESSDATA=sentinel-cookie-value")
            );
            assert_eq!(
                request.referer.as_deref(),
                Some("https://www.bilibili.com/")
            );
        }
        assert_eq!(fs::read_to_string(&jar).unwrap(), "original-jar-contents");
        assert_eq!(fs::metadata(&jar).unwrap().modified().unwrap(), before);
    }

    #[tokio::test]
    async fn watchlater_read_does_not_create_cookies_file() {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path().join("cache");
        fs::create_dir_all(&cache).unwrap();
        let auth = logged_in_auth(&cache);
        let jar = cache.join("cookies.txt");
        assert!(!jar.exists());

        let server = TestServer::start(vec![(200, watchlater_body())]);
        let page = bilibili_watchlater_for(
            &crate::test_http_client(),
            &auth,
            server.base_url(),
            None,
            None,
        )
        .await
        .unwrap();
        assert_eq!(page.items.len(), 1);
        let request = server.next();
        assert_eq!(request.url, "/x/v2/history/toview");
        assert_eq!(
            request.cookie.as_deref(),
            Some("SESSDATA=sentinel-cookie-value")
        );
        assert!(!jar.exists(), "read path must not materialize cookies.txt");
    }

    #[tokio::test]
    async fn watchlater_for_filters_and_sorts_fetched_items() {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path().join("cache");
        fs::create_dir_all(&cache).unwrap();
        let auth = logged_in_auth(&cache);
        let body = serde_json::json!({
            "code": 0,
            "data": {
                "count": 4,
                "list": [
                    {
                        "bvid": "BV1xx411c7mF", "title": "Cat 合集", "owner": {"name": "UP乙"},
                        "state": 0, "stat": {"view": 99}, "add_at": 200
                    },
                    {
                        "bvid": "BV1xx411c7mH", "title": "CAT 无数据", "owner": {"name": "UP丙"},
                        "state": 0
                    },
                    {
                        "bvid": "BV1xx411c7mE", "title": "Dog 训练", "owner": {"name": "CatUp"},
                        "state": 0, "stat": {"view": 20}, "add_at": 300
                    },
                    {
                        "bvid": "BV1xx411c7mD", "title": "猫 日常", "owner": {"name": "UP甲"},
                        "state": 0, "stat": {"view": 5}, "add_at": 100
                    }
                ]
            }
        })
        .to_string();
        let server = TestServer::start(vec![(200, body.clone()), (200, body)]);
        let client = crate::test_http_client();

        let page = bilibili_watchlater_for(
            &client,
            &auth,
            server.base_url(),
            Some("view".into()),
            Some("cat".into()),
        )
        .await
        .unwrap();
        assert_eq!(
            page.items
                .iter()
                .map(|item| item.bvid.as_str())
                .collect::<Vec<_>>(),
            vec!["BV1xx411c7mF", "BV1xx411c7mE", "BV1xx411c7mH"]
        );
        assert_eq!(page.total, 4);
        assert_eq!(server.next().url, "/x/v2/history/toview");

        let page = bilibili_watchlater_for(
            &client,
            &auth,
            server.base_url(),
            Some("mtime".into()),
            Some("cat".into()),
        )
        .await
        .unwrap();
        assert_eq!(
            page.items
                .iter()
                .map(|item| item.bvid.as_str())
                .collect::<Vec<_>>(),
            vec!["BV1xx411c7mE", "BV1xx411c7mF", "BV1xx411c7mH"]
        );
        assert_eq!(page.total, 4);
        assert_eq!(server.next().url, "/x/v2/history/toview");
    }

    #[tokio::test]
    async fn favorites_commands_reject_bad_inputs_and_logged_out_before_network() {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path().join("cache");
        fs::create_dir_all(&cache).unwrap();
        let auth = AuthManager::new(cache);
        let client = crate::test_http_client();
        let unreachable = "http://127.0.0.1:9";
        assert!(
            crate::bilibili_favorites::is_login_required_error(
                &bilibili_cookie_header(&auth).unwrap_err()
            ),
            "the local missing-session guard must use the typed auth_expired kind"
        );

        for message in [
            bilibili_favorites_folders_for(&client, &auth, unreachable)
                .await
                .unwrap_err()
                .to_string(),
            bilibili_watchlater_for(&client, &auth, unreachable, None, None)
                .await
                .unwrap_err()
                .to_string(),
            bilibili_favorite_videos_for(&client, &auth, unreachable, 1, 1, None, None)
                .await
                .unwrap_err()
                .to_string(),
        ] {
            assert_eq!(message, "请先登录 B 站");
        }
        assert_eq!(
            bilibili_favorite_videos_for(&client, &auth, unreachable, 0, 1, None, None)
                .await
                .unwrap_err()
                .to_string(),
            "收藏夹 ID 无效"
        );
        assert_eq!(
            bilibili_favorite_videos_for(&client, &auth, unreachable, 1, 0, None, None)
                .await
                .unwrap_err()
                .to_string(),
            "收藏夹页码无效"
        );
        assert_eq!(
            bilibili_favorite_videos_for(
                &client,
                &auth,
                unreachable,
                1,
                1,
                Some("pubtime".into()),
                None
            )
            .await
            .unwrap_err()
            .to_string(),
            "不支持的收藏夹排序方式"
        );
        assert_eq!(
            bilibili_favorite_videos_for(
                &client,
                &auth,
                unreachable,
                1,
                1,
                None,
                Some("bad\nkeyword".into())
            )
            .await
            .unwrap_err()
            .to_string(),
            "搜索关键词包含无效字符"
        );
        assert_eq!(
            bilibili_watchlater_for(&client, &auth, unreachable, Some("pubtime".into()), None)
                .await
                .unwrap_err()
                .to_string(),
            "不支持的收藏夹排序方式"
        );
        assert_eq!(
            bilibili_watchlater_for(
                &client,
                &auth,
                unreachable,
                None,
                Some("bad\nkeyword".into())
            )
            .await
            .unwrap_err()
            .to_string(),
            "搜索关键词包含无效字符"
        );
    }

    #[test]
    fn favorites_commands_emit_possibly_expired_on_login_required() {
        let src = include_str!("commands.rs").replace("\r\n", "\n");
        let needle = [
            "notify_login_required(",
            "&window, &state.auth, session_revision, result)",
        ]
        .concat();
        assert_eq!(
            src.matches(&needle).count(),
            3,
            "all three favorites commands must surface backend -101 to AuthChip"
        );
        let revision_needle =
            ["let session_revision = state.auth.", "session_revision();"].concat();
        assert_eq!(
            src.matches(&revision_needle).count(),
            4,
            "the three favorites commands and resolve_url must capture the session revision before the request"
        );
        assert!(
            src.contains("emit(\"auth://status\", models::AuthStatus::PossiblyExpired)"),
            "the helper must emit possibly_expired so AuthChip leaves the stale logout state"
        );
        assert!(
            src.contains("auth.mark_possibly_expired(session_revision)"),
            "the helper must guard against stale -101 responses by revision"
        );
    }

    /// The resolve fast path falls back to yt-dlp instead of failing, so a
    /// -101 from view/playurl has no thrown error to branch on: the
    /// `ResolveCtx` hook is the only way the main download flow can mark a
    /// dead session, and it must be wired to the same marking helper.
    #[test]
    fn resolve_url_reports_a_rejected_session_to_the_auth_manager() {
        let src = include_str!("commands.rs").replace("\r\n", "\n");
        let body = src
            .split("\npub async fn resolve_url(")
            .nth(1)
            .expect("resolve_url present")
            .split("\n}\n")
            .next()
            .expect("resolve_url body");
        assert!(
            body.contains("session_rejected: Some(&session_rejected)"),
            "resolve must hand the fast path a session-rejected hook"
        );
        assert!(
            body.contains(
                "mark_session_possibly_expired(&emit_app, &state.auth, session_revision)"
            ),
            "the hook must mark the session for the revision the request started under"
        );
    }

    #[test]
    fn watchlater_command_forwards_order_and_keyword_positionally() {
        let src = include_str!("commands.rs").replace("\r\n", "\n");
        let wrapper = src
            .split("pub async fn bilibili_watchlater(")
            .nth(1)
            .expect("bilibili_watchlater command")
            .split("\n}\n")
            .next()
            .expect("bilibili_watchlater body");
        let expected_signature =
            ["order: Option<String>,", "keyword: Option<String>,"].join("\n    ");
        assert!(
            wrapper.contains(&expected_signature),
            "the command must accept order before keyword"
        );
        let expected_call = [
            "crate::bilibili_favorites::API_BASE,",
            "        order,",
            "        keyword,",
        ]
        .join("\n");
        assert!(
            wrapper.contains(&expected_call),
            "the wrapper must forward order before keyword"
        );
    }

    #[test]
    fn favorites_read_helpers_never_call_materialize_cookies() {
        let src = include_str!("commands.rs").replace("\r\n", "\n");
        for signature in [
            "\nfn bilibili_cookie_header(",
            "\nasync fn bilibili_favorites_folders_for(",
            "\nasync fn bilibili_favorite_videos_for(",
            "\nasync fn bilibili_watchlater_for(",
        ] {
            let body = src
                .split(signature)
                .nth(1)
                .unwrap_or_else(|| panic!("missing {signature}"))
                .split("\n}\n")
                .next()
                .expect("function body");
            assert!(
                !body.contains("materialize_cookies_file"),
                "{signature} must stay on the in-memory cookie header path"
            );
        }
    }

    #[test]
    fn resolve_url_binds_the_cookie_jar_and_header_to_one_locked_read() {
        let src = include_str!("commands.rs").replace("\r\n", "\n");
        let body = src
            .split("\npub async fn resolve_url(")
            .nth(1)
            .expect("resolve_url present")
            .split("\n}\n")
            .next()
            .expect("resolve_url body");
        assert!(
            body.contains("state.auth.materialize_cookies_with_header()?"),
            "resolve must take jar and header from the single locked session read"
        );
        assert!(!body.contains("usable_cookies"));
        assert!(!body.contains("materialize_cookies_file_from"));
    }
}

/// The auto-update switch's immediate effects live in `save_settings_impl`
/// (the command itself needs a window); a fake backend observes the service
/// the switch drives.
#[cfg(test)]
mod save_settings_tests {
    use super::*;
    use crate::updater::{
        InstallFailure, UpdateBackend, UpdateCandidate, UpdateHost, UpdatePhase, UpdateStatus,
        UpdateTimeouts, UpdaterService,
    };
    use std::time::Duration;

    struct SilentHost;

    impl UpdateHost for SilentHost {
        fn emit(&self, _status: &UpdateStatus) {}

        fn restart(&self) {}

        fn active_jobs(&self) -> Result<u32, String> {
            Ok(0)
        }
    }

    /// Every check finds an update; the download either hangs forever (the
    /// phase stays Downloading until the switch discards it) or completes
    /// at once (the phase reaches Ready).
    struct FakeBackend {
        hang_download: bool,
    }

    #[async_trait::async_trait]
    impl UpdateBackend for FakeBackend {
        async fn check(&self, _timeout: Duration) -> Result<Option<UpdateCandidate>, String> {
            Ok(Some(UpdateCandidate {
                version: "9.9.9".into(),
                notes: None,
                handle: Arc::new(()),
            }))
        }

        async fn download(
            &self,
            _candidate: &UpdateCandidate,
            _on_chunk: Box<dyn FnMut(usize, Option<u64>) + Send>,
            _timeout: Duration,
        ) -> Result<Vec<u8>, String> {
            if self.hang_download {
                return std::future::pending().await;
            }
            Ok(vec![1, 2, 3])
        }

        fn install(
            &self,
            _candidate: &UpdateCandidate,
            _bytes: &[u8],
        ) -> Result<(), InstallFailure> {
            Err(InstallFailure::Retry("not in this test".into()))
        }
    }

    /// A supported service whose update check already found a candidate and
    /// auto-update is off: the state the settings page starts from.
    async fn state_with_available_update(hang_download: bool) -> (tempfile::TempDir, AppState) {
        let (root, mut state) =
            super::openable_roots_delete_tests::state_with_history(|_| Vec::new());
        state.updater = Arc::new(UpdaterService::new(
            "0.4.10".into(),
            true,
            Arc::clone(&state.settings),
            Arc::new(SilentHost),
            Arc::new(FakeBackend { hang_download }),
            UpdateTimeouts::default(),
        ));
        let status = state.updater.check(false).await.unwrap();
        assert_eq!(status.phase, UpdatePhase::Available);
        assert!(
            !status.auto_update_enabled,
            "precondition: the switch is off"
        );
        (root, state)
    }

    fn save_with_auto_update(state: &AppState, enabled: bool) {
        let mut next = state.settings.lock().unwrap().clone();
        next.auto_update_enabled = enabled;
        save_settings_impl(state, next).unwrap();
    }

    async fn wait_for_phase(updater: &UpdaterService, phase: UpdatePhase) {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            let status = updater.snapshot();
            if status.phase == phase {
                return;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "timed out waiting for {phase:?}; saw {:?}",
                status.phase
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    /// Turning the switch on with an update already known starts its
    /// download at once; turning it off discards the in-flight download
    /// and the service returns to Available.
    #[tokio::test]
    async fn switch_on_starts_the_download_and_switch_off_discards_it() {
        let (_root, state) = state_with_available_update(true).await;

        save_with_auto_update(&state, true);
        assert_eq!(
            state.updater.snapshot().phase,
            UpdatePhase::Downloading,
            "switching on must start the known update's download immediately"
        );

        save_with_auto_update(&state, false);
        assert_eq!(
            state.updater.snapshot().phase,
            UpdatePhase::Available,
            "switching off must discard the in-flight download"
        );
    }

    /// A package that finished downloading (Ready) is discarded by the same
    /// switch: nothing the user declined stays staged for install.
    #[tokio::test]
    async fn switch_off_discards_a_ready_package() {
        let (_root, state) = state_with_available_update(false).await;

        save_with_auto_update(&state, true);
        wait_for_phase(&state.updater, UpdatePhase::Ready).await;

        save_with_auto_update(&state, false);
        assert_eq!(
            state.updater.snapshot().phase,
            UpdatePhase::Available,
            "switching off must discard the ready package"
        );
        assert!(
            state.updater.request_install(true).is_err(),
            "a discarded package must leave nothing to install"
        );
    }

    /// A save that leaves the switch alone must not touch the download
    /// state: with auto-update off, a manually downloaded package (Ready)
    /// survives an unrelated settings save — the switch is the sole trigger.
    #[tokio::test]
    async fn an_unrelated_save_leaves_the_update_state_alone() {
        let (_root, state) = state_with_available_update(false).await;
        state.updater.start_download().unwrap();
        wait_for_phase(&state.updater, UpdatePhase::Ready).await;

        let mut other = state.settings.lock().unwrap().clone();
        other.skip_existing = !other.skip_existing;
        save_settings_impl(&state, other).unwrap();
        assert_eq!(
            state.updater.snapshot().phase,
            UpdatePhase::Ready,
            "only the switch may discard a ready package"
        );
    }
}

/// Offline package backfill: a done Bilibili video row (v0.5.0 rows carry no
/// manifest, logged-out downloads skipped the subtitles) re-generates the
/// package beside its existing output file and persists the manifest without
/// moving the row's completion time.
#[cfg(test)]
mod offline_package_backfill_tests {
    use super::openable_roots_delete_tests::state_with_history;
    use super::*;
    use crate::bilibili_favorites::test_support::TestServer;
    use crate::models::{PackageArtifactKind, PackageArtifactStatus};

    fn done_job(id: &str, output: &Path) -> DownloadJob {
        DownloadJob {
            id: id.into(),
            url: "https://www.bilibili.com/video/BV1xx411c7mD".into(),
            video_id: "BV1xx411c7mD".into(),
            page_index: 1,
            format_id: "80".into(),
            audio_format: None,
            title: "示例视频".into(),
            uploader: "UP主".into(),
            output_template: "%(title)s.%(ext)s".into(),
            status: JobStatus::Done,
            progress: 1.0,
            error: None,
            output_path: Some(output.to_string_lossy().into()),
            thumbnail_url: None,
            duration_secs: Some(120),
            file_size: None,
            created_at: None,
            batch_id: None,
            platform: "bilibili".into(),
            updated_at: None,
            package: None,
        }
    }

    #[tokio::test]
    async fn backfill_generates_the_package_beside_an_existing_output_file() {
        let (root, state) = state_with_history(|root| {
            let save = root.join("save");
            std::fs::create_dir_all(&save).unwrap();
            std::fs::write(save.join("demo.mp4"), b"video").unwrap();
            vec![done_job("job-backfill", &save.join("demo.mp4"))]
        });
        let before = state
            .downloads
            .find("job-backfill")
            .unwrap()
            .unwrap()
            .updated_at
            .expect("a fresh row carries an updated_at");
        let server = TestServer::start(vec![
            (
                200,
                serde_json::json!({
                    "code": 0,
                    "data": {
                        "pages": [{"cid": 4242}],
                        "desc": "简介",
                        "owner": {"name": "view UP"},
                        "tname": "知识"
                    }
                })
                .to_string(),
            ),
            (
                200,
                "<?xml version=\"1.0\"?><i><d p=\"1.0,1,25,16777215,0,0,0,0\">hi</d></i>"
                    .to_string(),
            ),
        ]);

        let updated = backfill_offline_package_at(&state, "job-backfill", server.base_url())
            .await
            .unwrap();

        let package = updated.package.as_ref().expect("manifest persisted");
        assert_eq!(package.artifacts.len(), 4);
        assert_eq!(package.artifacts[0].kind, PackageArtifactKind::Subtitle);
        assert_eq!(package.artifacts[0].status, PackageArtifactStatus::Skipped);
        assert_eq!(
            package.artifacts[0].message.as_deref(),
            Some("未登录，未下载字幕")
        );
        assert_eq!(package.artifacts[1].kind, PackageArtifactKind::Danmaku);
        assert_eq!(package.artifacts[1].status, PackageArtifactStatus::Done);
        assert_eq!(package.artifacts[2].kind, PackageArtifactKind::Cover);
        assert_eq!(package.artifacts[2].status, PackageArtifactStatus::Skipped);
        assert_eq!(package.artifacts[3].kind, PackageArtifactKind::Nfo);
        assert_eq!(package.artifacts[3].status, PackageArtifactStatus::Done);
        let save = root.path().join("save");
        assert!(save.join("demo.danmaku.ass").is_file());
        assert!(save.join("demo.nfo").is_file());
        // Persisted, not just in the returned value, and the completion time
        // the row had is unchanged by a backfill.
        let stored = state.downloads.find("job-backfill").unwrap().unwrap();
        assert_eq!(stored.package, updated.package);
        assert_eq!(stored.updated_at.as_deref(), Some(before.as_str()));
    }

    #[tokio::test]
    async fn backfill_rejects_ineligible_rows() {
        let (root, state) = state_with_history(|root| {
            let save = root.join("save");
            std::fs::create_dir_all(&save).unwrap();
            let mut audio = done_job("job-audio", &save.join("a.m4a"));
            audio.audio_format = Some("m4a".into());
            std::fs::write(save.join("a.m4a"), b"x").unwrap();
            let mut youtube = done_job("job-yt", &save.join("y.mp4"));
            youtube.platform = "youtube".into();
            std::fs::write(save.join("y.mp4"), b"x").unwrap();
            let mut running = done_job("job-running", &save.join("r.mp4"));
            running.status = JobStatus::Running;
            let missing = done_job("job-missing", &save.join("gone.mp4"));
            vec![audio, youtube, running, missing]
        });
        let _ = root;
        for (id, needle) in [
            ("job-audio", "纯音频"),
            ("job-yt", "只有 B 站视频"),
            ("job-running", "已完成"),
            ("job-missing", "输出文件不存在"),
        ] {
            let err = backfill_offline_package_impl(&state, id).await.unwrap_err();
            assert!(
                err.to_string().contains(needle),
                "{id}: unexpected error {err}"
            );
        }
        assert!(
            backfill_offline_package_impl(&state, "no-such-job")
                .await
                .is_err()
        );
    }
}
