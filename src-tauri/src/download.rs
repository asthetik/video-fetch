use std::collections::{HashMap, HashSet};
use std::fs;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use serde::Serialize;
use tauri::async_runtime::{self, JoinHandle};
use tokio::sync::{Semaphore, SemaphorePermit};

use crate::auth::AuthManager;
use crate::db::Db;
use crate::error::{AppError, AppResult};
use crate::fsutil;
use crate::models::{
    AppSettings, CancelAllResult, ClearFinishedResult, DownloadConflict, DownloadJob, JobConflict,
    JobStatus, OfflinePackage, PackageArtifactKind, PackageArtifactStatus, PauseAllResult,
    ResumeAllResult, VideoMeta,
};
use crate::naming;
use crate::ytdlp::{
    self, ChildRegistry, DownloadChildren, ProgressUpdate, YtDlpConfig, kill_download,
    kill_download_blocking,
};

/// Type-erased per-job bulk-op future: `run_bulk` awaits each op in turn
/// (serial semantics preserved), so the caller may pass any async op
/// (`cancel`/`pause`/`resume`) without naming the opaque async-fn type.
type BulkOpFuture<'a> =
    std::pin::Pin<Box<dyn std::future::Future<Output = AppResult<DownloadJob>> + Send + 'a>>;

pub const PROGRESS_EVENT: &str = "download://progress";

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct DownloadProgressEvent {
    pub id: String,
    pub progress: f64,
    pub status: JobStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub speed: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub eta: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub downloaded_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_bytes: Option<u64>,
    /// Persisted write time of the row the event describes (SQLite UTC
    /// datetime, millisecond precision): emitted only on terminal events
    /// (Done/Failed), where it carries the freshly written completion or
    /// failure time so the queue can re-rank before the debounced reload; an
    /// unrefreshed fallback row clears it rather than assert an outdated time.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
}

pub trait ProgressEmitter: Send + Sync {
    fn emit_progress(&self, event: DownloadProgressEvent);
}

#[cfg(test)]
pub struct ChannelProgressEmitter {
    tx: tokio::sync::mpsc::UnboundedSender<DownloadProgressEvent>,
}

#[cfg(test)]
impl ChannelProgressEmitter {
    pub fn new() -> (
        Self,
        tokio::sync::mpsc::UnboundedReceiver<DownloadProgressEvent>,
    ) {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        (Self { tx }, rx)
    }
}

#[cfg(test)]
impl ProgressEmitter for ChannelProgressEmitter {
    fn emit_progress(&self, event: DownloadProgressEvent) {
        let _ = self.tx.send(event);
    }
}

#[async_trait]
pub trait Downloader: Send + Sync {
    /// `token` is the runner token of the run asking for the download. A
    /// downloader that spawns a child process registers it under this token
    /// (see `ytdlp::register_child`), so every cleanup — including the panic
    /// path's, which runs where this future cannot — can kill exactly this
    /// run's registration and never a successor's.
    async fn run(
        &self,
        job: &DownloadJob,
        token: u64,
        on_progress: Box<dyn Fn(ProgressUpdate) + Send>,
    ) -> Result<PathBuf, String>;
}

/// Why a job was asked to stop. One map holds at most one kind per job; a
/// cancel must never be silently read as a pause or vice versa.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopKind {
    Cancel,
    Pause,
}

pub type StopFlags = Arc<Mutex<HashMap<String, StopKind>>>;

pub(crate) fn stop_kind_of(flags: &StopFlags, job_id: &str) -> Option<StopKind> {
    flags.lock().ok().and_then(|m| m.get(job_id).copied())
}

/// Which runner currently owns a job's row. `spawn_runner` mints the token the
/// task carries; pause/resume/retry/cancel retire it, as do the terminal row
/// writes, deletes and history clears — so a runner parked in a synchronous
/// stretch, where `abort()` cannot reach it, comes back to find it no longer
/// owns the job. Tokens come from one process-wide sequence, so a retired token
/// is never minted again.
pub type RunnerTokens = Arc<Mutex<HashMap<String, u64>>>;

/// The map holds plain ids and counters, so a poisoned lock still has sound
/// data: recovering beats swallowing the access (a mint that silently did
/// nothing would disarm the guard) and beats stranding the job.
pub(crate) fn lock_tokens(
    tokens: &RunnerTokens,
) -> std::sync::MutexGuard<'_, HashMap<String, u64>> {
    tokens.lock().unwrap_or_else(|e| e.into_inner())
}

/// Live runner handles by job, each tagged with the token of the runner that
/// owns it: a superseded runner finishing must not unregister the handle the
/// next pause needs for its immediate abort.
pub(crate) type RunningTasks = Arc<Mutex<HashMap<String, (u64, JoinHandle<()>)>>>;

/// Same recovery rule as the other plain-data locks: the map holds ids and
/// handles whose data survives a panic, so a poisoned lock must not disarm
/// the immediate abort on every later cancel/pause.
pub(crate) fn lock_running_tasks(
    tasks: &RunningTasks,
) -> std::sync::MutexGuard<'_, HashMap<String, (u64, JoinHandle<()>)>> {
    tasks.lock().unwrap_or_else(|e| e.into_inner())
}

/// True while `token` is still the token the job's row belongs to.
pub(crate) fn owns_job(tokens: &RunnerTokens, job_id: &str, token: u64) -> bool {
    lock_tokens(tokens).get(job_id).copied() == Some(token)
}

/// Job id → token of the runner relocating that job's finished product out of
/// the work dir. A successor spawned by a pause + immediate resume while a
/// cross-volume copy runs waits for the move to settle before it starts:
/// otherwise it relocates the same file beside the predecessor, or finds the
/// work dir already emptied by that move and downloads the video again.
pub type Relocations = Arc<Mutex<HashMap<String, u64>>>;

/// Same recovery rule as the other plain-data locks: the map holds ids and
/// counters, so a poisoned lock must not silently drop the registration that
/// makes a successor wait.
pub(crate) fn lock_relocations(
    relocations: &Relocations,
) -> std::sync::MutexGuard<'_, HashMap<String, u64>> {
    relocations.lock().unwrap_or_else(|e| e.into_inner())
}

/// Clears a job's relocation entry when the move settles, on error and unwind
/// too, but only while the entry is still this runner's. `job_id` is `None`
/// when the runner took no registration (another runner's move was already
/// registered).
struct RelocationGuard<'a> {
    manager: &'a DownloadManager,
    job_id: Option<String>,
    token: u64,
}

impl Drop for RelocationGuard<'_> {
    fn drop(&mut self) {
        let Some(job_id) = &self.job_id else {
            return;
        };
        let mut map = lock_relocations(&self.manager.relocating);
        if map.get(job_id).copied() == Some(self.token) {
            map.remove(job_id);
        }
    }
}

/// What the runner does at a checkpoint. A stop flag wins over ownership: a
/// cancelled job must end Failed even when a newer runner owns it. With no
/// flag, the three cases are — a cancel re-asserts the Failed row; a pause
/// returns silently (`pause()` already wrote Paused, and its row and work dir
/// must not be overwritten or removed); a runner that no longer owns the job
/// stands down the same way, leaving both to whoever took over.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StopDisposition {
    MarkCancelled,
    ReturnSilently,
    /// A newer command owns this job now (pause/resume/retry/cancel retired the
    /// runner's token). Like a pause, the runner must leave the row and the work
    /// dir alone — they belong to whoever took over.
    StandDown,
}

pub(crate) fn stop_disposition(kind: Option<StopKind>) -> Option<StopDisposition> {
    match kind {
        None => None,
        Some(StopKind::Cancel) => Some(StopDisposition::MarkCancelled),
        Some(StopKind::Pause) => Some(StopDisposition::ReturnSilently),
    }
}

/// The one home for user-facing stop messages: cancel()'s job error, the
/// downloader's Err text and logs all read from here.
pub(crate) fn stop_message(kind: StopKind) -> &'static str {
    match kind {
        StopKind::Cancel => "用户取消下载",
        StopKind::Pause => "用户暂停下载",
    }
}

/// Which jobs keep their work dir across cleanup. pub for the e2e harness,
/// which mirrors the production startup sequence (see `build_app_state`).
pub fn work_dir_keep_ids(jobs: &[DownloadJob]) -> Vec<String> {
    jobs.iter()
        .filter(|j| {
            matches!(
                j.status,
                JobStatus::Pending | JobStatus::Running | JobStatus::Failed | JobStatus::Paused
            )
        })
        .map(|j| j.id.clone())
        .collect()
}

/// A job row deleted concurrently (e.g. by `delete`) must surface as a Chinese
/// message, not a raw rusqlite "Query returned no rows".
fn missing_job_err() -> AppError {
    AppError::Message(crate::db::MISSING_JOB_MESSAGE.into())
}

pub struct YtDlpDownloader {
    cfg: YtDlpConfig,
    work_root: PathBuf,
    cookies_path: Option<PathBuf>,
    children: DownloadChildren,
    stop_flags: StopFlags,
}

impl YtDlpDownloader {
    pub fn new(
        cfg: YtDlpConfig,
        work_root: PathBuf,
        cookies_path: Option<PathBuf>,
        children: DownloadChildren,
        stop_flags: StopFlags,
    ) -> Self {
        Self {
            cfg,
            work_root,
            cookies_path,
            children,
            stop_flags,
        }
    }
}

#[async_trait]
impl Downloader for YtDlpDownloader {
    async fn run(
        &self,
        job: &DownloadJob,
        token: u64,
        on_progress: Box<dyn Fn(ProgressUpdate) + Send>,
    ) -> Result<PathBuf, String> {
        let platform = crate::platform::Platform::parse(&job.platform)
            .ok_or_else(|| format!("不支持的平台: {}", job.platform))?;
        let work = fsutil::work_dir_for(&self.work_root, &job.id);
        if let Err(e) = fs::create_dir_all(&work) {
            return Err(e.to_string());
        }

        // The run is one video (`--no-playlist`), so yt-dlp renders
        // `playlist_index` as NA: the job's own page index takes its place,
        // the value the name preview predicts with.
        let output_template = naming::bake_page_index(
            &naming::bake_local_datetime_tokens(&job.output_template, &chrono::Local::now()),
            job.page_index,
        );

        // The work dir is not this layer's call: whether the error is a real
        // failure or the tail of a stop depends on who owns the job right now,
        // which only the manager knows (see run_job's Err dispatch).
        ytdlp::download(
            ytdlp::DownloadRequest {
                cfg: &self.cfg,
                platform: &job.platform,
                job_id: &job.id,
                token,
                url: &job.url,
                format_id: &job.format_id,
                audio_format: job.audio_format.as_deref(),
                output_template: &output_template,
                output_dir: &work,
                cookies_path: match platform {
                    crate::platform::Platform::Bilibili => self.cookies_path.as_deref(),
                    crate::platform::Platform::YouTube => None,
                },
                children: &self.children,
                stop_flags: &self.stop_flags,
            },
            on_progress,
        )
        .await
        .map_err(|e| e.to_string())
    }
}

/// Polls an inner future under `catch_unwind`, turning a panic inside it into
/// a value the caller can react to. Tokio catches a spawned task's panic into
/// its JoinHandle — which the runner never joins — so without this wrapper a
/// panic silently kills the task and freezes the job row at Running. The
/// future is boxed so the wrapper stays `Unpin` and can be polled through a
/// plain `Pin<&mut Self>`.
struct CatchUnwind<F: Future>(Pin<Box<F>>);

impl<F: Future> Future for CatchUnwind<F> {
    type Output = std::thread::Result<F::Output>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let inner = &mut self.get_mut().0;
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| inner.as_mut().poll(cx))) {
            Ok(Poll::Ready(v)) => Poll::Ready(Ok(v)),
            Ok(Poll::Pending) => Poll::Pending,
            Err(payload) => Poll::Ready(Err(payload)),
        }
    }
}

/// Downcast a caught panic payload into the log-ready message the panic
/// path's internal-error line appends. `panic!` and friends box a `&'static
/// str` (literal) or a `String` (formatted); anything else still yields a
/// placeholder, so the line says what happened. The text is cleaned like
/// every other log-bound message (URL redaction, newline escaping).
fn panic_payload_message(payload: &(dyn std::any::Any + Send)) -> String {
    let text = if let Some(s) = payload.downcast_ref::<&'static str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "<non-string panic payload>".to_string()
    };
    crate::activity_log::clean_log_message(&text)
}

/// Concurrency accounting for the download runners. The desired limit and the
/// number of runners holding a permit are the single source of truth: the
/// semaphore's real capacity is reconciled to `max(desired, active)` at every
/// limit change and every permit return, so the configured limit and the
/// semaphore can never drift apart. A lower limit under load cannot be applied
/// up front — every permit is held — so the surplus is absorbed as the runners
/// return instead of being handed back to the queue.
#[derive(Clone, Copy)]
struct ConcurrencyState {
    /// Configured max concurrent downloads (always >= 1).
    desired: usize,
    /// Runners currently holding a permit.
    active: usize,
    /// Permits currently inside the semaphore: added minus forgotten.
    capacity: usize,
}

/// The state holds plain counters, so a poisoned lock still has sound data:
/// recovering beats swallowing the accounting (a return that silently did
/// nothing would strand a permit) and beats wedging the limit.
fn lock_concurrency(
    state: &Mutex<ConcurrencyState>,
) -> std::sync::MutexGuard<'_, ConcurrencyState> {
    state.lock().unwrap_or_else(|e| e.into_inner())
}

/// A runner's hold on one concurrency slot. Releasing it is a reconciliation
/// point for the capacity accounting: while the active count is still at or
/// above the desired limit — a downgraded limit draining — the permit is
/// forgotten instead of returned, so it cannot wake a queued runner past the
/// limit. It re-enters the pool only when a slot is free under the desired
/// limit. Either way the permit's disposition completes under the state lock.
struct RunnerPermit<'a> {
    permit: Option<SemaphorePermit<'a>>,
    state: &'a Mutex<ConcurrencyState>,
}

impl<'a> RunnerPermit<'a> {
    /// Take the slot the acquired permit represents. This and `Drop` are the
    /// only places `active` changes, so the count tracks held permits exactly.
    fn new(permit: SemaphorePermit<'a>, state: &'a Mutex<ConcurrencyState>) -> Self {
        lock_concurrency(state).active += 1;
        Self {
            permit: Some(permit),
            state,
        }
    }
}

impl Drop for RunnerPermit<'_> {
    fn drop(&mut self) {
        let Some(permit) = self.permit.take() else {
            return;
        };
        let mut state = lock_concurrency(self.state);
        state.active = state.active.saturating_sub(1);
        if state.active >= state.desired {
            // Still at or over the limit: absorb this permit so the queue
            // cannot run more than `desired` downloads. Capacity must follow.
            state.capacity = state.capacity.saturating_sub(1);
            permit.forget();
        } else {
            // Otherwise the permit returns to the pool: active + idle adds up
            // to the desired limit again. The explicit `drop` is the point,
            // not dead code: the permit must land in the pool while `state` is
            // still held. Releasing the lock first opens a window where the
            // books count the permit idle but the pool has not received it
            // yet — a concurrent `resize_concurrency` reclaim comes up empty
            // and books it as held ("will be absorbed as the runners return
            // it"), and a return that is never absorbed overshoots the pool
            // to `desired + 1` until the next settings change re-reconciles
            // it.
            drop(permit);
        }
        // Both branches settle the permit under the lock; `state` releases
        // only now, with the pool and the counters already back in step.
    }
}

#[derive(Clone)]
pub struct DownloadManager {
    db: Arc<Mutex<Db>>,
    settings: Arc<Mutex<AppSettings>>,
    /// Session-only save dir standing in for `settings.save_dir` when the
    /// configured one is unusable (e.g. a drive unmounted at startup). Never
    /// persisted; `None` means the configured value is in effect.
    save_dir_override: Arc<Mutex<Option<PathBuf>>>,
    downloader: Arc<dyn Downloader>,
    progress: Arc<dyn ProgressEmitter>,
    children: DownloadChildren,
    work_root: PathBuf,
    semaphore: Arc<Semaphore>,
    /// Desired limit + active runner count: the source of truth the
    /// semaphore's capacity is reconciled against (see `ConcurrencyState`).
    concurrency: Arc<Mutex<ConcurrencyState>>,
    running_tasks: RunningTasks,
    stop_flags: StopFlags,
    runner_tokens: RunnerTokens,
    /// Job id → token of the runner moving that job's product out of the work
    /// dir right now (`begin_relocation`). A successor runner waits for the
    /// entry to clear before it starts.
    relocating: Relocations,
    /// Source of runner tokens; starts at zero so no token is ever `0`.
    next_token: Arc<AtomicU64>,
    /// Serializes startup orphan cleanup against the first runner spawn:
    /// the maintenance thread holds it while sweeping, `spawn_runner` takes
    /// it before spilling any runner, so no runner races the sweep.
    startup_maintenance: Arc<std::sync::Mutex<()>>,
    /// Set once by `shutdown_for_exit`, before the aborts and kills: a
    /// runner that still wakes (a freed permit can reach an aborted task
    /// before its cancellation lands — the exit-teardown flake) must find
    /// this flag and retire instead of starting a download the exit path
    /// has no teardown left to stop.
    abandoned: Arc<AtomicBool>,
    /// HTTP client + login store for the Bilibili offline package; `None`
    /// (tests, and until `enable_offline_package` runs) turns generation off.
    offline_package: Option<OfflinePackageDeps>,
}

/// Everything the offline package needs from the app: the shared Bilibili
/// HTTP client and the login store (only the subtitle artifact needs a
/// session).
#[derive(Clone)]
pub struct OfflinePackageDeps {
    pub client: reqwest::Client,
    pub auth: Arc<AuthManager>,
}

/// Structured outcome of one enqueue attempt. The single-video command maps
/// kinds back to the exact same user-facing strings as before; the batch
/// command counts them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnqueueKind {
    Enqueued,
    DuplicateActive,
    AlreadyExists,
}

impl DownloadManager {
    #[cfg(test)]
    pub fn new(
        db: Db,
        settings: AppSettings,
        downloader: Arc<dyn Downloader>,
        progress: Arc<dyn ProgressEmitter>,
        children: DownloadChildren,
        work_root: PathBuf,
    ) -> AppResult<Self> {
        Self::new_with_stop_flags(
            db,
            settings,
            downloader,
            progress,
            children,
            work_root,
            Arc::new(Mutex::new(HashMap::new())),
        )
    }

    fn new_with_stop_flags(
        db: Db,
        settings: AppSettings,
        downloader: Arc<dyn Downloader>,
        progress: Arc<dyn ProgressEmitter>,
        children: DownloadChildren,
        work_root: PathBuf,
        stop_flags: StopFlags,
    ) -> AppResult<Self> {
        let concurrency = settings.concurrency.max(1) as usize;
        Ok(Self {
            db: Arc::new(Mutex::new(db)),
            settings: Arc::new(Mutex::new(settings)),
            save_dir_override: Arc::new(Mutex::new(None)),
            downloader,
            progress,
            children,
            work_root,
            semaphore: Arc::new(Semaphore::new(concurrency)),
            concurrency: Arc::new(Mutex::new(ConcurrencyState {
                desired: concurrency,
                active: 0,
                capacity: concurrency,
            })),
            running_tasks: Arc::new(Mutex::new(HashMap::new())),
            stop_flags,
            runner_tokens: Arc::new(Mutex::new(HashMap::new())),
            relocating: Arc::new(Mutex::new(HashMap::new())),
            next_token: Arc::new(AtomicU64::new(0)),
            startup_maintenance: Arc::new(std::sync::Mutex::new(())),
            abandoned: Arc::new(AtomicBool::new(false)),
            offline_package: None,
        })
    }

    /// Turn on the Bilibili offline package for the download runner.
    pub fn enable_offline_package(&mut self, deps: OfflinePackageDeps) {
        self.offline_package = Some(deps);
    }

    pub fn with_ytdlp(
        db: Db,
        settings: AppSettings,
        cfg: YtDlpConfig,
        cookies_path: Option<PathBuf>,
        progress: Arc<dyn ProgressEmitter>,
        work_root: PathBuf,
    ) -> AppResult<Self> {
        let children = Arc::new(ChildRegistry::new());
        let stop_flags: StopFlags = Arc::new(Mutex::new(HashMap::new()));
        let downloader = Arc::new(YtDlpDownloader::new(
            cfg,
            work_root.clone(),
            cookies_path,
            Arc::clone(&children),
            Arc::clone(&stop_flags),
        )) as Arc<dyn Downloader>;
        Self::new_with_stop_flags(
            db, settings, downloader, progress, children, work_root, stop_flags,
        )
    }

    /// Runs the full enqueue pipeline — active-queue check, skip-existing checks, DB
    /// insert, emit, runner spawn — and reports the outcome structurally so the batch
    /// command can classify results without parsing user-facing messages.
    ///
    /// When `save_as_copy` is true, skip duplicate-done and local-file checks but never bypass
    /// the active-queue lock above.
    pub fn enqueue_classified(
        &self,
        job: &mut DownloadJob,
        save_as_copy: bool,
    ) -> AppResult<EnqueueKind> {
        let settings = self.settings.lock().map_err(lock_err)?.clone();
        let save_dir = self.effective_save_dir()?;

        // Skip-existing lookup is read-only and runs outside the enqueue critical
        // section below; only the decision moves inside it. Returning
        // AlreadyExists never inserts a row, so the lookup itself cannot race a
        // concurrent insert.
        let mut existing_output = false;
        if !save_as_copy && settings.skip_existing {
            let recorded = lock_db(&self.db).find_done_output_paths(
                &job.platform,
                &job.video_id,
                job.page_index,
            )?;
            let audio_format = job.audio_format.as_deref();
            // Same prediction function and same inputs as check_conflict: the
            // uploader included, or a `%(uploader)s` template would make the
            // pre-check and this dedup disagree on the output path.
            existing_output = recorded_output_exists(&recorded, audio_format)
                || local_output_exists(
                    &save_dir,
                    &job.output_template,
                    &job.title,
                    &job.video_id,
                    &job.uploader,
                    job.page_index,
                    audio_format,
                );
        }

        // A template without the video identity token can name two different
        // videos the same; reserve the next copy suffix now so this job's work
        // product and recorded output name match instead of relocating onto
        // that file. The probe stats the save dir, so it runs before the
        // critical section like the skip-existing lookup: on a stalled
        // network mount every lock_db caller (progress ticks, terminal
        // writes, the sync list IPC) would wait behind it. Two concurrent
        // enqueues may reserve the same name — neither product exists yet —
        // and relocation's copy-suffix loop stays the backstop for that.
        let mut reserved_template = None;
        if !naming::template_has_video_identity(&job.output_template) {
            reserved_template = Some(naming::next_available_output_template(
                &save_dir,
                &job.output_template,
                &job.title,
                &job.video_id,
                &job.uploader,
                job.page_index,
                job.audio_format.as_deref(),
            ));
        }

        // Never allow a second active job for the same video page (not bypassed
        // by save_as_copy). The active-check and the insert share one db critical
        // section so two concurrent enqueues cannot both pass the check in
        // separate sections and both insert: that would start two runners writing
        // the same output file. DuplicateActive keeps precedence over
        // AlreadyExists, matching the original check order.
        let prepared;
        {
            let db = lock_db(&self.db);
            let active = db.has_active_job(
                &job.platform,
                &job.video_id,
                job.page_index,
                job.audio_format.as_deref(),
            )?;
            if active {
                return Ok(EnqueueKind::DuplicateActive);
            }
            if existing_output {
                return Ok(EnqueueKind::AlreadyExists);
            }
            if let Some(next_template) = reserved_template {
                job.output_template = next_template;
            }

            if job.id.is_empty() {
                job.id = new_job_id();
            }
            job.status = JobStatus::Pending;
            job.progress = 0.0;
            job.error = None;
            job.output_path = None;

            prepared = job.clone();
            db.insert_job(job)?;
        }
        self.emit(&prepared);
        self.spawn_runner(prepared.id.clone());
        Ok(EnqueueKind::Enqueued)
    }

    /// When `save_as_copy` is true, skip duplicate-done and local-file checks but never bypass
    /// the active-queue lock above.
    pub fn enqueue(&self, mut job: DownloadJob, save_as_copy: bool) -> AppResult<DownloadJob> {
        let kind = self.enqueue_classified(&mut job, save_as_copy)?;
        match kind {
            EnqueueKind::Enqueued => Ok(job),
            EnqueueKind::DuplicateActive => {
                let media = if job.audio_format.is_some() {
                    "音频"
                } else {
                    "视频"
                };
                Err(AppError::Message(format!(
                    "该{media}已在下载队列中（{} P{}），请继续、等待或取消后再试",
                    job.video_id, job.page_index
                )))
            }
            EnqueueKind::AlreadyExists => {
                let media = if job.audio_format.is_some() {
                    "音频"
                } else {
                    "视频"
                };
                Err(AppError::Message(format!(
                    "本地已存在该{media}文件（{} P{}），已跳过",
                    job.video_id, job.page_index
                )))
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn check_conflict(
        &self,
        platform: &str,
        video_id: &str,
        page_indexes: &[u32],
        format_id: &str,
        audio_format: Option<&str>,
        title: &str,
        uploader: &str,
        template: &str,
    ) -> AppResult<DownloadConflict> {
        let save_dir = self.effective_save_dir()?;
        let mut downloading = false;
        let mut exists = false;
        let mut file_exists = false;
        for &page_index in page_indexes {
            // Same rule as enqueue_classified: the db reads take the lock, the
            // save-dir stats run after it — a stalled network mount must not
            // hold every lock_db caller behind a per-page stat.
            let (active, conflict, recorded) = {
                let db = lock_db(&self.db);
                (
                    db.has_active_job(platform, video_id, page_index, audio_format)?,
                    db.find_job_conflict(platform, video_id, page_index, format_id, audio_format)?,
                    db.find_done_output_paths(platform, video_id, page_index)?,
                )
            };
            if active {
                downloading = true;
            }
            match conflict {
                JobConflict::Done => exists = true,
                JobConflict::Active | JobConflict::None => {}
            }
            if recorded_output_exists(&recorded, audio_format)
                || local_output_exists(
                    &save_dir,
                    template,
                    title,
                    video_id,
                    uploader,
                    page_index,
                    audio_format,
                )
            {
                file_exists = true;
            }
        }
        Ok(DownloadConflict {
            downloading,
            exists,
            file_exists,
        })
    }

    /// Async: the kill and the work-dir wipe must not run on Tauri's main
    /// thread (a sync command would put them there and freeze the window).
    pub async fn cancel(&self, id: &str) -> AppResult<DownloadJob> {
        {
            let mut flags = self.stop_flags.lock().map_err(lock_err)?;
            flags.insert(id.to_string(), StopKind::Cancel);
        }
        self.retire_runner_token(id);
        // The marker is raised before the id is even validated (the runner has
        // to see it the instant its process is killed), so every failure past
        // this point has to retract it — a leaked Cancel is a poison pill for
        // whatever runs next.
        self.cancel_marked(id)
            .await
            .inspect_err(|_| self.retract_stop_marker(id, StopKind::Cancel))
    }

    async fn cancel_marked(&self, id: &str) -> AppResult<DownloadJob> {
        let kill_outcome = kill_download(&self.children, id).await;

        if let Some((_, handle)) = lock_running_tasks(&self.running_tasks).remove(id) {
            handle.abort();
        }

        // Terminal write with poison recovery (lock_db), same as fail_job and
        // complete_relocation: a panic elsewhere must not freeze the cancel
        // write behind "lock poisoned" and strand the row at its old status.
        let db = lock_db(&self.db);
        let mut job = db.get_job(id)?;
        // A degraded kill (only the direct child was signalled) may leave an
        // ffmpeg grandchild writing into the work dir; wiping it under a live
        // writer races. The dir stays with the Failed row instead — reclaimed
        // on retry or task deletion, same as any failed job. A tree-wide kill
        // that landed is taken as the cue to wipe; it does not rule out a
        // descendant forked at the last signal, so the wipe is best-effort
        // against that residual race.
        if kill_outcome != ytdlp::KillOutcome::DirectChildOnly {
            let _ = fsutil::remove_job_work_dir(&self.work_root, &job.id);
        }
        if matches!(job.status, JobStatus::Done | JobStatus::Failed) {
            // A terminal row is a no-op: a finished row never runs the Err
            // dispatch the marker exists for, and a Failed row must keep the
            // error and updated_at its terminator persisted (a cancel can race
            // the runner's own stop-path cancel). Retire the marker so
            // repeated no-op cancels cannot grow the map.
            drop(db);
            self.retract_stop_marker(id, StopKind::Cancel);
            return Ok(job);
        }

        job.status = JobStatus::Failed;
        job.error = Some(stop_message(StopKind::Cancel).into());
        // Test seam: drops the row so the write misses (see terminal_write_hook).
        #[cfg(test)]
        terminal_write_hook::fire(&db, id);
        db.update_job(&job)?;
        // The write stamps updated_at server-side; re-read so the returned row
        // and the terminal event carry the authoritative timestamp.
        let job = match db.get_job(id) {
            Ok(fresh) => fresh,
            Err(e) => {
                tracing::warn!(target: "core", "download: 终态行回读失败 {id}: {e}");
                // The row was not refreshed: drop the stale timestamp so the
                // event and the returned row do not assert an outdated time.
                let mut stale = job;
                stale.updated_at = None;
                stale
            }
        };
        drop(db);

        self.emit(&job);
        Ok(job)
    }

    /// One bulk skeleton: collect ids by predicate, run the per-id op, count
    /// only actual status changes, collect "id: error" strings. cancel_all /
    /// pause_all / resume_all build their result structs from this.
    /// Async so each per-id kill/DB op runs on the async runtime instead of
    /// the main thread; the loop itself stays serial, preserving the order
    /// state transitions and kills had before.
    async fn run_bulk(
        &self,
        predicate: impl Fn(&DownloadJob) -> bool,
        op: impl for<'a> Fn(&'a Self, &'a str) -> BulkOpFuture<'a>,
        counted: impl Fn(&JobStatus) -> bool,
    ) -> AppResult<(u32, Vec<String>)> {
        let ids: Vec<String> = self
            .list()?
            .into_iter()
            .filter(|j| predicate(j))
            .map(|j| j.id)
            .collect();

        let mut count = 0u32;
        let mut errors = Vec::new();
        for id in ids {
            match op(self, &id).await {
                // Counted only when the op actually changed the status (a race
                // to Done returns Ok without a transition).
                Ok(job) => {
                    if counted(&job.status) {
                        count += 1;
                    }
                }
                Err(e) => errors.push(format!("{id}: {e}")),
            }
        }
        Ok((count, errors))
    }

    /// Unscoped wrapper kept for tests/harness; the commands use `*_for`.
    #[allow(dead_code)]
    pub async fn cancel_all(&self) -> AppResult<CancelAllResult> {
        self.cancel_all_for(None).await
    }

    pub async fn cancel_all_for(&self, platform: Option<&str>) -> AppResult<CancelAllResult> {
        let (cancelled, errors) = self
            .run_bulk(
                |j| {
                    platform.is_none_or(|p| j.platform == p)
                        && matches!(
                            j.status,
                            JobStatus::Pending | JobStatus::Running | JobStatus::Paused
                        )
                },
                |m, id| Box::pin(m.cancel(id)),
                |s| *s == JobStatus::Failed,
            )
            .await?;
        Ok(CancelAllResult { cancelled, errors })
    }

    /// Unscoped wrapper kept for tests/harness; the commands use `*_for`.
    #[allow(dead_code)]
    pub fn clear_finished(&self) -> AppResult<ClearFinishedResult> {
        self.clear_finished_for(None, None)
    }

    /// Clear finished rows, scoped by platform and/or status (None = both
    /// platforms / both done and failed).
    pub fn clear_finished_for(
        &self,
        platform: Option<&str>,
        status: Option<JobStatus>,
    ) -> AppResult<ClearFinishedResult> {
        let cleared_ids = lock_db(&self.db).delete_finished_jobs_for(platform, status)?;
        // The rows are gone: drop their stop markers and runner tokens too, or
        // every cancelled-then-cleared job leaks its flag for the process
        // lifetime. Rows that survive the clear (paused included) keep both.
        let cleared: HashSet<&str> = cleared_ids.iter().map(String::as_str).collect();
        if let Ok(mut flags) = self.stop_flags.lock() {
            flags.retain(|id, _| !cleared.contains(id.as_str()));
        }
        lock_tokens(&self.runner_tokens).retain(|id, _| !cleared.contains(id.as_str()));
        Ok(ClearFinishedResult {
            cleared: cleared_ids.len() as u64,
        })
    }

    pub fn retry(&self, id: &str) -> AppResult<DownloadJob> {
        let job = {
            let db = lock_db(&self.db);
            let mut job = db.get_job(id)?;
            if job.status != JobStatus::Failed {
                return Err(AppError::Message("只能重试失败的任务".into()));
            }

            job.status = JobStatus::Pending;
            job.progress = 0.0;
            job.error = None;
            job.output_path = None;
            db.update_job(&job)?;
            job
        };

        {
            let mut flags = self.stop_flags.lock().map_err(lock_err)?;
            flags.remove(id);
        }
        self.retire_runner_token(id);

        self.emit(&job);
        self.spawn_runner(id.to_string());
        Ok(job)
    }

    /// Pause a Pending or Running job: stop the whole transfer (process tree),
    /// keep the work dir so `resume` continues from the partial files.
    /// Async like `cancel`: the kill must not run on Tauri's main thread.
    pub async fn pause(&self, id: &str) -> AppResult<DownloadJob> {
        // Preliminary guard for a friendly error; the locked re-read below is
        // the authority (races resolve there). Poison recovery here too —
        // a poisoned lock must not fail pause before the authoritative write
        // even gets its chance (the arbitration #181 landed for cancel).
        {
            let job = lock_db(&self.db)
                .find_job(id)?
                .ok_or_else(missing_job_err)?;
            match job.status {
                JobStatus::Pending | JobStatus::Running => {}
                // Already finished/failed: return the job unchanged (never set
                // the marker) so the UI shows its "job already ended, not
                // paused" info toast and pause_all skips it instead of counting
                // a bogus failure — mirroring cancel()'s silent no-op.
                JobStatus::Done | JobStatus::Failed => return Ok(job),
                JobStatus::Paused => {
                    return Err(AppError::Message("只能暂停等待中或下载中的任务".into()));
                }
            }
        }

        {
            let mut flags = self.stop_flags.lock().map_err(lock_err)?;
            flags.insert(id.to_string(), StopKind::Pause);
        }
        // Retire before the kill: a runner parked where `abort()` cannot reach
        // it wakes up to a token that is no longer the job's, even if a resume
        // clears the marker first.
        self.retire_runner_token(id);
        // The marker is raised before the row write (the runner has to see it
        // the instant its process is killed), so every failure past this point
        // has to retract it: a leaked Pause marker parks the live runner at its
        // next checkpoint while the row stays Running with nothing to resume.
        self.pause_marked(id)
            .await
            .inspect_err(|_| self.retract_stop_marker(id, StopKind::Pause))
    }

    async fn pause_marked(&self, id: &str) -> AppResult<DownloadJob> {
        let _ = kill_download(&self.children, id).await;
        if let Some((_, handle)) = lock_running_tasks(&self.running_tasks).remove(id) {
            handle.abort();
        }

        // Re-read + write under one db lock (mirrors cancel()): the runner may
        // have reached a terminal state between the kill and this read — that
        // state wins, a finished or failed job must not become Paused. A row
        // that vanished (concurrent delete) is left to pause()'s retract.
        // Terminal write with poison recovery (lock_db), same as cancel_marked
        // and fail_job: a panic elsewhere must not freeze the pause write
        // behind "lock poisoned" and strand the row at Running.
        let job = {
            let db = lock_db(&self.db);
            let mut job = db.find_job(id)?.ok_or_else(missing_job_err)?;
            if matches!(job.status, JobStatus::Pending | JobStatus::Running) {
                job.status = JobStatus::Paused;
                job.error = None;
                // Test seam: drops the row so the write misses (see terminal_write_hook).
                #[cfg(test)]
                terminal_write_hook::fire(&db, id);
                db.update_job(&job)?;
            }
            job
        };
        // The pause marker only stays while the job is Paused (a racing Cancel
        // marker is never clobbered).
        if job.status != JobStatus::Paused {
            self.retract_stop_marker(id, StopKind::Pause);
        }
        self.emit(&job);
        Ok(job)
    }

    /// Resume a paused job: keep progress and work dir; yt-dlp continues from
    /// the partial fragments (a local re-merge when they are already complete).
    /// Async so it runs on the async runtime like the rest of the stop surface.
    pub async fn resume(&self, id: &str) -> AppResult<DownloadJob> {
        // Read-modify-write under one db lock (mirrors pause()): a concurrent
        // delete between read and write would otherwise surface update_job's
        // missing-row error instead of the friendly one below. The paused
        // life's runner is superseded inside the same section, before the row
        // turns Pending: a runner still finishing its relocation stretch then
        // reads StandDown (never ReturnSilently, whose post-move arm would
        // write Done over this resume) and fail_job stands down instead of
        // failing a job the resume already took over.
        let job = {
            let db = lock_db(&self.db);
            let mut job = db.find_job(id)?.ok_or_else(missing_job_err)?;
            if job.status != JobStatus::Paused {
                return Err(AppError::Message("只能继续已暂停的任务".into()));
            }
            // Only our own Pause marker is cleared: a racing Cancel marker
            // must survive so the freshly spawned runner re-asserts Failed
            // instead of leaving a ghost Pending row (pause() enforces the
            // same rule; retry() keeps its unconditional clear by design — it
            // exists to resurrect).
            self.retract_stop_marker(id, StopKind::Pause);
            self.retire_runner_token(id);
            job.status = JobStatus::Pending;
            job.error = None;
            db.update_job(&job)?;
            // Emitted under the db lock: a superseded runner's terminal write
            // can only happen once this section ends, so its event always
            // follows this Pending one.
            self.emit(&job);
            job
        };
        // A resume whose work dir went missing (external cleanup) silently
        // re-downloads from scratch; leave a trace so "why did it restart" is
        // answerable from the log.
        if job.progress > 0.0 && !fsutil::work_dir_for(&self.work_root, id).exists() {
            tracing::info!(target: "core", "download: 工作目录缺失，重新下载 {id}");
        }
        self.spawn_runner(id.to_string());
        Ok(job)
    }

    /// Rows left Running or Pending when the app quit have no runner after a
    /// relaunch (a Pending row's queued runner died with the process too);
    /// surface them as Paused (progress and .part files are kept; resume picks
    /// them up) instead of leaving zombie rows that nothing will ever start.
    pub fn reconcile_interrupted_runs(&self) -> AppResult<u64> {
        self.db
            .lock()
            .map_err(lock_err)?
            .mark_running_and_pending_as_paused()
    }

    /// Kill every live download's whole process group so no yt-dlp second stage
    /// (or its ffmpeg) outlives the app — dropping the Child alone only reaps
    /// the direct stage. The kill half of `shutdown_for_exit`, private for the
    /// same reason `abort_runners` is: either half on its own is a teardown
    /// that leaves the hazard the other half closes.
    fn kill_all_children(&self) {
        // Seal before the snapshot: a runner between spawn and register is
        // outside every snapshot taken below, so a registration that lands
        // afterwards must kill its own child.
        self.children.seal_for_exit();
        // A poisoned lock still holds every live child; bailing here would
        // leak each of them past the app, so the snapshot recovers the guard.
        let ids: Vec<String> = match self.children.lock() {
            Ok(guard) => guard.keys().cloned().collect(),
            Err(poisoned) => poisoned.into_inner().keys().cloned().collect(),
        };
        for id in ids {
            kill_download_blocking(&self.children, &id);
        }
        // Kills already taken off the registry run on the blocking pool, and
        // the process ends as soon as the exit handler returns without
        // waiting for that pool: wait (bounded) until their group SIGKILL
        // landed, or a group frozen by SIGSTOP could outlive the app.
        if !self
            .children
            .wait_for_in_flight_kills(crate::ytdlp::EXIT_IN_FLIGHT_KILL_WAIT)
        {
            tracing::warn!(
                target: "core",
                "download: 退出时仍有未发出 SIGKILL 的在途终止，等待超时，继续退出"
            );
        }
    }

    /// Full teardown for app exit, both halves of one hazard.
    ///
    /// Abandoning the runners comes first, and that order is the point. Killing
    /// releases the permit a queued job's runner is parked on, and killing is
    /// not instant — on Windows each child is a blocking `taskkill` spawn, so
    /// the loop takes real time. A runner woken inside that window would read
    /// its row as still Pending and start a download that nothing is left to
    /// reap, because the process is moments from ending. Aborting first removes
    /// every candidate before the first permit comes free; an aborted task is
    /// cancelled, so even a permit dropped while the loop runs wakes nothing
    /// that can proceed. The kill then reaps the process groups, and no runner
    /// is left alive to register a child it would miss.
    ///
    /// Rows are left untouched on purpose: the next launch's recovery owns the
    /// transition to Paused, so the rows land the same way a crash's do. (The
    /// process tree does not: a crash leaves yt-dlp alive, this teardown kills
    /// it.)
    pub fn shutdown_for_exit(&self) {
        // Before the aborts and kills: abort delivery is asynchronous, and
        // the kill below frees permits that reach parked runners before
        // their own abort does. The flag is what makes those wakes inert.
        self.abandoned.store(true, Ordering::SeqCst);
        self.abort_runners();
        self.kill_all_children();
    }

    /// Drop every runner task without touching its row — what process exit does
    /// for free, done early so none of them can be woken by our own teardown.
    /// A runner parked on the semaphore has no child to kill and no checkpoint
    /// to reach, so this is the only way to retire it.
    fn abort_runners(&self) {
        let handles: Vec<JoinHandle<()>> = lock_running_tasks(&self.running_tasks)
            .drain()
            .map(|(_, (_, handle))| handle)
            .collect();
        for handle in handles {
            handle.abort();
        }
    }

    /// Pause every Pending/Running job. Counts only jobs whose status actually
    /// changed (same rule as cancel_all).
    /// Unscoped wrapper kept for tests/harness; the commands use `*_for`.
    #[allow(dead_code)]
    pub async fn pause_all(&self) -> AppResult<PauseAllResult> {
        self.pause_all_for(None).await
    }

    pub async fn pause_all_for(&self, platform: Option<&str>) -> AppResult<PauseAllResult> {
        let (paused, errors) = self
            .run_bulk(
                |j| {
                    platform.is_none_or(|p| j.platform == p)
                        && matches!(j.status, JobStatus::Pending | JobStatus::Running)
                },
                |m, id| Box::pin(m.pause(id)),
                |s| *s == JobStatus::Paused,
            )
            .await?;
        Ok(PauseAllResult { paused, errors })
    }

    /// Resume every paused job.
    /// Unscoped wrapper kept for tests/harness; the commands use `*_for`.
    #[allow(dead_code)]
    pub async fn resume_all(&self) -> AppResult<ResumeAllResult> {
        self.resume_all_for(None).await
    }

    pub async fn resume_all_for(&self, platform: Option<&str>) -> AppResult<ResumeAllResult> {
        let (resumed, errors) = self
            .run_bulk(
                |j| j.status == JobStatus::Paused && platform.is_none_or(|p| j.platform == p),
                |m, id| Box::pin(m.resume(id)),
                |s| *s == JobStatus::Pending,
            )
            .await?;
        Ok(ResumeAllResult { resumed, errors })
    }

    pub fn list(&self) -> AppResult<Vec<DownloadJob>> {
        lock_db(&self.db).list_jobs()
    }

    /// Running + pending rows by a SQL COUNT. The updater reads it on every
    /// status emit and poll, so it must not decode the job history.
    pub fn active_job_count(&self) -> AppResult<u32> {
        lock_db(&self.db).count_active_jobs()
    }

    /// Single-row lookup (`None` when the row is gone). Bulk delete uses this
    /// to capture the undo graveyard row without scanning the whole table per
    /// row.
    pub fn find(&self, id: &str) -> AppResult<Option<DownloadJob>> {
        lock_db(&self.db).find_job(id)
    }

    /// Stored platform for a job id (`None` when the row is gone).
    pub fn job_platform(&self, id: &str) -> AppResult<Option<String>> {
        Ok(lock_db(&self.db).find_job(id)?.map(|j| j.platform))
    }

    /// The child registry shared with the one-shot metadata paths, so their
    /// yt-dlp spawns are killed by the exit sweep like downloads are.
    pub(crate) fn child_registry(&self) -> &DownloadChildren {
        &self.children
    }

    /// The exact recorded path for a display path the webview handed back.
    /// `Ok(None)` when no recorded row matches, so the caller opens the
    /// string as given. An error when recorded rows sharing the display
    /// disagree on the bytes: the display then names no single file, and
    /// opening an arbitrary row's would be a guess.
    pub(crate) fn recorded_exact_path(&self, display: &str) -> AppResult<Option<PathBuf>> {
        let bytes = lock_db(&self.db).exact_output_path_for(display)?;
        Ok(bytes.map(|bytes| fsutil::path_from_record_bytes(&bytes)))
    }

    /// The raw exact-bytes record of the row `id` (`None` when the row is
    /// gone or carries no record): the undo snapshot must take it before
    /// the delete removes the row, because the job model only holds the
    /// display string.
    pub(crate) fn recorded_exact_path_for(&self, id: &str) -> Option<Vec<u8>> {
        lock_db(&self.db)
            .exact_output_path_for_job(id)
            .ok()
            .flatten()
    }

    pub fn get_resolve_cache(&self, key: &str) -> AppResult<Option<(VideoMeta, i64)>> {
        lock_db(&self.db).get_resolve_cache(key)
    }

    pub fn upsert_resolve_cache(
        &self,
        key: &str,
        meta: &VideoMeta,
        fetched_at: i64,
    ) -> AppResult<()> {
        lock_db(&self.db).upsert_resolve_cache(key, meta, fetched_at)
    }

    /// Re-insert a stashed row from the session's delete graveyard (the
    /// undo affordance for record-only deletes). The row keeps its id,
    /// status and timestamps; an id that re-appeared meanwhile surfaces as
    /// a plain constraint error. `output_path_exact` is the exact-bytes
    /// record snapshot taken before the delete; it goes in the same
    /// transaction as the insert, through a write that leaves `updated_at`
    /// alone — a restored non-UTF-8 output stays openable and deletable by
    /// its row without the undo re-dating the completion, and a restore that
    /// fails midway leaves no row for the retry to collide with.
    pub async fn restore(
        &self,
        job: DownloadJob,
        output_path_exact: Option<&[u8]>,
    ) -> AppResult<()> {
        lock_db(&self.db).insert_job_restored(&job, output_path_exact)
    }

    pub async fn delete(&self, id: &str, delete_file: bool) -> AppResult<()> {
        let mut job = lock_db(&self.db).get_job(id)?;
        if matches!(
            job.status,
            JobStatus::Running | JobStatus::Pending | JobStatus::Paused
        ) {
            // try_cancel also removes the work dir; a deleted Paused row must
            // not leave its partial files behind (the startup cleanup keeps
            // paused ids, so nothing else would ever collect them).
            self.try_cancel(id).await;
            // A completion may have won the race with the cancel (or moved
            // the row): re-read so the file and package cleanup below follows
            // the row as it stands now instead of the pre-cancel snapshot.
            if let Ok(Some(fresh)) = lock_db(&self.db).find_job(id) {
                job = fresh;
            }
        }
        if delete_file && let Some(path) = job.output_path.as_deref() {
            // Resolve by THIS row's id: the display string is melted for
            // non-UTF-8 names and can even collide across rows (two invalid
            // names melting to the same display), which a display-keyed
            // lookup could answer with another row's file.
            let exact = lock_db(&self.db)
                .exact_output_path_for_job(id)
                .ok()
                .flatten()
                .map(|bytes| fsutil::path_from_record_bytes(&bytes));
            let p = exact.unwrap_or_else(|| PathBuf::from(path));
            if p.is_file() {
                fs::remove_file(&p).map_err(|e| {
                    AppError::Message(format!("删除文件失败: {e}（文件可能被占用，请关闭后重试）"))
                })?;
            }
            // The offline package rides with the video: its manifest files
            // are owned by this row and go with it. Rows without a manifest
            // (legacy downloads) leave whatever lies beside the video alone.
            if let Some(package) = job.package.as_ref() {
                for artifact in &package.artifacts {
                    for file in &artifact.files {
                        remove_package_file(&p, file)?;
                    }
                }
            }
        }
        lock_db(&self.db).delete_job(id)?;
        if let Ok(mut flags) = self.stop_flags.lock() {
            flags.remove(id);
        }
        self.retire_runner_token(id);
        Ok(())
    }

    /// Persist a backfilled offline package onto an existing row without
    /// moving its completion time (a backfill is not a status change).
    pub fn set_offline_package(
        &self,
        id: &str,
        package: &Option<OfflinePackage>,
    ) -> AppResult<DownloadJob> {
        let db = lock_db(&self.db);
        db.set_job_package(id, package)?;
        db.get_job(id)
    }

    /// B22: the shared settings storage, handed to AppState so IPC reads
    /// (`get_settings`, the enqueue paths) and this pipeline observe one
    /// copy. Every writer goes through `update_settings`, so the two
    /// surfaces cannot diverge.
    pub fn settings_handle(&self) -> Arc<Mutex<AppSettings>> {
        Arc::clone(&self.settings)
    }

    pub fn update_settings(&self, settings: AppSettings) -> AppResult<()> {
        // Same clamp as the save_settings boundary: a hand-edited
        // settings.json never sizes the semaphore past the documented max.
        let new_limit = crate::settings::clamp_concurrency(settings.concurrency) as usize;
        {
            let mut current = self.settings.lock().map_err(lock_err)?;
            // Picking a different save dir mid-session is an explicit user
            // choice: honor it and drop any startup fallback standing in.
            if current.save_dir != settings.save_dir {
                *self.save_dir_override.lock().map_err(lock_err)? = None;
            } else {
                // Same path, but the startup fallback may still be active. If
                // the configured dir became usable again (the drive came
                // back), saving settings is the moment to drop the fallback:
                // otherwise downloads keep landing in the stand-in until the
                // next restart.
                let mut override_dir = self.save_dir_override.lock().map_err(lock_err)?;
                if override_dir.is_some() && save_dir_available(Path::new(&settings.save_dir)) {
                    *override_dir = None;
                }
            }
            *current = settings;
        }
        self.resize_concurrency(new_limit);
        Ok(())
    }

    /// Reconcile the download semaphore with the configured concurrency.
    ///
    /// `desired` and the active runner count are the source of truth; the
    /// semaphore's real capacity must be `max(desired, active)` — a permit a
    /// runner is holding cannot be reclaimed here and is instead absorbed when
    /// that runner returns it. Idle permits beyond the target are withdrawn,
    /// and a raise tops the pool up to the target rather than adding
    /// `new - old` on top of a capacity a downgrade may never have shrunk.
    fn resize_concurrency(&self, new_limit: usize) {
        let mut state = lock_concurrency(&self.concurrency);
        state.desired = new_limit;
        let target = new_limit.max(state.active);
        if state.capacity < target {
            self.semaphore.add_permits(target - state.capacity);
            state.capacity = target;
        } else if state.capacity > target {
            let mut surplus = state.capacity - target;
            while surplus > 0 {
                match self.semaphore.try_acquire() {
                    Ok(permit) => {
                        permit.forget();
                        surplus -= 1;
                    }
                    // The idle permits ran out (a queued runner raced us for
                    // the last one); the rest are held and will be absorbed
                    // as the runners return them.
                    Err(_) => break,
                }
            }
            state.capacity = target + surplus;
        }
    }

    /// Mint the job's next runner token and stamp it into the task. Minting
    /// here rather than in the callers is what makes the stamp race-free: a
    /// pause/cancel landing between a caller's own bookkeeping and this spawn
    /// cannot leave the new runner believing it was already superseded.
    fn mint_runner_token(&self, job_id: &str) -> u64 {
        let token = self.next_token.fetch_add(1, Ordering::SeqCst) + 1;
        lock_tokens(&self.runner_tokens).insert(job_id.to_string(), token);
        token
    }

    /// Retire the job's runner token: whoever holds it is superseded — a pause,
    /// a resume, a retry, a cancel, a deleted or cleared row, or any command
    /// that takes the job over.
    fn retire_runner_token(&self, job_id: &str) {
        lock_tokens(&self.runner_tokens).remove(job_id);
    }

    /// Retire the job's runner token only while it is still this runner's: the
    /// terminal write of a runner a pause superseded must not revoke the token
    /// of the runner that took the job over.
    fn retire_own_runner_token(&self, job_id: &str, token: u64) {
        let mut tokens = lock_tokens(&self.runner_tokens);
        if tokens.get(job_id).copied() == Some(token) {
            tokens.remove(job_id);
        }
    }

    /// Register this runner as relocating `job_id`'s product until the guard
    /// drops. Taken before the pre-move stop check, so a pause + resume
    /// landing right after that check spawns a successor which still sees the
    /// move in flight.
    fn begin_relocation(&self, job_id: &str, token: u64) -> RelocationGuard<'_> {
        let registered = {
            // The ownership read and the registration share one critical
            // section, so a resume cannot retire this token between them.
            let tokens = lock_tokens(&self.runner_tokens);
            let owns = tokens.get(job_id).copied() == Some(token);
            let mut map = lock_relocations(&self.relocating);
            // The job's own runner always claims the move, taking over a
            // superseded predecessor's stale entry: a stale entry must not
            // make the real mover skip its claim, or a third runner would
            // start beside an unregistered move. A superseded runner never
            // registers — its pre-check stands it down at once — so its exit
            // can never clear a live owner's entry.
            if owns {
                map.insert(job_id.to_string(), token);
                Some(job_id.to_string())
            } else {
                None
            }
        };
        RelocationGuard {
            manager: self,
            job_id: registered,
            token,
        }
    }

    /// True while a runner other than `token` is moving this job's product
    /// out of the work dir.
    fn relocation_in_flight(&self, job_id: &str, token: u64) -> bool {
        lock_relocations(&self.relocating)
            .get(job_id)
            .copied()
            .is_some_and(|owner| owner != token)
    }

    /// Drop the job's marker if it is still the one this call raised. Every
    /// command that raises a marker before writing the row it exists for
    /// (pause, cancel) retracts it when that write cannot happen — but never a
    /// marker a racing command has since replaced.
    fn retract_stop_marker(&self, job_id: &str, kind: StopKind) {
        if let Ok(mut flags) = self.stop_flags.lock()
            && flags.get(job_id).copied() == Some(kind)
        {
            flags.remove(job_id);
        }
    }

    /// What a runner must do at a checkpoint. The marker is read before the
    /// token on purpose: a command that supersedes a runner raises its marker
    /// first and retires the token second, so reading in that order can miss a
    /// marker but never miss the supersede. The missed marker is read again
    /// once the token is gone — a first read landing before the marker and the
    /// token read landing after the retire would otherwise report a pause as a
    /// plain supersede, and the post-move arm hands a Running row (its Paused
    /// write not landed yet) back to the pause of a job already delivered.
    /// The marker also wins over the token — a cancelled job must end Failed
    /// even when a newer runner owns it.
    fn stop_disposition_for(&self, job_id: &str, token: u64) -> Option<StopDisposition> {
        let marker = stop_kind_of(&self.stop_flags, job_id);
        // Test seam: a command's marker-then-token write lands between the
        // two reads (see stop_read_hook).
        #[cfg(test)]
        stop_read_hook::fire(job_id);
        if let Some(kind) = marker {
            return stop_disposition(Some(kind));
        }
        if owns_job(&self.runner_tokens, job_id, token) {
            return None;
        }
        stop_disposition(stop_kind_of(&self.stop_flags, job_id))
            .or(Some(StopDisposition::StandDown))
    }

    /// Startup orphan cleanup, off the window-reveal path: the sweep is
    /// disk-bound and the app must not wait on it before showing the UI.
    /// Holds the maintenance lock while sweeping; `spawn_runner` takes the
    /// same lock before spilling any runner, so a resumed job's work dir
    /// never races the sweep. B9: a session recovered from a corrupt
    /// database skips this entirely — its keep set is empty and sweeping
    /// would delete every interrupted .part work dir; the next healthy
    /// launch cleans them.
    pub fn spawn_startup_maintenance(&self) {
        let this = self.clone();
        let gate = self.startup_maintenance.clone();
        std::thread::spawn(move || {
            let _maintenance = gate
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let jobs = match this.list() {
                Ok(jobs) => jobs,
                Err(_) => return, // cannot build a keep set; skip, not evict
            };
            let active_ids = work_dir_keep_ids(&jobs);
            let removed = cleanup_orphan_work_dirs(&this.work_root, &active_ids);
            if removed > 0 {
                tracing::info!(target: "core", "app: 清理孤儿工作目录 {removed} 个");
            }
        });
    }

    fn spawn_runner(&self, job_id: String) {
        // The first runner waits for the startup maintenance sweep to
        // finish (a resumed job's work dir must not race the sweep).
        let _maintenance_gate = self
            .startup_maintenance
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let token = self.mint_runner_token(&job_id);
        let this = self.clone();
        let task_id = job_id.clone();
        // Use Tauri's runtime so sync commands can spawn without a current Tokio handle.
        let handle = async_runtime::spawn(async move {
            // A panic must not silently kill the runner and freeze the row at
            // Running; poll the job under catch_unwind and treat the unwind
            // like a downloader error — minus the fragment cleanup, a
            // deliberate asymmetry: a downloader error means the run was
            // declared unresumable, while a panic is this code's own bug and
            // says nothing about the partial files, so a retry keeps them.
            if let Err(payload) = CatchUnwind(Box::pin(this.run_job(job_id.clone(), token))).await {
                // The registered yt-dlp tree is owned by `children`, not by
                // this future: dropping the panicked future would leave the
                // process tree alive and writing the work dir a retry then
                // reuses. Kill this run's own registration before the row is
                // rewritten, covering both disposition branches below: a stop
                // command's own kill may already have landed (the token guard
                // makes this a harmless no-op), but a pause whose kill raced
                // ahead of the runner's registration leaves this run's
                // process alive under a marker only this call can reap. The
                // token check keeps a child a superseding run registered out
                // of reach, same as every other registry touch.
                ytdlp::kill_registered_child(&this.children, &job_id, token).await;
                // Same stop dispatch as a downloader error: a pause/cancel or
                // a superseding command's marker wins over the Failed write
                // (fail_job re-checks under the db lock).
                match this.stop_disposition_for(&job_id, token) {
                    // The payload is deliberately not logged on this arm: the
                    // disposition (pause/cancel/superseded) is the outcome's
                    // explanation and apply_stop_disposition traces it at
                    // debug. The error line below exists for the arm where
                    // nothing else says why the run ended.
                    Some(disposition) => this.apply_stop_disposition(&job_id, disposition).await,
                    None => {
                        // What the core line previously lacked: the panic hook
                        // logs every panic globally, but the line naming the
                        // job said only "崩溃 {job_id}" — nothing tying a
                        // message to the run. Recover it here, the one arm
                        // with no other explanation to log.
                        let panic_message = panic_payload_message(&*payload);
                        tracing::error!(
                            target: "core",
                            "download: runner 崩溃，标记失败 {job_id}: {panic_message}"
                        );
                        this.try_fail_job(&job_id, token, "下载任务异常中止（内部错误），请重试");
                    }
                }
                this.unregister_task(&job_id, token);
            }
        });

        {
            let mut tasks = lock_running_tasks(&self.running_tasks);
            // A runner that finishes before this insert re-registers a dead
            // handle here (its unregister ran first); the stale entry then
            // only clears on the job's next stop. The window is inherent to
            // spawn-then-insert — closing it needs the handle at spawn time,
            // which async_runtime::spawn does not give.
            tasks.insert(task_id, (token, handle));
        }
    }

    /// Drop this runner's task handle, but only while it is still this
    /// runner's: a superseded runner must not unregister the handle its
    /// successor needs for the next pause's immediate abort.
    fn unregister_task(&self, job_id: &str, token: u64) {
        let mut tasks = lock_running_tasks(&self.running_tasks);
        if let Some((owner, _)) = tasks.get(job_id)
            && *owner == token
        {
            tasks.remove(job_id);
        }
    }

    async fn run_job(&self, job_id: String, token: u64) {
        let _permit = match self.semaphore.acquire().await {
            Ok(permit) => RunnerPermit::new(permit, &self.concurrency),
            Err(_) => return,
        };

        // A wake delivered after the exit teardown (the kill's freed permit
        // can beat the abort's cancellation) must not start anything: the
        // process is going away and no teardown is left to stop it.
        if self.abandoned.load(Ordering::SeqCst) {
            return;
        }

        if let Some(d) = self.stop_disposition_for(&job_id, token) {
            self.apply_stop_disposition(&job_id, d).await;
            return;
        }

        let save_dir = match self.effective_save_dir() {
            Ok(dir) => dir,
            Err(e) => {
                self.try_fail_job(&job_id, token, &e.to_string());
                return;
            }
        };
        if let Err(e) = check_save_dir_writable(&save_dir) {
            self.try_fail_job(&job_id, token, &e.to_string());
            return;
        }

        // A predecessor runner may still be moving this job's product out of
        // the work dir (a pause + immediate resume while the cross-volume copy
        // runs). Starting now would relocate the same file beside it or find
        // the work dir already emptied by that move and download the video
        // again; wait for the move to settle and let the row decide. Only a
        // Pending row waits: with any other status another path already
        // settled the job.
        while self.relocation_in_flight(&job_id, token) {
            #[cfg(test)]
            relocation_wait_hook::fire(&job_id);
            let settled = match lock_db(&self.db).find_job(&job_id) {
                Ok(Some(job)) => job.status != JobStatus::Pending,
                Ok(None) => true,
                Err(_) => false,
            };
            if settled {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }

        // Read → status check → stop re-check → write Running must happen in
        // one db critical section: a pause landing between the checks must not
        // leave a zombie Running row (no process, no runner) behind. While the
        // db lock is held, only calls that never re-acquire it may run: Db
        // methods plus stop_kind_of/owns_job, whose locks (stop_flags, then
        // runner_tokens) are never held while another is taken;
        // try_fail_job/emit run after the lock is released.
        let mut fail_msg: Option<String> = None;
        let mut start: Option<DownloadJob> = None;
        // Poison recovery matches lock_db's rule: resume/retry wrote this
        // Pending row through a recovered lock, and the runner dying on the
        // same poison is exactly what that recovery exists to prevent.
        {
            let db = lock_db(&self.db);
            match db.get_job(&job_id) {
                Ok(job) => {
                    // The start section is the last gate before a transfer: a
                    // runner a pause (or any later command) superseded must not
                    // write Running here — resume() has already cleared the
                    // marker and put the row back to Pending, so only the token
                    // can still tell it that it no longer owns the job.
                    if self.stop_disposition_for(&job_id, token).is_none()
                        && job.status == JobStatus::Pending
                    {
                        let mut running = job;
                        running.status = JobStatus::Running;
                        // Bake datetime tokens once and persist the result: a
                        // resume/retry re-runs this same path, and re-baking
                        // with a fresh clock would rename the target file and
                        // restart the transfer instead of continuing the .part.
                        running.output_template = naming::bake_local_datetime_tokens(
                            &running.output_template,
                            &chrono::Local::now(),
                        );
                        if let Err(e) = db.update_job(&running) {
                            tracing::debug!(target: "core", "download: 状态写入失败 {job_id}: {e}");
                        }
                        start = Some(running);
                    }
                }
                Err(e) => fail_msg = Some(e.to_string()),
            }
        }
        if let Some(msg) = fail_msg {
            self.try_fail_job(&job_id, token, &msg);
            return;
        }
        let Some(running) = start else {
            if let Some(d) = self.stop_disposition_for(&job_id, token) {
                self.apply_stop_disposition(&job_id, d).await;
            }
            self.unregister_task(&job_id, token);
            return;
        };
        tracing::info!(target: "core", "download: 开始 {job_id}");
        self.emit(&running);

        if let Some(d) = self.stop_disposition_for(&job_id, token) {
            self.apply_stop_disposition(&job_id, d).await;
            return;
        }

        let work = fsutil::work_dir_for(&self.work_root, &job_id);
        // Only a finished leftover is worth relocating. Fragments from a
        // previous attempt (a merge that never ran: the 0.4.0 macOS failure
        // mode, or a user config that keeps streams separate) are skipped so
        // the retry downloads again instead of delivering a video-only or
        // audio-only file as a success.
        // With the offline package on, only a media file may be the leftover
        // product: a sidecar from an interrupted relocation must not be
        // delivered as the video.
        let candidate = if self.offline_package_enabled_for(&running) {
            fsutil::find_work_media_product(&work)
        } else {
            fsutil::find_work_product(&work)
        };
        let recoverable = candidate
            .filter(|path| !crate::ytdlp::looks_unmerged(path, fsutil::count_media_files(&work)))
            // Fragments coexisting with a candidate product mean the pipeline
            // is mid-flight (a killed merge leaves `…temp.mp4` next to the
            // fragments); never relocate from such a dir — re-run instead.
            .filter(|_| !fsutil::has_fragment_leftovers(&work));
        if let Some(work_path) = recoverable {
            let package = self.build_offline_package(&running, &work_path).await;
            if let Some(d) = self.stop_disposition_for(&job_id, token) {
                self.apply_stop_disposition(&job_id, d).await;
                return;
            }
            match self.complete_relocation(&job_id, token, &running, &work_path, &save_dir, package)
            {
                Ok(()) => {
                    self.unregister_task(&job_id, token);
                    return;
                }
                Err(e) => {
                    self.try_fail_job(&job_id, token, &e);
                    self.unregister_task(&job_id, token);
                    return;
                }
            }
        }

        let db = Arc::clone(&self.db);
        let progress = Arc::clone(&self.progress);
        let stop_flags = Arc::clone(&self.stop_flags);
        let runner_tokens = Arc::clone(&self.runner_tokens);
        let progress_gate: Arc<Mutex<Option<(f64, std::time::Instant)>>> =
            Arc::new(Mutex::new(None));
        // The tick events carry the start-of-run row's error/output_path:
        // the start section read the row fresh, and while the runner owns
        // the token only terminal writes (which the tick guard excludes) can
        // change those fields — so the snapshot is the row's truth for the
        // whole Running phase, and the per-tick full-row SELECT is gone.
        let running_for_events = running.clone();
        let on_progress = {
            let job_id = job_id.clone();
            let progress_gate = Arc::clone(&progress_gate);
            Box::new(move |update: ProgressUpdate| {
                let now = std::time::Instant::now();
                {
                    let mut gate = progress_gate.lock().unwrap_or_else(|e| e.into_inner());
                    if !should_persist_progress(*gate, update.percent, now) {
                        return;
                    }
                    *gate = Some((update.percent, now));
                }
                let db = db.lock().unwrap_or_else(|e| e.into_inner());
                // The stop and ownership checks belong in the same critical
                // section as the write they guard (the start section's
                // rule): a pause/resume completing between an earlier check
                // and this lock would let a superseded runner's tick put the
                // row back to Running and stall the runner that owns it.
                // Nor may a late tick resurrect a cancelled/failed/done
                // job — update_job_progress's WHERE clause carries that
                // status guard.
                if stop_kind_of(&stop_flags, &job_id).is_some()
                    || !owns_job(&runner_tokens, &job_id, token)
                {
                    return;
                }
                // B13: one narrow write replaces the per-tick full-row
                // SELECT + full-row UPDATE. The emit stays under this lock
                // on purpose: the event says "running", and releasing the
                // lock between the write and the emit could let a pause's
                // event land first and order the two backwards in the UI.
                let written = db
                    .update_job_progress(&job_id, update.percent / 100.0)
                    .unwrap_or_else(|e| {
                        tracing::debug!(target: "core", "download: 状态写入失败 {job_id}: {e}");
                        false
                    });
                if !written {
                    return;
                }
                progress.emit_progress(DownloadProgressEvent {
                    id: job_id.clone(),
                    progress: update.percent / 100.0,
                    status: JobStatus::Running,
                    error: running_for_events.error.clone(),
                    output_path: running_for_events.output_path.clone(),
                    speed: update.speed,
                    eta: update.eta,
                    downloaded_bytes: update.downloaded_bytes,
                    total_bytes: update.total_bytes,
                    updated_at: None,
                });
            }) as Box<dyn Fn(ProgressUpdate) + Send>
        };

        if let Some(d) = self.stop_disposition_for(&job_id, token) {
            self.apply_stop_disposition(&job_id, d).await;
            return;
        }

        let result = self.downloader.run(&running, token, on_progress).await;

        if let Some(d) = self.stop_disposition_for(&job_id, token) {
            self.apply_stop_disposition(&job_id, d).await;
            return;
        }

        match result {
            Ok(reported_path) => {
                let work_path = resolve_work_product(&work, &reported_path);
                match work_path {
                    Some(path) => {
                        let package = self.build_offline_package(&running, &path).await;
                        if let Some(d) = self.stop_disposition_for(&job_id, token) {
                            self.apply_stop_disposition(&job_id, d).await;
                            return;
                        }
                        if let Err(e) = self.complete_relocation(
                            &job_id, token, &running, &path, &save_dir, package,
                        ) {
                            self.try_fail_job(&job_id, token, &e);
                        }
                    }
                    None => {
                        self.try_fail_job(
                            &job_id,
                            token,
                            &format!(
                                "下载完成但未找到输出文件（yt-dlp 回报: {}）",
                                reported_path.display()
                            ),
                        );
                    }
                }
            }
            Err(err) => {
                // Prefer the stop marker over a kill/pipe race error from yt-dlp.
                match self.stop_disposition_for(&job_id, token) {
                    Some(StopDisposition::MarkCancelled) => self.try_cancel(&job_id).await,
                    Some(StopDisposition::ReturnSilently) => {
                        tracing::debug!(target: "core", "download: 暂停期间忽略错误 {job_id}: {err}");
                    }
                    // The paused runner's error text is the pause itself
                    // ("用户暂停下载"): landing it on the job the user already
                    // resumed would fail a download that is running fine.
                    Some(StopDisposition::StandDown) => {
                        tracing::debug!(target: "core", "download: 已被更新的任务接管，忽略错误 {job_id}: {err}");
                    }
                    // Real error: only a pause (above) keeps the work dir — its
                    // `.part` files are the whole point of resuming.
                    None => self.try_fail_download(&job_id, token, &err),
                }
            }
        }

        self.unregister_task(&job_id, token);
    }

    /// fail_job is the last write standing between a task and its Failed row;
    /// when even that fails the job would vanish from the log's perspective,
    /// so leave an error trace instead of a bare swallow.
    fn try_fail_job(&self, job_id: &str, token: u64, error: &str) {
        if let Err(e) = self.fail_job(job_id, token, error.to_string(), false) {
            tracing::error!(target: "core", "download: 状态写入失败 {job_id}: {e}");
        }
    }

    /// The downloader itself failed, rather than reporting a stop: the failed
    /// attempt's fragments are not a resumable product, so they go with the
    /// Failed row — inside fail_job's guarded scope, or a pause landing in
    /// between would leave a Paused row whose `.part` files are already gone.
    fn try_fail_download(&self, job_id: &str, token: u64, error: &str) {
        if let Err(e) = self.fail_job(job_id, token, error.to_string(), true) {
            tracing::error!(target: "core", "download: 状态写入失败 {job_id}: {e}");
        }
    }

    /// Same contract as try_fail_job: cancel persists the Cancelled status, so
    /// a swallowed failure must still leave an error trace.
    async fn try_cancel(&self, job_id: &str) {
        if let Err(e) = self.cancel(job_id).await {
            tracing::error!(target: "core", "download: 状态写入失败 {job_id}: {e}");
        }
    }

    /// Fail the job unless a stop command or a newer runner owns it now. The
    /// row read, the ownership check and the write share one db critical
    /// section (the rule pause(), resume() and the run_job start section
    /// follow): a pause landing mid-way cannot be overwritten by this stale
    /// snapshot, and the marker cleanup below cannot wipe the one it raised.
    fn fail_job(
        &self,
        job_id: &str,
        token: u64,
        error: String,
        drop_fragments: bool,
    ) -> AppResult<()> {
        let job = {
            let db = lock_db(&self.db);
            if let Some(disposition) = self.stop_disposition_for(job_id, token) {
                tracing::debug!(
                    target: "core",
                    "download: 不标记失败（{disposition:?}）{job_id}"
                );
                return Ok(());
            }
            let mut job = db.get_job(job_id)?;
            job.status = JobStatus::Failed;
            job.error = Some(error);
            db.update_job(&job)?;
            // The write stamps updated_at server-side; re-read so the emitted
            // terminal event carries the authoritative timestamp.
            let job = match db.get_job(job_id) {
                Ok(fresh) => fresh,
                Err(e) => {
                    tracing::warn!(target: "core", "download: 终态行回读失败 {job_id}: {e}");
                    // Unrefreshed rows must not assert an outdated timestamp.
                    let mut stale = job;
                    stale.updated_at = None;
                    stale
                }
            };
            // cancel() drops the work dir under the same db lock; a failed
            // download's fragments are not a resumable product either.
            if drop_fragments {
                let _ = fsutil::remove_job_work_dir(&self.work_root, job_id);
            }
            job
        };
        tracing::warn!(
            target: "core",
            "download: 失败 {job_id}: {}",
            crate::activity_log::clean_log_message(job.error.as_deref().unwrap_or("未知错误"))
        );
        // Same rule as complete_relocation: a terminal row retires its marker
        // and the token of the runner that wrote it — never a newer runner's.
        if let Ok(mut flags) = self.stop_flags.lock() {
            flags.remove(job_id);
        }
        self.retire_own_runner_token(job_id, token);
        self.emit(&job);
        Ok(())
    }

    /// Move a finished product into the save dir and mark the job Done. `Ok`
    /// means the caller has nothing left to do. A stop or a supersede seen
    /// before the move delivers nothing — a newer command's runner owns this
    /// work dir and row now; seen after it, the product is already delivered
    /// and `land_done_row` decides between the cancel's terminal row and the
    /// Done write, removing the work dir only with the write.
    fn complete_relocation(
        &self,
        job_id: &str,
        token: u64,
        running: &DownloadJob,
        work_path: &Path,
        save_dir: &Path,
        package: Option<OfflinePackage>,
    ) -> Result<(), String> {
        // Registered before the stop check below, so a pause + resume landing
        // right after it spawns a successor that still sees the move in flight.
        let _relocating = self.begin_relocation(job_id, token);
        // Checked before touching the file system: a cross-volume move is a
        // long synchronous stretch, exactly where an abort cannot reach the
        // runner that a pause superseded.
        if let Some(disposition) = self.stop_disposition_for(job_id, token) {
            tracing::debug!(target: "core", "download: 不交付（{disposition:?}）{job_id}");
            return Ok(());
        }
        let work = fsutil::work_dir_for(&self.work_root, job_id);
        let rel = match work_path.strip_prefix(&work) {
            Ok(p) => p.to_path_buf(),
            Err(_) => work_path.file_name().map(PathBuf::from).unwrap_or_default(),
        };
        if rel.as_os_str().is_empty() {
            return Err("无法确定下载文件的相对路径".into());
        }
        if rel.components().any(|c| {
            matches!(
                c,
                std::path::Component::ParentDir | std::path::Component::RootDir
            )
        }) {
            return Err("下载相对路径非法，已拒绝写出保存目录外".into());
        }
        let mut dest = save_dir.join(&rel);
        // Test seam: lands a command between the stop check above and the
        // move (see relocation_hook).
        #[cfg(test)]
        relocation_hook::fire(job_id);
        // A template without the video identity token can name two different
        // videos the same; land a later same-title product under the next copy
        // suffix instead of failing on the first one's file.
        let suffixable = !naming::template_has_video_identity(&running.output_template);
        let mut attempt = 0u32;
        let relocated = loop {
            match fsutil::relocate_file(work_path, &dest) {
                Ok(()) => break Ok(()),
                Err(e)
                    if suffixable
                        && e.kind() == std::io::ErrorKind::AlreadyExists
                        && attempt < 10_000 =>
                {
                    attempt += 1;
                    dest = save_dir.join(copy_numbered_rel(&rel, attempt));
                }
                Err(e) => break Err(e),
            }
        };
        // Name both ends when the move cannot land. The destination is what the
        // user has to deal with; the work dir is where the finished download
        // stays until they do, and the UI never shows that path — a bare
        // "destination exists" leaves them with an undeliverable download and
        // no way to find it.
        relocated.map_err(|e| {
            format!(
                "搬迁到保存目录失败: {e}；下载好的文件仍在 {}",
                work_path.display()
            )
        })?;
        let package =
            package.map(|package| self.relocate_package(&package, work_path, &dest, save_dir));
        self.land_done_row(job_id, token, running, &dest, package)
    }

    /// Move the work-dir artifacts next to the relocated product. The
    /// product may have landed under a copy suffix (`" (n)"`), so each
    /// artifact name is re-derived from the final stem; an artifact that
    /// cannot land is recorded as failed without blocking the video.
    fn relocate_package(
        &self,
        package: &OfflinePackage,
        work_path: &Path,
        dest: &Path,
        save_dir: &Path,
    ) -> OfflinePackage {
        let work_dir = work_path.parent().unwrap_or_else(|| Path::new("."));
        let old_stem = work_path
            .file_stem()
            .map(|stem| stem.to_string_lossy().to_string())
            .unwrap_or_default();
        let new_stem = dest
            .file_stem()
            .map(|stem| stem.to_string_lossy().to_string())
            .unwrap_or_default();
        // The product may sit in a subdirectory of the save dir (nested
        // filename templates): the artifacts land beside it, not at the root.
        let target_dir = dest.parent().unwrap_or(save_dir);
        let mut out = package.clone();
        let mut renames: Vec<(String, String)> = Vec::new();
        for artifact in &mut out.artifacts {
            if artifact.status != PackageArtifactStatus::Done || artifact.files.is_empty() {
                continue;
            }
            let mut moved = Vec::new();
            let mut failed = 0usize;
            for file in &artifact.files {
                let new_name = rename_with_stem(file, &old_stem, &new_stem);
                if new_name != *file {
                    renames.push((file.clone(), new_name.clone()));
                }
                match fsutil::relocate_file(&work_dir.join(file), &target_dir.join(&new_name)) {
                    Ok(()) => moved.push(new_name),
                    Err(e) => {
                        failed += 1;
                        tracing::warn!(
                            target: "core",
                            "download: 离线包文件搬迁失败 {file}: {e}"
                        );
                    }
                }
            }
            artifact.files = moved;
            if failed > 0 && artifact.files.is_empty() {
                artifact.status = PackageArtifactStatus::Failed;
                artifact.message = Some(format!("离线包文件搬迁失败（{failed} 个）"));
            } else if failed > 0 {
                let note = format!("部分离线包文件搬迁失败（{failed} 个）");
                artifact.message = Some(match artifact.message.take() {
                    Some(prev) => format!("{prev}；{note}"),
                    None => note,
                });
            }
        }
        if !renames.is_empty() {
            rewrite_renamed_sidecars(&out, target_dir, &old_stem, &new_stem, &renames);
        }
        out
    }

    /// Whether this job runs the Bilibili offline package (deps wired, the
    /// setting on, a Bilibili video job): only then can sidecars live in its
    /// work dir.
    fn offline_package_enabled_for(&self, running: &DownloadJob) -> bool {
        self.offline_package.is_some()
            && running.platform == "bilibili"
            && running.audio_format.is_none()
            && self
                .settings
                .lock()
                .map(|settings| settings.offline_package_enabled)
                .unwrap_or(false)
    }

    /// Build the Bilibili offline package into the work dir beside a
    /// finished product. `None` when the feature is off, the job is not a
    /// Bilibili video, or the manager has no package deps (tests).
    async fn build_offline_package(
        &self,
        running: &DownloadJob,
        work_path: &Path,
    ) -> Option<OfflinePackage> {
        let deps = self.offline_package.as_ref()?;
        if !self.offline_package_enabled_for(running) {
            return None;
        }
        let dir = work_path.parent()?;
        let stem = work_path.file_stem()?.to_string_lossy().to_string();
        let request = crate::offline_package::PackageRequest {
            api_base: crate::offline_package::PackageRequest::API_BASE.to_string(),
            dir: dir.to_path_buf(),
            stem,
            bvid: running.video_id.clone(),
            page_index: running.page_index,
            title: running.title.clone(),
            uploader: running.uploader.clone(),
            duration_secs: running.duration_secs,
            webpage_url: running.url.clone(),
            thumbnail_url: running.thumbnail_url.clone(),
            cookie_header: usable_cookie_header(&deps.auth),
        };
        Some(crate::offline_package::generate(&deps.client, &request).await)
    }

    /// The Done write, cut out of `complete_relocation` so its guard is
    /// testable on its own: the stop/ownership re-check shares the db
    /// critical section with the write (fail_job's rule). A cancel landing
    /// during the relocation stretch has already terminaled the row; this
    /// write must not go over it. A pause landing there has not: the product
    /// is delivered, so a row still waiting for its resume takes the Done
    /// write — a resume would find nothing to continue and download the file
    /// a second time next to the delivered one.
    ///
    /// The work dir goes with the Done write, removed under the same lock and
    /// only on the paths that write: a superseded runner whose successor is
    /// already running (a Running row under the successor's token) leaves the
    /// dir to it. Every path that does write makes the row terminal, so no
    /// runner can be downloading into the dir at that moment.
    fn land_done_row(
        &self,
        job_id: &str,
        token: u64,
        running: &DownloadJob,
        dest: &Path,
        package: Option<OfflinePackage>,
    ) -> Result<(), String> {
        let exact = exact_output_path_record(dest);
        // Stat before taking the db lock: a slow filesystem (network save
        // dir) must not stall every other job's writes while this row lands.
        let file_size = std::fs::metadata(dest)
            .ok()
            .map(|m| m.len())
            .or(running.file_size);
        let done = {
            let db = lock_db(&self.db);
            if let Some(disposition) = self.stop_disposition_for(job_id, token) {
                match disposition {
                    StopDisposition::MarkCancelled => {
                        tracing::debug!(
                            target: "core",
                            "download: 不覆盖停止终态（{disposition:?}）{job_id}"
                        );
                        // The relocation already delivered the file before the
                        // cancel landed; the row stays Failed, but its message
                        // must say where the finished product is — nothing else
                        // ever names the save-dir location again.
                        match db.get_job(job_id) {
                            Ok(mut row) => {
                                row.error =
                                    Some(format!("已取消；成品已交付至 {}", dest.display()));
                                // The relocated sidecars exist on disk: keep
                                // their manifest on the row so the delete path
                                // can still find and remove them.
                                row.package = package;
                                if let Err(e) = db.update_job(&row) {
                                    tracing::warn!(
                                        target: "core",
                                        "download: 取消附注写入失败 {job_id}: {e}"
                                    );
                                }
                            }
                            Err(e) => {
                                tracing::warn!(
                                    target: "core",
                                    "download: 取消附注读取失败 {job_id}: {e}"
                                );
                            }
                        }
                        return Ok(());
                    }
                    StopDisposition::ReturnSilently | StopDisposition::StandDown => {
                        // The move delivered the product, so a row still
                        // waiting to be resumed has nothing to continue from:
                        // left Paused, the resume downloads again and lands
                        // beside the delivered file (a copy suffix, or a
                        // relocation failure). Under a pause marker no runner
                        // is live — the pause write stands down on a terminal
                        // row — so a Running row counts too; with only the
                        // token retired (resume/retry), a Running row is the
                        // new runner's and stays its own.
                        let takes_done = match db.find_job(job_id) {
                            Ok(Some(row)) => {
                                matches!(
                                    (disposition, row.status),
                                    (
                                        StopDisposition::ReturnSilently,
                                        JobStatus::Pending | JobStatus::Running | JobStatus::Paused
                                    ) | (
                                        StopDisposition::StandDown,
                                        JobStatus::Pending | JobStatus::Paused
                                    )
                                )
                            }
                            Ok(None) => false,
                            Err(e) => {
                                tracing::warn!(
                                    target: "core",
                                    "download: 暂停后行回读失败 {job_id}: {e}"
                                );
                                false
                            }
                        };
                        if !takes_done {
                            tracing::debug!(
                                target: "core",
                                "download: 不覆盖停止终态（{disposition:?}）{job_id}"
                            );
                            return Ok(());
                        }
                        tracing::info!(
                            target: "core",
                            "download: 暂停在搬迁后落下，成品已交付，记录为完成 {job_id}"
                        );
                    }
                }
            }
            if let Err(e) = db.set_output_path_exact(job_id, exact.as_deref()) {
                tracing::warn!(target: "core", "download: 精确路径写入失败 {job_id}: {e}");
            }
            let mut done = running.clone();
            done.status = JobStatus::Done;
            done.progress = 1.0;
            done.output_path = Some(dest.to_string_lossy().into());
            done.file_size = file_size;
            done.error = None;
            done.package = package;
            // Test seam: drops the row so the write misses (see terminal_write_hook).
            #[cfg(test)]
            terminal_write_hook::fire(&db, job_id);
            // A cancel whose marker landed after the snapshot above (its
            // token retire still pending, so the token read as owned) wins
            // over this write: the snapshot's marker and token reads are two
            // steps, and a Done write here would go over the cancel in
            // flight and clear its marker. Stand down without touching the
            // marker, the token or the row — cancel's own Failed write is
            // waiting on this lock and owns all three.
            if stop_kind_of(&self.stop_flags, job_id) == Some(StopKind::Cancel) {
                tracing::debug!(target: "core", "download: 取消已在途中，不写入完成 {job_id}");
                return Ok(());
            }
            let done = match db.update_job(&done) {
                Ok(()) => {
                    // The write stamps updated_at server-side; re-read so the
                    // emitted terminal event carries the authoritative timestamp.
                    match db.get_job(job_id) {
                        Ok(fresh) => fresh,
                        Err(e) => {
                            tracing::warn!(
                                target: "core",
                                "download: 终态行回读失败 {job_id}: {e}"
                            );
                            let mut stale = done;
                            stale.updated_at = None;
                            stale
                        }
                    }
                }
                Err(e) => {
                    tracing::error!(target: "core", "download: 状态写入失败 {job_id}: {e}");
                    let mut stale = done;
                    stale.updated_at = None;
                    stale
                }
            };
            // The product is delivered and the row terminal: the work dir has
            // no user-reachable future (resume and retry refuse a Done row).
            let _ = fsutil::remove_job_work_dir(&self.work_root, job_id);
            done
        };
        // A terminal write retires the pause that raced this completion —
        // otherwise the marker stays with no later path to clear it. Only the
        // runner's own kind: a Cancel marker belongs to the cancel that
        // raised it and is still steering that command's row write.
        self.retract_stop_marker(job_id, StopKind::Pause);
        // The token goes with it — its own, never a newer runner's.
        self.retire_own_runner_token(job_id, token);
        tracing::info!(target: "core", "download: 完成 {job_id} -> {}", dest.display());
        self.emit(&done);
        Ok(())
    }

    /// Dispatch at a stop checkpoint: re-assert Failed for a cancel; return
    /// silently for a pause — its row (Paused) and work dir are already final,
    /// and calling cancel()/fail_job here would delete the `.part` files or
    /// paint a pause as a failure. A superseded runner stands down the same way,
    /// for the same reason: the newer command's runner owns both.
    async fn apply_stop_disposition(&self, job_id: &str, disposition: StopDisposition) {
        match disposition {
            StopDisposition::MarkCancelled => self.try_cancel(job_id).await,
            StopDisposition::ReturnSilently => {
                tracing::debug!(target: "core", "download: 已按暂停停止 {job_id}");
            }
            StopDisposition::StandDown => {
                tracing::debug!(target: "core", "download: 已被更新的任务接管 {job_id}");
            }
        }
    }

    fn emit(&self, job: &DownloadJob) {
        // Only terminal events carry the persisted write time: pause, resume,
        // retry and run-start emit their pre-write snapshot, so a timestamp
        // there would be stale and would overwrite the snapshot on the frontend.
        let terminal = matches!(job.status, JobStatus::Done | JobStatus::Failed);
        self.progress.emit_progress(DownloadProgressEvent {
            id: job.id.clone(),
            progress: job.progress,
            status: job.status.clone(),
            error: job.error.clone(),
            output_path: job.output_path.clone(),
            speed: None,
            eta: None,
            downloaded_bytes: None,
            total_bytes: None,
            updated_at: if terminal {
                job.updated_at.clone()
            } else {
                None
            },
        });
    }

    /// Directory downloads write to: the session override while one is set,
    /// else the configured `save_dir`.
    /// Whether the session-only save-dir fallback is still in effect. The
    /// startup notice derived from it is only truthful while this is true:
    /// once the user changes the save dir, `update_settings` drops the
    /// override and downloads go to the configured path.
    pub fn save_dir_override_active(&self) -> AppResult<bool> {
        Ok(self.save_dir_override.lock().map_err(lock_err)?.is_some())
    }

    pub fn effective_save_dir(&self) -> AppResult<PathBuf> {
        if let Some(dir) = self.save_dir_override.lock().map_err(lock_err)?.clone() {
            return Ok(dir);
        }
        Ok(PathBuf::from(
            &self.settings.lock().map_err(lock_err)?.save_dir,
        ))
    }

    /// Stand-in save dir for this session only (startup fallback), or `None`
    /// to go back to the configured value. Never written to settings.
    pub fn set_save_dir_override(&self, dir: Option<PathBuf>) -> AppResult<()> {
        *self.save_dir_override.lock().map_err(lock_err)? = dir;
        Ok(())
    }
}

/// Usable without creating it: an absent configured save dir means the drive
/// is still unmounted, and `create_dir_all` at its mountpoint would shadow the
/// mount when it returns. `check_save_dir_writable` only creates what is
/// missing, so an existing directory is probed without side effects.
fn save_dir_available(dir: &Path) -> bool {
    dir.is_dir() && check_save_dir_writable(dir).is_ok()
}

pub fn check_save_dir_writable(path: &Path) -> AppResult<()> {
    if path.as_os_str().is_empty() {
        return Err(AppError::Message("未设置保存目录".into()));
    }
    fs::create_dir_all(path)?;
    let probe = path.join(format!(
        ".videofetch_write_test_{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    fs::write(&probe, b"")?;
    fs::remove_file(probe)?;
    Ok(())
}

fn new_job_id() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("job-{nanos}-{seq}")
}

/// Mint an id for one enqueue call's batch (multi-P enqueue or one space
/// batch call). The backend owns this key; frontends never supply one.
pub(crate) fn new_batch_id() -> String {
    new_batch_id_for("")
}

/// Batch id with a source prefix (`batch-favorites-...` / `batch-watchlater-...`
/// / `batch-space-...`) so queue grouping can label the batch without a schema
/// column. Empty prefix keeps the legacy `batch-...` shape.
pub(crate) fn new_batch_id_for(prefix: &str) -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    let tag = prefix.trim_matches('-');
    let kind = if tag.is_empty() {
        String::new()
    } else {
        format!("-{tag}")
    };
    format!("batch{kind}-{nanos}-{seq}")
}

fn lock_err<T>(_: std::sync::PoisonError<T>) -> AppError {
    AppError::Message("lock poisoned".into())
}

/// Acquire the job db with poison recovery, matching the `lock_tokens`
/// precedent: a panic while holding the lock must not freeze every later
/// terminal write behind "lock poisoned" — the poisoned guard still holds a
/// sound `Db` (SQLite owns row-level consistency), and the panic/error paths'
/// Failed/Done writes are the last thing standing between a stopped runner
/// and a row stuck at Running.
fn lock_db(db: &Mutex<Db>) -> std::sync::MutexGuard<'_, Db> {
    db.lock().unwrap_or_else(|e| e.into_inner())
}

/// A progress tick is persisted and emitted only when it moves the bar at
/// least this many percentage points, or PROGRESS_MIN_INTERVAL has passed
/// since the last persisted tick. yt-dlp reports several lines a second and
/// every one of them used to cost a full-row read+write under the db lock
/// plus an IPC emit.
pub(crate) const PROGRESS_MIN_DELTA: f64 = 0.5;
pub(crate) const PROGRESS_MIN_INTERVAL: std::time::Duration = std::time::Duration::from_millis(500);

fn should_persist_progress(
    prev: Option<(f64, std::time::Instant)>,
    pct: f64,
    now: std::time::Instant,
) -> bool {
    match prev {
        None => true,
        Some((last_pct, last_at)) => {
            (pct - last_pct).abs() >= PROGRESS_MIN_DELTA
                || now.duration_since(last_at) >= PROGRESS_MIN_INTERVAL
        }
    }
}

/// Test-only fault injection for the terminal-write failure regression tests
/// (`cancel_marked`, `pause_marked`, `land_done_row`). When armed for a job
/// id, the hook drops that row just before the terminal write, so the UPDATE
/// misses (`updated == 0`) and the write fails the way a vanished row does.
/// Poisoning can no longer fail these writes now that `lock_db` recovers the
/// guard, so the write itself must be broken to pin the failure paths.
/// Unarmed — and in production builds — the hook is never called.
#[cfg(test)]
mod terminal_write_hook {
    use std::sync::Mutex;

    use crate::db::Db;

    /// A set, not a single slot: the cancel, pause and done failure tests
    /// arm different ids in parallel, and one slot would let either test
    /// disarm the other.
    static ARMED: Mutex<Vec<String>> = Mutex::new(Vec::new());

    /// Disarms its own id when dropped (also on test panic).
    pub struct Guard {
        job_id: String,
    }

    impl Drop for Guard {
        fn drop(&mut self) {
            ARMED.lock().unwrap().retain(|id| id != &self.job_id);
        }
    }

    /// Arm the hook for calls whose job id matches.
    pub fn arm(job_id: &str) -> Guard {
        ARMED.lock().unwrap().push(job_id.to_owned());
        Guard {
            job_id: job_id.to_owned(),
        }
    }

    /// Called between the row read and the terminal write. See module docs.
    pub fn fire(db: &Db, job_id: &str) {
        let armed = ARMED.lock().unwrap();
        if armed.iter().any(|id| id == job_id) {
            drop(armed);
            let _ = db.delete_job(job_id);
        }
    }
}

/// Test-only seam for the relocation stretch of `complete_relocation`: fires
/// after the pre-move stop check and before the move, where a command can
/// land and no abort reaches the runner. A test arms one callback per job
/// id; it runs once and is consumed. Unarmed — and in production builds —
/// the hook is never called.
#[cfg(test)]
mod relocation_hook {
    use std::sync::Mutex;

    type Callback = Box<dyn FnOnce() + Send>;

    static ARMED: Mutex<Vec<(String, Callback)>> = Mutex::new(Vec::new());

    /// Run the callback armed for `job_id`, if any, exactly once.
    pub fn fire(job_id: &str) {
        let callback = {
            let mut armed = ARMED.lock().unwrap();
            armed
                .iter()
                .position(|(id, _)| id == job_id)
                .map(|pos| armed.remove(pos).1)
        };
        if let Some(callback) = callback {
            callback();
        }
    }

    /// Arm `callback` for the next `complete_relocation` of `job_id`.
    pub fn arm(job_id: &str, callback: impl FnOnce() + Send + 'static) {
        ARMED
            .lock()
            .unwrap()
            .push((job_id.to_owned(), Box::new(callback)));
    }
}

/// Test seam for `stop_disposition_for`: runs once, armed per job id,
/// between its marker read and its token read — the window a pause's
/// marker-then-token write can land in. Unarmed — and in production builds —
/// the hook is never called.
#[cfg(test)]
mod stop_read_hook {
    use std::sync::Mutex;

    type Callback = Box<dyn FnOnce() + Send>;

    static ARMED: Mutex<Vec<(String, Callback)>> = Mutex::new(Vec::new());

    /// Run the callback armed for `job_id`, if any, exactly once.
    pub fn fire(job_id: &str) {
        let callback = {
            let mut armed = ARMED.lock().unwrap();
            armed
                .iter()
                .position(|(id, _)| id == job_id)
                .map(|pos| armed.remove(pos).1)
        };
        if let Some(callback) = callback {
            callback();
        }
    }

    /// Arm `callback` for the next `stop_disposition_for` of `job_id`.
    pub fn arm(job_id: &str, callback: impl FnOnce() + Send + 'static) {
        ARMED
            .lock()
            .unwrap()
            .push((job_id.to_owned(), Box::new(callback)));
    }
}

/// Test seam for the successor's relocation wait in `run_job`: fires on each
/// loop iteration that finds a move in flight, so a test can wait for the
/// successor to actually reach the wait instead of guessing with sleeps.
/// Unarmed — and in production builds — the hook is never called.
#[cfg(test)]
mod relocation_wait_hook {
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    static ARMED: Mutex<Vec<String>> = Mutex::new(Vec::new());
    static SEEN: Mutex<Vec<String>> = Mutex::new(Vec::new());

    /// Disarms its own id when dropped (also on test panic).
    pub struct Guard {
        job_id: String,
    }

    impl Drop for Guard {
        fn drop(&mut self) {
            ARMED.lock().unwrap().retain(|id| id != &self.job_id);
            SEEN.lock().unwrap().retain(|id| id != &self.job_id);
        }
    }

    /// Record that a waiting runner reached the wait for `job_id`.
    pub fn fire(job_id: &str) {
        let armed = ARMED.lock().unwrap();
        if armed.iter().any(|id| id == job_id) {
            SEEN.lock().unwrap().push(job_id.to_owned());
        }
    }

    /// Arm the hook for `job_id`; `wait_seen` reports whether a runner has
    /// reached the wait since.
    pub fn arm(job_id: &str) -> Guard {
        ARMED.lock().unwrap().push(job_id.to_owned());
        Guard {
            job_id: job_id.to_owned(),
        }
    }

    /// True once a runner has reached the wait for `job_id`, waiting up to
    /// `timeout` for it.
    pub fn wait_seen(job_id: &str, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        loop {
            if SEEN.lock().unwrap().iter().any(|id| id == job_id) {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

/// The exact-bytes record a delivery should keep: only a path the display
/// string cannot carry needs one; a UTF-8 path clears any stale record.
fn exact_output_path_record(dest: &Path) -> Option<Vec<u8>> {
    dest.to_str()
        .is_none()
        .then(|| fsutil::path_to_record_bytes(dest))
}

/// Prefer the path yt-dlp reported when it exists; otherwise scan the work dir.
/// Needed because `--print after_move:filepath` can be garbled on Windows locales.
/// The reported path is returned unvetted by design: the completion path
/// applies `looks_unmerged` to it before this call, so a reported fragment is
/// already refused there. Only the fallback needs its own guard, and
/// `find_work_product` never returns fragment-shaped names (see its pass).
fn resolve_work_product(work: &Path, reported: &Path) -> Option<PathBuf> {
    if reported.is_file() {
        return Some(reported.to_path_buf());
    }
    fsutil::find_work_product(work)
}

/// True when a recorded path of the same kind (and, for audio, the same
/// container) already exists on disk. The paths arrive resolved through the
/// rows' exact-bytes records: a display string that melted non-UTF-8 bytes
/// names no file, and for a title-only template the record is the only
/// skip-existing signal (`local_output_exists` is gated off there).
fn recorded_output_exists(recorded_paths: &[PathBuf], audio_format: Option<&str>) -> bool {
    recorded_paths.iter().any(|p| {
        let kind_matches = match audio_format {
            Some(fmt) => p
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| e.eq_ignore_ascii_case(fmt))
                .unwrap_or(false),
            None => !naming::path_is_audio_output(p),
        };
        kind_matches && p.is_file()
    })
}

/// True when the predicted output name already exists on disk for this media kind.
/// One prediction for both the enqueue dedup and check_conflict — same template,
/// title, uploader and page inputs, so the pre-check and the enqueue check can
/// never disagree with each other (the predicted name may still differ from
/// yt-dlp's final name, e.g. after title sanitization).
///
/// Only an identity-bearing template can attribute the predicted path to this
/// video: a title-only template predicts one path for every same-title video,
/// so an existing file there belongs to someone else and proves nothing.
fn local_output_exists(
    save_dir: &Path,
    template: &str,
    title: &str,
    video_id: &str,
    uploader: &str,
    page_index: u32,
    audio_format: Option<&str>,
) -> bool {
    if !naming::template_has_video_identity(template) {
        return false;
    }
    for ext in naming::conflict_exts(audio_format) {
        let relative =
            naming::preview_filename(template, title, video_id, uploader, ext, page_index);
        if save_dir.join(&relative).is_file() {
            return true;
        }
    }
    false
}

/// `rel` with ` (n)` inserted before its extension (or appended when there is
/// none), matching [`naming::with_copy_suffix`]'s save-as-copy names.
fn copy_numbered_rel(rel: &Path, n: u32) -> PathBuf {
    let Some(name) = rel.file_name() else {
        return rel.to_path_buf();
    };
    let mut numbered = std::ffi::OsString::new();
    match (rel.file_stem(), rel.extension()) {
        (Some(stem), Some(ext)) => {
            numbered.push(stem);
            numbered.push(format!(" ({n})"));
            numbered.push(".");
            numbered.push(ext);
        }
        _ => {
            numbered.push(name);
            numbered.push(format!(" ({n})"));
        }
    }
    match rel.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join(numbered),
        _ => PathBuf::from(numbered),
    }
}

/// Rename a work-dir offline-package file onto the product's final stem (the
/// relocation's `" (n)"` copy suffix lands there).
fn rename_with_stem(file: &str, old_stem: &str, new_stem: &str) -> String {
    if old_stem.is_empty() || old_stem == new_stem {
        return file.to_string();
    }
    match file.strip_prefix(old_stem) {
        Some(rest) => format!("{new_stem}{rest}"),
        None => file.to_string(),
    }
}

/// Rewrite references inside renamed sidecars: the NFO's `<thumb>` names the
/// cover file and the ASS header names the video stem — both were written
/// before the copy suffix was known. Best effort: a failed rewrite is logged
/// and leaves the artifact as moved.
fn rewrite_renamed_sidecars(
    package: &OfflinePackage,
    target_dir: &Path,
    old_stem: &str,
    new_stem: &str,
    renames: &[(String, String)],
) {
    for artifact in &package.artifacts {
        if artifact.status != PackageArtifactStatus::Done {
            continue;
        }
        for file in &artifact.files {
            let path = target_dir.join(file);
            match artifact.kind {
                PackageArtifactKind::Nfo => {
                    let Ok(text) = std::fs::read_to_string(&path) else {
                        continue;
                    };
                    let mut rewritten = text.clone();
                    for (old, new) in renames {
                        rewritten = rewritten.replace(old.as_str(), new.as_str());
                    }
                    if rewritten != text
                        && let Err(e) = std::fs::write(&path, rewritten)
                    {
                        tracing::warn!(target: "core", "download: NFO 改名重写失败 {file}: {e}");
                    }
                }
                PackageArtifactKind::Danmaku => {
                    let Ok(text) = std::fs::read_to_string(&path) else {
                        continue;
                    };
                    let from = format!("Title: {old_stem}");
                    if text.contains(&from) {
                        let rewritten = text.replace(&from, &format!("Title: {new_stem}"));
                        if let Err(e) = std::fs::write(&path, rewritten) {
                            tracing::warn!(
                                target: "core",
                                "download: 弹幕 ASS 标题重写失败 {file}: {e}"
                            );
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

/// The Bilibili cookie header for the offline package's API calls; `None`
/// when no usable session exists (subtitles are then skipped).
fn usable_cookie_header(auth: &AuthManager) -> Option<String> {
    let cookies = auth.usable_cookies().ok().flatten()?;
    let header = crate::cookies::cookie_header_for_bilibili(&cookies);
    (!header.is_empty()).then_some(header)
}

/// Delete one offline-package file beside the video a row delivered: only a
/// bare file name is accepted (the manifest never carries directories) and a
/// missing file is fine. A real removal failure aborts the delete — the row
/// stays so a retry can finish the cleanup.
fn remove_package_file(video: &Path, file: &str) -> AppResult<()> {
    if !is_bare_file_name(file) {
        tracing::warn!(target: "core", "download: 忽略离线包清单中的非法文件名 {file}");
        return Ok(());
    }
    let Some(parent) = video.parent() else {
        return Ok(());
    };
    let path = parent.join(file);
    match fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(AppError::Message(format!(
            "删除离线包文件失败: {e}（{}，文件可能被占用，请关闭后重试）",
            path.display()
        ))),
    }
}

/// Whether `file` is a single normal path component (no separators, no `..`).
pub(crate) fn is_bare_file_name(file: &str) -> bool {
    let mut components = Path::new(file).components();
    matches!(components.next(), Some(std::path::Component::Normal(_)))
        && components.next().is_none()
}

pub fn cleanup_orphan_work_dirs(work_root: &Path, keep_job_ids: &[String]) -> usize {
    let Ok(entries) = std::fs::read_dir(work_root) else {
        return 0;
    };
    let mut removed = 0;
    for ent in entries.flatten() {
        let name = ent.file_name().to_string_lossy().into_owned();
        if ent.path().is_dir() && !keep_job_ids.iter().any(|id| id == &name) {
            let _ = std::fs::remove_dir_all(ent.path());
            removed += 1;
        }
    }
    removed
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use tokio::time::{Duration, Instant, sleep};

    struct MockDownloader {
        progress: f64,
        succeed: bool,
        delay_ms: u64,
        cancelled: Arc<Mutex<HashMap<String, bool>>>,
        reported_progress: Arc<Mutex<Option<f64>>>,
        /// When set, emitted instead of a percent-only update.
        rich_progress: Option<ProgressUpdate>,
        /// Isolated scratch dir for mock output files (not the OS shared temp root).
        scratch: tempfile::TempDir,
        /// Fired back-to-back with no await in between, then the run parks:
        /// the throttle is exercised with the interval arm out of play.
        progress_script: Option<Vec<f64>>,
    }

    impl MockDownloader {
        fn new_scratch() -> tempfile::TempDir {
            tempfile::tempdir().expect("mock scratch dir")
        }

        fn success(progress: f64) -> Self {
            Self {
                progress,
                succeed: true,
                delay_ms: 0,
                cancelled: Arc::new(Mutex::new(HashMap::new())),
                reported_progress: Arc::new(Mutex::new(None)),
                rich_progress: None,
                progress_script: None,
                scratch: Self::new_scratch(),
            }
        }

        fn success_with_update(update: ProgressUpdate) -> Self {
            Self {
                progress: update.percent,
                succeed: true,
                delay_ms: 0,
                cancelled: Arc::new(Mutex::new(HashMap::new())),
                reported_progress: Arc::new(Mutex::new(None)),
                rich_progress: Some(update),
                progress_script: None,
                scratch: Self::new_scratch(),
            }
        }

        fn failure() -> Self {
            Self {
                progress: 0.0,
                succeed: false,
                delay_ms: 0,
                cancelled: Arc::new(Mutex::new(HashMap::new())),
                reported_progress: Arc::new(Mutex::new(None)),
                rich_progress: None,
                progress_script: None,
                scratch: Self::new_scratch(),
            }
        }

        /// Fires each percent back-to-back (no await between ticks, so the
        /// 500 ms interval arm of the progress gate can never fire) and then
        /// parks forever: only the delta arm decides which ticks persist.
        fn progress_burst(script: &[f64]) -> Self {
            Self {
                progress: 0.0,
                succeed: true,
                delay_ms: 0,
                cancelled: Arc::new(Mutex::new(HashMap::new())),
                reported_progress: Arc::new(Mutex::new(None)),
                rich_progress: None,
                progress_script: Some(script.to_vec()),
                scratch: Self::new_scratch(),
            }
        }

        fn slow_success(delay_ms: u64) -> Self {
            Self {
                progress: 0.5,
                succeed: true,
                delay_ms,
                cancelled: Arc::new(Mutex::new(HashMap::new())),
                reported_progress: Arc::new(Mutex::new(None)),
                rich_progress: None,
                progress_script: None,
                scratch: Self::new_scratch(),
            }
        }

        fn mark_cancelled(&self, id: &str) {
            if let Ok(mut map) = self.cancelled.lock() {
                map.insert(id.to_string(), true);
            }
        }
    }

    #[async_trait]
    impl Downloader for MockDownloader {
        async fn run(
            &self,
            job: &DownloadJob,
            _token: u64,
            on_progress: Box<dyn Fn(ProgressUpdate) + Send>,
        ) -> Result<PathBuf, String> {
            if let Some(script) = &self.progress_script {
                for pct in script {
                    on_progress(ProgressUpdate {
                        percent: *pct,
                        ..Default::default()
                    });
                }
                std::future::pending::<()>().await;
            }
            if self.delay_ms > 0 {
                for _ in 0..self.delay_ms / 10 {
                    if self
                        .cancelled
                        .lock()
                        .ok()
                        .and_then(|m| m.get(&job.id).copied())
                        .unwrap_or(false)
                    {
                        return Err("用户取消下载".into());
                    }
                    sleep(Duration::from_millis(10)).await;
                }
            }

            if self.progress > 0.0 || self.rich_progress.is_some() {
                let update = self.rich_progress.clone().unwrap_or(ProgressUpdate {
                    percent: self.progress,
                    ..Default::default()
                });
                let percent = update.percent;
                on_progress(update);
                if let Ok(mut slot) = self.reported_progress.lock() {
                    *slot = Some(percent);
                }
            }

            if !self.succeed {
                return Err("mock download failed".into());
            }

            let path = self.scratch.path().join(format!("{}.mp4", job.id));
            std::fs::write(&path, b"mock").map_err(|e| e.to_string())?;
            Ok(path)
        }
    }

    struct WorkDirMockDownloader {
        work_root: PathBuf,
        /// When set, return this path instead of the real work-dir file (simulates garbled yt-dlp print).
        reported_path: Option<PathBuf>,
    }

    #[async_trait]
    impl Downloader for WorkDirMockDownloader {
        async fn run(
            &self,
            job: &DownloadJob,
            _token: u64,
            _on_progress: Box<dyn Fn(ProgressUpdate) + Send>,
        ) -> Result<PathBuf, String> {
            let work = fsutil::work_dir_for(&self.work_root, &job.id);
            std::fs::create_dir_all(&work).map_err(|e| e.to_string())?;
            let path = work.join("demo.mp4");
            std::fs::write(&path, b"video").map_err(|e| e.to_string())?;
            Ok(self.reported_path.clone().unwrap_or(path))
        }
    }

    /// Mimics yt-dlp's output path: expands the job template inside its work
    /// dir so relocation sees the real relative product path.
    struct WorkTemplateDownloader {
        work_root: PathBuf,
    }

    #[async_trait]
    impl Downloader for WorkTemplateDownloader {
        async fn run(
            &self,
            job: &DownloadJob,
            _token: u64,
            _on_progress: Box<dyn Fn(ProgressUpdate) + Send>,
        ) -> Result<PathBuf, String> {
            let work = fsutil::work_dir_for(&self.work_root, &job.id);
            std::fs::create_dir_all(&work).map_err(|e| e.to_string())?;
            let rel = naming::preview_filename(
                &job.output_template,
                &job.title,
                &job.video_id,
                &job.uploader,
                "mp4",
                job.page_index,
            );
            let path = work.join(rel);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            std::fs::write(&path, b"new video").map_err(|e| e.to_string())?;
            Ok(path)
        }
    }

    /// Writes a product whose file name UTF-8 cannot represent, the shape a
    /// title can produce on a filesystem that accepts raw bytes. Linux only:
    /// APFS rejects such names at creation (EILSEQ), so the case cannot exist
    /// on macOS, and Windows paths cannot carry them through the API.
    #[cfg(target_os = "linux")]
    struct NonUtf8NameMockDownloader {
        work_root: PathBuf,
    }

    #[cfg(target_os = "linux")]
    #[async_trait]
    impl Downloader for NonUtf8NameMockDownloader {
        async fn run(
            &self,
            job: &DownloadJob,
            _token: u64,
            _on_progress: Box<dyn Fn(ProgressUpdate) + Send>,
        ) -> Result<PathBuf, String> {
            use std::os::unix::ffi::OsStrExt;
            let work = fsutil::work_dir_for(&self.work_root, &job.id);
            std::fs::create_dir_all(&work).map_err(|e| e.to_string())?;
            let path = work.join(std::ffi::OsStr::from_bytes(b"bad-\xff-name.mp4"));
            std::fs::write(&path, b"video").map_err(|e| e.to_string())?;
            Ok(path)
        }
    }

    /// The display string a delivered row carries is the only form the
    /// webview can handle; resolving it back must land on the exact recorded
    /// bytes, not on the melted string.
    #[cfg(unix)]
    #[test]
    fn recorded_exact_path_resolves_the_display_string_to_the_recorded_bytes() {
        use std::os::unix::ffi::OsStrExt;
        let dir = tempfile::tempdir().unwrap();
        let work = dir.path().join("work");
        std::fs::create_dir_all(&work).unwrap();
        let raw = b"/save/bad-\xff-name.mp4";
        let display = String::from_utf8_lossy(raw).into_owned();
        {
            let db = Db::open_with_outcome(&dir.path().join("jobs.db"))
                .unwrap()
                .0;
            let mut job = sample_job("exact-glue");
            job.output_path = Some(display.clone());
            db.insert_job(&job).unwrap();
            db.set_output_path_exact("exact-glue", Some(raw)).unwrap();
        }
        let (manager, _rx) = test_manager(
            dir.path(),
            &work,
            Arc::new(MockDownloader::failure()) as Arc<dyn Downloader>,
        );
        assert_eq!(
            manager.recorded_exact_path(&display).unwrap(),
            Some(PathBuf::from(std::ffi::OsStr::from_bytes(raw)))
        );
        assert_eq!(manager.recorded_exact_path("/save/clip.mp4").unwrap(), None);
    }

    /// Two non-UTF-8 names can melt to one display string. A lookup by that
    /// string must then refuse instead of resolving to whichever row SQLite
    /// happened to return first — open_path would open another row's file.
    ///
    /// Value: protects=the ambiguity refusal in exact_output_path_for;
    /// fails_when=the lookup takes the first matching row (LIMIT 1); why_new=no
    /// test ever had two recorded rows sharing a display; seam=none
    #[cfg(unix)]
    #[test]
    fn recorded_exact_path_refuses_a_display_two_rows_melt_to() {
        let dir = tempfile::tempdir().unwrap();
        let work = dir.path().join("work");
        std::fs::create_dir_all(&work).unwrap();
        let display = String::from_utf8_lossy(b"/save/bad-\xff-name.mp4").into_owned();
        {
            let db = Db::open_with_outcome(&dir.path().join("jobs.db"))
                .unwrap()
                .0;
            for (id, raw) in [
                ("melt-a", b"/save/bad-\xfe-name.mp4".as_slice()),
                ("melt-b", b"/save/bad-\xff-name.mp4".as_slice()),
            ] {
                let mut job = sample_job(id);
                job.output_path = Some(display.clone());
                db.insert_job(&job).unwrap();
                db.set_output_path_exact(id, Some(raw)).unwrap();
            }
        }
        let (manager, _rx) = test_manager(
            dir.path(),
            &work,
            Arc::new(MockDownloader::failure()) as Arc<dyn Downloader>,
        );
        let err = manager
            .recorded_exact_path(&display)
            .expect_err("two rows melt to this display");
        assert!(
            err.to_string().contains("无法确定"),
            "the refusal must say why: {err}"
        );
    }

    /// Only a path the display string cannot carry gets an exact record, and
    /// the record must be the raw OS bytes.
    #[cfg(unix)]
    #[test]
    fn only_a_melted_path_gets_an_exact_record() {
        use std::os::unix::ffi::OsStrExt;
        let dest = PathBuf::from("/save").join(std::ffi::OsStr::from_bytes(b"bad-\xff-name.mp4"));
        assert!(dest.to_str().is_none());
        assert_eq!(
            exact_output_path_record(&dest),
            Some(fsutil::path_to_record_bytes(&dest))
        );
        assert_eq!(exact_output_path_record(Path::new("/save/clip.mp4")), None);
    }

    /// A delivery whose file name UTF-8 cannot carry must record the exact
    /// bytes: the stored display path melts the name to U+FFFD, and the
    /// record is what lets "open" reach the real file. Linux only: APFS
    /// rejects such names at creation, so the reachable case is pinned where
    /// it can exist.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn delivery_records_the_exact_path_of_a_non_utf8_name() {
        use std::os::unix::ffi::OsStrExt;
        let dir = tempfile::tempdir().unwrap();
        let work = dir.path().join("work");
        std::fs::create_dir_all(&work).unwrap();
        let (manager, _rx) = test_manager(
            dir.path(),
            &work,
            Arc::new(NonUtf8NameMockDownloader {
                work_root: work.clone(),
            }) as Arc<dyn Downloader>,
        );
        let job = manager.enqueue(sample_job("job-non-utf8"), false).unwrap();
        wait_for_status(&manager, &job.id, JobStatus::Done).await;

        let raw_name = b"bad-\xff-name.mp4";
        let expected = dir.path().join(std::ffi::OsStr::from_bytes(raw_name));
        let listed = manager.list().unwrap();
        let done = listed.iter().find(|j| j.id == job.id).unwrap();
        let display = done.output_path.as_deref().unwrap();
        let expected_display = expected.to_string_lossy().into_owned();
        assert_eq!(display, expected_display.as_str());

        let db = Db::open_with_outcome(&dir.path().join("jobs.db"))
            .unwrap()
            .0;
        let exact = db.exact_output_path_for(display).unwrap();
        assert_eq!(
            exact.map(|bytes| fsutil::path_from_record_bytes(&bytes)),
            Some(expected.clone())
        );
        assert!(
            expected.is_file(),
            "the delivered file must exist under its exact name"
        );
    }

    fn test_settings(dir: &Path) -> AppSettings {
        AppSettings {
            save_dir: dir.to_string_lossy().into(),
            skip_existing: true,
            // Tests assume one download at a time; keep this pinned so raising
            // the production default cannot change test premises.
            concurrency: 1,
            ..AppSettings::default()
        }
    }

    fn sample_job(id: &str) -> DownloadJob {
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

    fn test_manager(
        save_dir: &Path,
        work_root: &Path,
        downloader: Arc<dyn Downloader>,
    ) -> (
        DownloadManager,
        tokio::sync::mpsc::UnboundedReceiver<DownloadProgressEvent>,
    ) {
        let db = Db::open_with_outcome(&save_dir.join("jobs.db")).unwrap().0;
        let (emitter, rx) = ChannelProgressEmitter::new();
        let manager = DownloadManager::new(
            db,
            test_settings(save_dir),
            downloader,
            Arc::new(emitter),
            Arc::new(ChildRegistry::new()),
            work_root.to_path_buf(),
        )
        .unwrap();
        (manager, rx)
    }

    /// The exit teardown must seal the registry before sweeping it: a runner
    /// that spawns and registers in the window between the sweep's snapshot
    /// and process end would leave a live yt-dlp behind.
    ///
    /// Value: protects=kill_all_children's seal call; fails_when=the registry
    /// is not sealed first, so a registration landing after the snapshot stays
    /// in the map and survives the exit; why_new=the post-0.4.2 review found
    /// the spawn→register window; seam=none
    #[tokio::test]
    async fn shutdown_seals_the_child_registry_before_the_sweep() {
        let dir = tempfile::tempdir().unwrap();
        let work = dir.path().join("work");
        std::fs::create_dir_all(&work).unwrap();
        let (manager, _rx) = test_manager(
            dir.path(),
            &work,
            Arc::new(MockDownloader::failure()) as Arc<dyn Downloader>,
        );
        manager.shutdown_for_exit();
        assert!(
            manager.children.is_sealed(),
            "the registry must be sealed before the sweep takes its snapshot"
        );
    }

    /// A panic while some code held the registry lock leaves it poisoned, and
    /// the exit sweep must still reap the children the lock guards: bailing
    /// on the poison skips every registered download process, which then
    /// outlives the app. Both the snapshot and the per-child removal have to
    /// recover the poisoned guard.
    ///
    /// Value: protects=kill_all_children's poisoned-lock paths; fails_when=
    /// either Err arm bails, which leaves the registered child in the map;
    /// why_new=the 0.4.3 review found the early return; seam=none
    #[cfg(unix)]
    #[tokio::test]
    async fn kill_all_children_sweeps_a_poisoned_registry() {
        let dir = tempfile::tempdir().unwrap();
        let work = dir.path().join("work");
        std::fs::create_dir_all(&work).unwrap();
        let (manager, _rx) = test_manager(
            dir.path(),
            &work,
            Arc::new(MockDownloader::failure()) as Arc<dyn Downloader>,
        );
        // Poison the registry exactly as a panicking holder would.
        let children = Arc::clone(&manager.children);
        std::thread::spawn(move || {
            let _guard = children.lock().unwrap();
            panic!("poison the registry");
        })
        .join()
        .unwrap_err();
        // Seed one live registration through the poisoned guard.
        let mut cmd = tokio::process::Command::new("sleep");
        cmd.arg("30");
        cmd.process_group(0);
        cmd.kill_on_drop(true);
        let child = cmd.spawn().unwrap();
        {
            let mut guard = match manager.children.lock() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            guard.insert(
                "job-poison".into(),
                crate::ytdlp::RegisteredChild { token: 7, child },
            );
        }

        manager.kill_all_children();

        let remaining = match manager.children.lock() {
            Ok(guard) => guard.len(),
            Err(poisoned) => poisoned.into_inner().len(),
        };
        assert_eq!(
            remaining, 0,
            "the exit sweep must drain even a poisoned registry"
        );
    }

    async fn wait_for_status(manager: &DownloadManager, id: &str, status: JobStatus) {
        // A wall-clock ceiling, not a poll count: slow CI runners (the
        // 2-second family this loop used to budget) turned scheduling skew
        // into red builds. A hung runner still fails, with the same message,
        // but only after a duration no legitimate transition approaches.
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let jobs = manager.list().unwrap();
            if let Some(job) = jobs.iter().find(|j| j.id == id)
                && job.status == status
            {
                return;
            }
            if Instant::now() >= deadline {
                panic!("timed out waiting for status {status:?}");
            }
            sleep(Duration::from_millis(20)).await;
        }
    }

    /// Retry-until for a semaphore permit count, same shape as
    /// `wait_for_status`. A runner's row can read Done a few instructions
    /// before its permit is returned, so a one-shot `available_permits` read
    /// right after a Done wait can catch the pre-return count; poll instead.
    /// The trailing assert doubles as the timeout failure, so the caller's
    /// regression message is what surfaces when the count never settles.
    async fn wait_for_available_permits(manager: &DownloadManager, expected: usize, msg: &str) {
        // Same wall-clock ceiling as wait_for_status, for the same reason.
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            if manager.semaphore.available_permits() == expected {
                break;
            }
            if Instant::now() >= deadline {
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(manager.semaphore.available_permits(), expected, "{msg}");
    }

    #[test]
    fn cleanup_orphan_work_dirs_removes_orphans_keeps_active() {
        let dir = tempfile::tempdir().unwrap();
        let work_root = dir.path().join("download-work");
        std::fs::create_dir_all(&work_root).unwrap();
        std::fs::create_dir_all(work_root.join("orphan-a")).unwrap();
        std::fs::write(work_root.join("orphan-a").join("file.part"), b"x").unwrap();
        std::fs::create_dir_all(work_root.join("orphan-b")).unwrap();
        std::fs::create_dir_all(work_root.join("keep-job-1")).unwrap();
        std::fs::write(work_root.join("keep-job-1").join("file.part"), b"x").unwrap();
        std::fs::create_dir_all(work_root.join("keep-failed-1")).unwrap();
        std::fs::write(work_root.join("keep-failed-1").join("done.mp4"), b"x").unwrap();
        // A paused job's work dir holds the `.part` data a resume needs; the
        // startup keep-list must include Paused or the next launch deletes it.
        std::fs::create_dir_all(work_root.join("keep-paused-1")).unwrap();
        std::fs::write(
            work_root.join("keep-paused-1").join("file.f30064.mp4.part"),
            b"x",
        )
        .unwrap();

        cleanup_orphan_work_dirs(
            &work_root,
            &[
                "keep-job-1".into(),
                "keep-failed-1".into(),
                "keep-paused-1".into(),
            ],
        );

        assert!(!work_root.join("orphan-a").exists());
        assert!(!work_root.join("orphan-b").exists());
        assert!(work_root.join("keep-job-1").is_dir());
        assert!(work_root.join("keep-failed-1").is_dir());
        assert!(work_root.join("keep-paused-1").is_dir());
    }

    #[tokio::test]
    async fn moves_finished_file_from_work_to_save_dir() {
        let dir = tempfile::tempdir().unwrap();
        let work_root = dir.path().join("download-work");
        let save_dir = dir.path().join("videos");
        std::fs::create_dir_all(&save_dir).unwrap();

        let job_id = "job-move";
        let (manager, _rx) = test_manager(
            &save_dir,
            &work_root,
            Arc::new(WorkDirMockDownloader {
                work_root: work_root.clone(),
                reported_path: None,
            }),
        );
        let job = manager.enqueue(sample_job(job_id), false).unwrap();
        wait_for_status(&manager, &job.id, JobStatus::Done).await;

        assert!(save_dir.join("demo.mp4").is_file());
        assert!(!work_root.join(job_id).exists());
    }

    /// yt-dlp `--print after_move:filepath` can return a path that does not exist on disk
    /// (common on Windows when console encoding mangles non-ASCII filenames). Retry already
    /// recovers via `find_work_product`; first completion must do the same.
    #[tokio::test]
    async fn relocates_via_work_dir_when_reported_path_missing() {
        let dir = tempfile::tempdir().unwrap();
        let work_root = dir.path().join("download-work");
        let save_dir = dir.path().join("videos");
        std::fs::create_dir_all(&save_dir).unwrap();

        let job_id = "job-bad-report";
        let (manager, _rx) = test_manager(
            &save_dir,
            &work_root,
            Arc::new(WorkDirMockDownloader {
                work_root: work_root.clone(),
                reported_path: Some(dir.path().join("does-not-exist-garbled.mp4")),
            }),
        );
        let job = manager.enqueue(sample_job(job_id), false).unwrap();
        wait_for_status(&manager, &job.id, JobStatus::Done).await;

        assert!(save_dir.join("demo.mp4").is_file());
        assert!(!work_root.join(job_id).exists());
    }

    #[tokio::test]
    async fn enqueue_reports_progress_and_completes() {
        let dir = tempfile::tempdir().unwrap();
        let work_root = dir.path().join("work");
        let (manager, mut rx) = test_manager(
            dir.path(),
            &work_root,
            Arc::new(MockDownloader::slow_success(50)),
        );
        let job = manager.enqueue(sample_job("job-success"), false).unwrap();

        let mut saw_running = false;
        let mut saw_half = false;
        let mut done_event_stamp: Option<String> = None;
        let deadline = Instant::now() + Duration::from_secs(30);
        while Instant::now() < deadline {
            while let Ok(event) = rx.try_recv() {
                if event.id == job.id && event.status == JobStatus::Running {
                    saw_running = true;
                    if (event.progress - 0.5).abs() < f64::EPSILON {
                        saw_half = true;
                    }
                    assert!(
                        event.updated_at.is_none(),
                        "non-terminal events carry no write timestamp: {:?}",
                        event.updated_at
                    );
                }
                if event.id == job.id && event.status == JobStatus::Done {
                    done_event_stamp = event.updated_at.clone();
                }
            }
            let jobs = manager.list().unwrap();
            if done_event_stamp.is_some()
                && jobs
                    .iter()
                    .any(|j| j.id == job.id && j.status == JobStatus::Done)
            {
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }

        let done = manager
            .list()
            .unwrap()
            .into_iter()
            .find(|j| j.id == job.id)
            .unwrap();
        assert_eq!(
            done.status,
            JobStatus::Done,
            "job error: {:?} progress={}",
            done.error,
            done.progress
        );
        assert!((done.progress - 1.0).abs() < f64::EPSILON);
        assert!(done.output_path.is_some());
        assert!(saw_running || saw_half);
        assert!(
            done.updated_at.as_deref().is_some_and(|s| s.len() == 23),
            "the terminal row carries a millisecond updated_at: {:?}",
            done.updated_at
        );
        assert_eq!(
            done_event_stamp, done.updated_at,
            "the terminal progress event carries the persisted timestamp"
        );
    }

    #[tokio::test]
    async fn enqueue_emits_structured_progress_fields() {
        let dir = tempfile::tempdir().unwrap();
        let work_root = dir.path().join("work");
        let (manager, mut rx) = test_manager(
            dir.path(),
            &work_root,
            Arc::new(MockDownloader::success_with_update(ProgressUpdate {
                percent: 40.0,
                speed: Some(1_048_576.0),
                eta: Some(12),
                downloaded_bytes: Some(4_000_000),
                total_bytes: Some(10_000_000),
            })),
        );
        let job = manager
            .enqueue(sample_job("job-rich-progress"), false)
            .unwrap();

        let mut saw_structured = false;
        let deadline = Instant::now() + Duration::from_secs(30);
        while Instant::now() < deadline {
            while let Ok(event) = rx.try_recv() {
                if event.id == job.id
                    && event.status == JobStatus::Running
                    && (event.progress - 0.4).abs() < f64::EPSILON
                    && event.speed == Some(1_048_576.0)
                    && event.eta == Some(12)
                    && event.downloaded_bytes == Some(4_000_000)
                    && event.total_bytes == Some(10_000_000)
                {
                    saw_structured = true;
                }
            }
            if manager
                .list()
                .unwrap()
                .iter()
                .any(|j| j.id == job.id && j.status == JobStatus::Done)
            {
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }

        assert!(
            saw_structured,
            "expected DownloadProgressEvent with speed/eta/bytes"
        );
    }

    #[tokio::test]
    async fn enqueue_failure_marks_job_failed() {
        let dir = tempfile::tempdir().unwrap();
        let mut mock = MockDownloader::failure();
        mock.delay_ms = 50;
        let (manager, mut rx) = test_manager(dir.path(), &dir.path().join("work"), Arc::new(mock));
        let job = manager.enqueue(sample_job("job-fail"), false).unwrap();
        let mut failed_event_stamp: Option<String> = None;
        let deadline = Instant::now() + Duration::from_secs(30);
        while Instant::now() < deadline {
            while let Ok(event) = rx.try_recv() {
                if event.id == job.id && event.status == JobStatus::Failed {
                    failed_event_stamp = event.updated_at.clone();
                }
            }
            if failed_event_stamp.is_some()
                && manager
                    .list()
                    .unwrap()
                    .iter()
                    .any(|j| j.id == job.id && j.status == JobStatus::Failed)
            {
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
        wait_for_status(&manager, &job.id, JobStatus::Failed).await;

        let failed = manager
            .list()
            .unwrap()
            .into_iter()
            .find(|j| j.id == job.id)
            .unwrap();
        assert_eq!(failed.status, JobStatus::Failed);
        assert!(
            failed
                .error
                .as_deref()
                .unwrap()
                .contains("mock download failed")
        );
        assert!(
            failed.updated_at.as_deref().is_some_and(|s| s.len() == 23),
            "the failed row carries a millisecond updated_at: {:?}",
            failed.updated_at
        );
        assert_eq!(
            failed_event_stamp, failed.updated_at,
            "the failed terminal event carries the persisted timestamp"
        );
    }

    /// The Done write can miss (the test seam deletes the row first): the
    /// constructed Done row is still emitted, but without a timestamp — the
    /// run's start-time updated_at would otherwise pass as the completion
    /// time in the queue's recent-completed ranking until the debounced
    /// reload corrects it.
    #[tokio::test]
    async fn done_write_miss_emits_the_row_without_a_timestamp() {
        let dir = tempfile::tempdir().unwrap();
        let work_root = dir.path().join("work");
        let (manager, mut rx) = test_manager(
            dir.path(),
            &work_root,
            Arc::new(MockDownloader::slow_success(50)),
        );
        let _hook = terminal_write_hook::arm("job-done-miss");
        let job = manager.enqueue(sample_job("job-done-miss"), false).unwrap();

        let mut done_event: Option<DownloadProgressEvent> = None;
        let deadline = Instant::now() + Duration::from_secs(30);
        while Instant::now() < deadline {
            while let Ok(event) = rx.try_recv() {
                if event.id == job.id && event.status == JobStatus::Done {
                    done_event = Some(event);
                }
            }
            if done_event.is_some() {
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
        let event = done_event.expect("a Done event is still emitted when the row write misses");
        assert!(
            event.updated_at.is_none(),
            "an unpersisted Done row must not assert an updated_at: {:?}",
            event.updated_at
        );
        assert!((event.progress - 1.0).abs() < f64::EPSILON);
        assert!(event.output_path.is_some());
    }

    /// A panic inside the runner task must land the job in Failed instead of
    /// silently killing the task and freezing the row at Running — nothing
    /// joins the task, so without a catch at the poll boundary the row stays
    /// "downloading" until the next startup's reconcile (or a manual
    /// pause/cancel) unsticks it. The runner future is polled under
    /// catch_unwind so any panic (the stderr tail trim's char-boundary cut,
    /// for one) writes a Failed row like any downloader error.
    ///
    /// Two side contracts ride the same path and are pinned here next to the
    /// Failed row: the failed run's fragments survive — the panic says
    /// nothing about whether the partial files are usable, so try_fail_job
    /// (unlike a downloader error's try_fail_download) never drops the work
    /// dir — and the runner unregisters from `running_tasks`, so the next
    /// pause's immediate abort cannot chase a dead handle — the cost is the
    /// leak of a finished run's handle (aborting a finished task is a no-op),
    /// not a chase.
    ///
    /// Value: protects=the catch_unwind wrapper around the runner future plus
    /// the panic path's fragment-keep and task-unregister side contracts;
    /// fails_when=the wrapper or the panic-path Failed write is removed (the
    /// row stays Running and the test times out), the fragments are dropped
    /// with the Failed row, or the panicked runner is left registered;
    /// why_new=a panicking runner task vanished without a trace; seam=none
    #[tokio::test]
    async fn a_runner_panic_marks_the_job_failed() {
        struct PanicDownloader {
            work_root: PathBuf,
        }

        #[async_trait]
        impl Downloader for PanicDownloader {
            async fn run(
                &self,
                job: &DownloadJob,
                _token: u64,
                _on_progress: Box<dyn Fn(ProgressUpdate) + Send>,
            ) -> Result<PathBuf, String> {
                // A partial transfer on disk: the exact state the panic path
                // must leave untouched (fragment-keep pin below).
                let work = fsutil::work_dir_for(&self.work_root, &job.id);
                std::fs::create_dir_all(&work).map_err(|e| e.to_string())?;
                std::fs::write(work.join("demo.part"), b"partial").map_err(|e| e.to_string())?;
                panic!("simulated runner panic");
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let work_root = dir.path().join("work");
        let (manager, _rx) = test_manager(
            dir.path(),
            &work_root,
            Arc::new(PanicDownloader {
                work_root: work_root.clone(),
            }) as Arc<dyn Downloader>,
        );
        let job = manager.enqueue(sample_job("job-panic"), false).unwrap();
        wait_for_status(&manager, &job.id, JobStatus::Failed).await;

        let failed = manager
            .list()
            .unwrap()
            .into_iter()
            .find(|j| j.id == job.id)
            .unwrap();
        assert_eq!(
            failed.error.as_deref(),
            Some("下载任务异常中止（内部错误），请重试")
        );
        assert!(
            fsutil::work_dir_for(&work_root, &job.id)
                .join("demo.part")
                .is_file(),
            "the panic path must keep the failed run's fragments"
        );
        assert!(
            runner_unregistered_within(&manager, &job.id, PANIC_PATH_WAIT).await,
            "the panicked runner must unregister from running_tasks"
        );
    }

    /// The panic-path waits share the family ceiling. A wall-clock deadline,
    /// not a poll count: accumulated nominal sleeps stretch under scheduling
    /// skew, so a stalled runner could push the failure path past the budget
    /// the sibling waits advertise.
    const PANIC_PATH_WAIT: Duration = Duration::from_secs(30);

    /// Poll until the runner is no longer registered under `id`. The panic
    /// path unregisters after writing the row, so a test that has just
    /// observed the terminal status must still give the cleanup a bounded
    /// moment before it may conclude the handle leaked.
    async fn runner_unregistered_within(
        manager: &DownloadManager,
        id: &str,
        limit: Duration,
    ) -> bool {
        let deadline = Instant::now() + limit;
        while Instant::now() < deadline {
            if !manager.running_tasks.lock().unwrap().contains_key(id) {
                return true;
            }
            sleep(Duration::from_millis(20)).await;
        }
        false
    }

    /// `panic_payload_message` downcasts the payload catch_unwind hands back
    /// (a boxed `&'static str` or `String`) into the log-ready text the
    /// panic path's internal-error line appends. The wiring into the line
    /// itself is pinned end-to-end by
    /// `a_runner_panic_payload_reaches_the_error_log`; this test holds the
    /// helper's own shapes.
    ///
    /// Value: protects=the payload downcast (str/String/other) and the
    /// log-bound cleaning of the recovered text; fails_when=the downcast is
    /// dropped or the cleaning skipped (the recovered message or its
    /// escaping goes missing); why_new=the caught payload was discarded and
    /// the shapes it can arrive in (formatted panics, panic_any, embedded
    /// newlines) were never pinned; seam=none
    #[test]
    fn panic_payload_message_recovers_the_boxed_message() {
        // `panic!("literal")` boxes a `&'static str`; a formatted panic boxes
        // a `String` — both shapes must come back as the original message.
        let caught = std::panic::catch_unwind(|| panic!("simulated runner panic")).unwrap_err();
        assert_eq!(panic_payload_message(&*caught), "simulated runner panic");

        let caught =
            std::panic::catch_unwind(|| panic!("{}", String::from("formatted boom"))).unwrap_err();
        assert_eq!(panic_payload_message(&*caught), "formatted boom");

        // A non-string payload must still yield a log-ready placeholder.
        let caught = std::panic::catch_unwind(|| std::panic::panic_any(42_u8)).unwrap_err();
        assert_eq!(
            panic_payload_message(&*caught),
            "<non-string panic payload>"
        );

        // Log-bound text is newline-escaped like every other call site's.
        let caught = std::panic::catch_unwind(|| panic!("line1\nline2")).unwrap_err();
        assert_eq!(panic_payload_message(&*caught), "line1\\nline2");
    }

    /// The recovered payload must actually reach the internal-error line: the
    /// core line naming the job carried only "崩溃 {job_id}", and the panic
    /// hook's global line carries no job id, so the payload text on this line
    /// is the one artifact tying a panic's message to its run.
    ///
    /// Value: protects=the panic path's internal-error line wiring (the
    /// captured payload interpolated into the log record); fails_when=the
    /// line drops `{panic_message}` — the buffer then holds 崩溃 for the job
    /// with no panic text; why_new=only the downcast helper was covered, so
    /// dropping the payload from the format string stayed green;
    /// seam=the global log-capture helper (the line is emitted on Tauri's
    /// runtime thread, out of thread-local capture's reach)
    #[test]
    fn a_runner_panic_payload_reaches_the_error_log() {
        struct PanicDownloader;

        #[async_trait]
        impl Downloader for PanicDownloader {
            async fn run(
                &self,
                _job: &DownloadJob,
                _token: u64,
                _on_progress: Box<dyn Fn(ProgressUpdate) + Send>,
            ) -> Result<PathBuf, String> {
                panic!("simulated runner panic");
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let (manager, _rx) = test_manager(
            dir.path(),
            &dir.path().join("work"),
            Arc::new(PanicDownloader) as Arc<dyn Downloader>,
        );
        // Sync test driving the async wait on a throwaway runtime, so the
        // capture helper can wrap the whole run-to-terminal span.
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let text = crate::test_tracing::capture_global(|| {
            rt.block_on(async {
                let job = manager
                    .enqueue(sample_job("job-log-panic-payload"), false)
                    .unwrap();
                wait_for_status(&manager, &job.id, JobStatus::Failed).await;
            });
        });
        assert!(
            text.lines().any(|l| l.starts_with("ERROR")
                && l.contains("runner 崩溃，标记失败")
                && l.contains("job-log-panic-payload")
                && l.contains("simulated runner panic")),
            "the internal-error line must carry the panic payload:\n{text}"
        );
    }

    /// Poll `kill(pid, 0)` until the process is gone. A killed child lingers
    /// as a zombie until a reaper collects it, so death is observed by reap,
    /// not by the signal, and the probe needs a bounded wait.
    #[cfg(unix)]
    async fn process_dead_within(pid: u32, limit: Duration) -> bool {
        let deadline = Instant::now() + limit;
        while Instant::now() < deadline {
            if unsafe { libc::kill(pid as i32, 0) } != 0 {
                return true;
            }
            sleep(Duration::from_millis(30)).await;
        }
        false
    }

    /// A runner panic must kill the yt-dlp process tree the run registered,
    /// not just fix up the row. The `children` registry — not the runner
    /// future — owns the `Child`, so dropping the panicked future never
    /// touches it: the row goes Failed while the process tree keeps writing
    /// the work dir, and a retry then spawns a second writer into the same
    /// `.part`. The panic path has to kill the run's own registration through
    /// the process-group kill (a PyInstaller second stage / ffmpeg goes with
    /// it) before that cascade can start.
    ///
    /// Value: protects=the registered-child kill in spawn_runner's panic
    /// path; fails_when=the kill is removed (the `sleep` stand-in outlives the
    /// Failed row and the death poll times out); why_new=the panic path
    /// handled the row and task handle but never the process registry;
    /// seam=none
    #[cfg(unix)]
    #[tokio::test]
    async fn a_runner_panic_kills_the_registered_child() {
        struct OrphanPanicDownloader {
            children: DownloadChildren,
            pid: Arc<Mutex<Option<u32>>>,
        }

        #[async_trait]
        impl Downloader for OrphanPanicDownloader {
            async fn run(
                &self,
                job: &DownloadJob,
                token: u64,
                _on_progress: Box<dyn Fn(ProgressUpdate) + Send>,
            ) -> Result<PathBuf, String> {
                // A real process registered the way production registers
                // yt-dlp: own process group (so the tree kill has a group to
                // signal) and kill_on_drop as the drop-time backstop.
                let mut cmd = tokio::process::Command::new("sleep");
                cmd.arg("30");
                cmd.process_group(0);
                cmd.kill_on_drop(true);
                let child = cmd.spawn().map_err(|e| e.to_string())?;
                if let Ok(mut slot) = self.pid.lock() {
                    *slot = child.id();
                }
                crate::ytdlp::register_child(&self.children, &job.id, token, child)
                    .map_err(|e| e.to_string())?;
                panic!("simulated runner panic");
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let children: DownloadChildren = Arc::new(ChildRegistry::new());
        let pid = Arc::new(Mutex::new(None));
        let downloader = Arc::new(OrphanPanicDownloader {
            children: Arc::clone(&children),
            pid: Arc::clone(&pid),
        }) as Arc<dyn Downloader>;
        let db = Db::open_with_outcome(&dir.path().join("jobs.db"))
            .unwrap()
            .0;
        let (emitter, _rx) = ChannelProgressEmitter::new();
        let manager = DownloadManager::new(
            db,
            test_settings(dir.path()),
            downloader,
            Arc::new(emitter),
            Arc::clone(&children),
            dir.path().join("work"),
        )
        .unwrap();

        let job = manager
            .enqueue(sample_job("job-panic-orphan"), false)
            .unwrap();
        wait_for_status(&manager, &job.id, JobStatus::Failed).await;

        let pid = pid
            .lock()
            .unwrap()
            .expect("the stand-in process was spawned");
        assert!(
            process_dead_within(pid, PANIC_PATH_WAIT).await,
            "the registered child survived the runner panic"
        );
        assert!(
            children.lock().unwrap().is_empty(),
            "the panic path must unregister the child it killed"
        );
    }

    /// The panic path's kill is token-guarded like every other registry
    /// touch: when the panicked run has already been superseded, the entry
    /// under its job id is the successor's live download and must survive the
    /// cleanup. An untokened kill here would tear down a healthy retried or
    /// resumed download — the same rule `take_child` already enforces.
    ///
    /// Value: protects=the token check on the panic path's registered-child
    /// kill; fails_when=the kill is untokened (kill_download-style: the
    /// successor stand-in dies and the liveness probe fails); why_new=the
    /// panic path is new and had no ownership test; seam=none
    #[cfg(unix)]
    #[tokio::test]
    async fn a_runner_panic_leaves_a_successors_child_running() {
        /// Registered under a token that is never the panicking run's: the
        /// registry shape of "a superseding run registered meanwhile".
        const SUCCESSOR_TOKEN: u64 = 77;

        struct SuccessorRegPanicDownloader {
            children: DownloadChildren,
            pid: Arc<Mutex<Option<u32>>>,
        }

        #[async_trait]
        impl Downloader for SuccessorRegPanicDownloader {
            async fn run(
                &self,
                job: &DownloadJob,
                _token: u64,
                _on_progress: Box<dyn Fn(ProgressUpdate) + Send>,
            ) -> Result<PathBuf, String> {
                let mut cmd = tokio::process::Command::new("sleep");
                cmd.arg("30");
                cmd.process_group(0);
                cmd.kill_on_drop(true);
                let child = cmd.spawn().map_err(|e| e.to_string())?;
                if let Ok(mut slot) = self.pid.lock() {
                    *slot = child.id();
                }
                self.children.lock().map_err(|e| e.to_string())?.insert(
                    job.id.clone(),
                    crate::ytdlp::RegisteredChild {
                        token: SUCCESSOR_TOKEN,
                        child,
                    },
                );
                panic!("simulated runner panic");
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let children: DownloadChildren = Arc::new(ChildRegistry::new());
        let pid = Arc::new(Mutex::new(None));
        let downloader = Arc::new(SuccessorRegPanicDownloader {
            children: Arc::clone(&children),
            pid: Arc::clone(&pid),
        }) as Arc<dyn Downloader>;
        let db = Db::open_with_outcome(&dir.path().join("jobs.db"))
            .unwrap()
            .0;
        let (emitter, _rx) = ChannelProgressEmitter::new();
        let manager = DownloadManager::new(
            db,
            test_settings(dir.path()),
            downloader,
            Arc::new(emitter),
            Arc::clone(&children),
            dir.path().join("work"),
        )
        .unwrap();

        let job = manager
            .enqueue(sample_job("job-panic-successor"), false)
            .unwrap();
        wait_for_status(&manager, &job.id, JobStatus::Failed).await;

        let pid = pid
            .lock()
            .unwrap()
            .expect("the stand-in process was spawned");
        sleep(Duration::from_millis(200)).await;
        assert!(
            unsafe { libc::kill(pid as i32, 0) } == 0,
            "the panic path killed a child its successor registered"
        );
        assert!(
            children.lock().unwrap().contains_key(&job.id),
            "the successor's registration must survive the panic cleanup"
        );
        assert_eq!(
            kill_download(&children, &job.id).await,
            ytdlp::KillOutcome::TreeKillLanded
        );
    }

    /// The panic kill runs in the stop-disposition branches too, not only the
    /// plain Failed one: a pause whose kill_download raced ahead of the
    /// runner's registration (the stop marker is visible before the child
    /// exists) leaves the run's own process alive under a Pause marker. The
    /// panic path must still kill it — that is the half of the cascade the
    /// None branch never sees. The runner must also unregister on this
    /// branch: unregister_task sits after the stop dispatch, so a paused-into-
    /// panic run leaves no dead handle behind either.
    ///
    /// Value: protects=the kill covering the stop-marker branch of the panic
    /// path, plus the unregister that covers that branch too; fails_when=the
    /// kill is moved into the plain Failed branch only (the stand-in survives
    /// and the death poll times out) or unregister only covers that branch
    /// (the handle stays registered and the unregistered poll times out);
    /// why_new=the Some(disposition) branch had no process-cleanup test;
    /// seam=none
    #[cfg(unix)]
    #[tokio::test]
    async fn a_runner_panic_kills_the_child_under_a_stop_marker() {
        struct StopMarkedPanicDownloader {
            children: DownloadChildren,
            stop_flags: StopFlags,
            pid: Arc<Mutex<Option<u32>>>,
        }

        #[async_trait]
        impl Downloader for StopMarkedPanicDownloader {
            async fn run(
                &self,
                job: &DownloadJob,
                token: u64,
                _on_progress: Box<dyn Fn(ProgressUpdate) + Send>,
            ) -> Result<PathBuf, String> {
                let mut cmd = tokio::process::Command::new("sleep");
                cmd.arg("30");
                cmd.process_group(0);
                cmd.kill_on_drop(true);
                let child = cmd.spawn().map_err(|e| e.to_string())?;
                if let Ok(mut slot) = self.pid.lock() {
                    *slot = child.id();
                }
                crate::ytdlp::register_child(&self.children, &job.id, token, child)
                    .map_err(|e| e.to_string())?;
                // The stop marker lands after the registration — the race a
                // pause's early kill_download cannot cover.
                self.stop_flags
                    .lock()
                    .map_err(|e| e.to_string())?
                    .insert(job.id.clone(), StopKind::Pause);
                panic!("simulated runner panic");
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let children: DownloadChildren = Arc::new(ChildRegistry::new());
        let stop_flags: StopFlags = Arc::new(Mutex::new(HashMap::new()));
        let pid = Arc::new(Mutex::new(None));
        let downloader = Arc::new(StopMarkedPanicDownloader {
            children: Arc::clone(&children),
            stop_flags: Arc::clone(&stop_flags),
            pid: Arc::clone(&pid),
        }) as Arc<dyn Downloader>;
        let db = Db::open_with_outcome(&dir.path().join("jobs.db"))
            .unwrap()
            .0;
        let (emitter, _rx) = ChannelProgressEmitter::new();
        let manager = DownloadManager::new_with_stop_flags(
            db,
            test_settings(dir.path()),
            downloader,
            Arc::new(emitter),
            Arc::clone(&children),
            dir.path().join("work"),
            Arc::clone(&stop_flags),
        )
        .unwrap();

        let job = manager
            .enqueue(sample_job("job-panic-marker"), false)
            .unwrap();
        // The stop branch writes no Failed row (a pause must not be painted as
        // a failure); the registered pid is the proof the downloader ran.
        let pid = {
            let mut seen = None;
            let deadline = Instant::now() + Duration::from_secs(30);
            while Instant::now() < deadline {
                seen = *pid.lock().unwrap();
                if seen.is_some() {
                    break;
                }
                sleep(Duration::from_millis(20)).await;
            }
            seen.expect("the stand-in process was spawned")
        };
        assert!(
            process_dead_within(pid, PANIC_PATH_WAIT).await,
            "the registered child survived the panic path under a stop marker"
        );
        assert!(
            !children.lock().unwrap().contains_key(&job.id),
            "the panic path must unregister the child it killed"
        );
        assert!(
            runner_unregistered_within(&manager, &job.id, PANIC_PATH_WAIT).await,
            "the panicked runner must unregister from running_tasks on the stop branch"
        );
    }

    #[tokio::test]
    async fn cancel_marks_job_with_cancel_message() {
        let dir = tempfile::tempdir().unwrap();
        let mock = Arc::new(MockDownloader::slow_success(500));
        let (manager, _rx) = test_manager(
            dir.path(),
            &dir.path().join("work"),
            Arc::clone(&mock) as Arc<dyn Downloader>,
        );
        let job = manager.enqueue(sample_job("job-cancel"), false).unwrap();

        sleep(Duration::from_millis(50)).await;
        mock.mark_cancelled(&job.id);
        let cancelled = manager.cancel(&job.id).await.unwrap();
        assert_eq!(cancelled.status, JobStatus::Failed);
        assert_eq!(cancelled.error.as_deref(), Some("用户取消下载"));
        assert!(
            cancelled
                .updated_at
                .as_deref()
                .is_some_and(|s| s.len() == 23),
            "cancel returns the refreshed terminal timestamp: {:?}",
            cancelled.updated_at
        );
        let persisted = manager
            .list()
            .unwrap()
            .into_iter()
            .find(|j| j.id == job.id)
            .unwrap();
        assert_eq!(
            cancelled.updated_at, persisted.updated_at,
            "the returned row carries the persisted terminal timestamp"
        );
    }

    /// A cancel arriving after the row already reached Failed is a no-op: it
    /// must not re-stamp updated_at or overwrite the error the other terminal
    /// write persisted (the runner's stop-path cancel can race the user's).
    #[tokio::test]
    async fn cancel_does_not_rewrite_an_already_failed_row() {
        let dir = tempfile::tempdir().unwrap();
        let mock = Arc::new(MockDownloader::slow_success(500));
        let (manager, _rx) = test_manager(
            dir.path(),
            &dir.path().join("work"),
            Arc::clone(&mock) as Arc<dyn Downloader>,
        );
        let job = manager
            .enqueue(sample_job("job-cancel-again"), false)
            .unwrap();
        sleep(Duration::from_millis(50)).await;
        mock.mark_cancelled(&job.id);
        let first = manager.cancel(&job.id).await.unwrap();
        let first_updated = first.updated_at.clone();
        assert!(first_updated.is_some());

        sleep(Duration::from_millis(5)).await;
        let again = manager.cancel(&job.id).await.unwrap();
        assert_eq!(again.status, JobStatus::Failed);
        assert_eq!(again.error.as_deref(), Some("用户取消下载"));
        assert_eq!(again.updated_at, first_updated);
        let persisted = manager
            .list()
            .unwrap()
            .into_iter()
            .find(|j| j.id == job.id)
            .unwrap();
        assert_eq!(persisted.updated_at, first_updated);
    }

    /// B18: a degraded kill — the child was already reaped, so only the
    /// direct-child fallback was possible — must not wipe the work dir
    /// while a grandchild may still be writing into it; the startup orphan
    /// sweep takes it instead.
    #[cfg(unix)]
    #[tokio::test]
    async fn cancel_keeps_the_work_dir_when_the_kill_degrades() {
        let dir = tempfile::tempdir().unwrap();
        let mock = Arc::new(MockDownloader::slow_success(500));
        let (manager, _rx) = test_manager(
            dir.path(),
            &dir.path().join("work"),
            Arc::clone(&mock) as Arc<dyn Downloader>,
        );
        let job = manager
            .enqueue(sample_job("job-degraded-kill"), false)
            .unwrap();
        sleep(Duration::from_millis(50)).await;

        let mut dead = tokio::process::Command::new("sleep")
            .arg("0")
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let _ = dead.wait().await.unwrap();
        manager.children.lock().unwrap().insert(
            job.id.clone(),
            ytdlp::RegisteredChild {
                token: 1,
                child: dead,
            },
        );

        let work = fsutil::work_dir_for(&dir.path().join("work"), &job.id);
        std::fs::create_dir_all(&work).unwrap();
        std::fs::write(work.join("demo.part"), b"partial").unwrap();

        let cancelled = manager.cancel(&job.id).await.unwrap();
        assert_eq!(cancelled.status, JobStatus::Failed);
        assert!(
            work.exists(),
            "a degraded kill must leave the work dir with the Failed row for retry or deletion"
        );
    }

    /// B18: a landed tree kill wipes the work dir immediately, as before.
    #[cfg(unix)]
    #[tokio::test]
    async fn cancel_wipes_the_work_dir_after_a_landed_tree_kill() {
        let dir = tempfile::tempdir().unwrap();
        let mock = Arc::new(MockDownloader::slow_success(500));
        let (manager, _rx) = test_manager(
            dir.path(),
            &dir.path().join("work"),
            Arc::clone(&mock) as Arc<dyn Downloader>,
        );
        let job = manager
            .enqueue(sample_job("job-landed-kill"), false)
            .unwrap();
        sleep(Duration::from_millis(50)).await;

        let live = tokio::process::Command::new("sleep")
            .arg("30")
            .process_group(0)
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        manager.children.lock().unwrap().insert(
            job.id.clone(),
            ytdlp::RegisteredChild {
                token: 1,
                child: live,
            },
        );

        let work = fsutil::work_dir_for(&dir.path().join("work"), &job.id);
        std::fs::create_dir_all(&work).unwrap();
        std::fs::write(work.join("demo.part"), b"partial").unwrap();

        let cancelled = manager.cancel(&job.id).await.unwrap();
        assert_eq!(cancelled.status, JobStatus::Failed);
        assert!(!work.exists(), "a landed tree kill wipes the work dir");
    }

    #[tokio::test]
    async fn cancel_all_marks_active_jobs_failed_and_skips_done() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("jobs.db");
        {
            let db = Db::open_with_outcome(&db_path).unwrap().0;
            let mut done = sample_job("done-keep");
            done.video_id = "BV-done".into();
            done.status = JobStatus::Done;
            done.progress = 1.0;
            done.output_path = Some(dir.path().join("kept.mp4").to_string_lossy().into());
            std::fs::write(dir.path().join("kept.mp4"), b"keep").unwrap();
            db.insert_job(&done).unwrap();
        }

        // A delay far beyond the test's lifetime: neither job may complete on
        // its own, so both are active whenever cancel_all runs (a 40 ms sleep
        // stretched by a starved Windows runner once let one finish first and
        // cancelled==1).
        let mock = Arc::new(MockDownloader::slow_success(60_000));
        let (manager, _rx) = test_manager(
            dir.path(),
            &dir.path().join("work"),
            Arc::clone(&mock) as Arc<dyn Downloader>,
        );
        let a = manager.enqueue(sample_job("job-a"), false).unwrap();
        let mut job_b = sample_job("job-b");
        job_b.video_id = "BV2xx".into();
        let b = manager.enqueue(job_b, false).unwrap();
        sleep(Duration::from_millis(40)).await;
        // No mark_cancelled before the call: the mock's cancelled flag makes
        // its run return Err, and a runner that wins that race fails its row
        // before cancel_all's snapshot — the row is then excluded from the
        // batch and cancelled==1. The abort cancel issues already ends the
        // mock's poll loop; the cancel message is asserted below.
        let result = manager.cancel_all().await.unwrap();
        assert_eq!(result.cancelled, 2);
        assert!(result.errors.is_empty());

        let jobs = manager.list().unwrap();
        let done = jobs.iter().find(|j| j.id == "done-keep").unwrap();
        assert_eq!(done.status, JobStatus::Done);
        assert_eq!(
            done.output_path.as_deref(),
            Some(dir.path().join("kept.mp4").to_string_lossy().as_ref())
        );
        assert!(dir.path().join("kept.mp4").is_file());

        for id in [&a.id, &b.id] {
            let job = jobs.iter().find(|j| j.id == *id).unwrap();
            assert_eq!(job.status, JobStatus::Failed);
            assert_eq!(job.error.as_deref(), Some("用户取消下载"));
        }
    }

    #[tokio::test]
    async fn cancel_all_with_no_active_returns_zero() {
        let dir = tempfile::tempdir().unwrap();
        let (manager, _rx) = test_manager(
            dir.path(),
            &dir.path().join("work"),
            Arc::new(MockDownloader::slow_success(50)) as Arc<dyn Downloader>,
        );
        let result = manager.cancel_all().await.unwrap();
        assert_eq!(result.cancelled, 0);
        assert!(result.errors.is_empty());
    }

    /// A9: the stop/delete surface must stay async end to end. Sync Tauri
    /// commands run on the main thread, where per-job `taskkill` plus a
    /// multi-GB work-dir wipe freezes the window; these are exactly the ops
    /// cancel/pause/resume/delete dispatch. Compile-time pin: the `.await`s
    /// below fail to build if any of them reverts to a blocking `fn`.
    #[tokio::test]
    async fn stop_and_delete_surface_stays_async() {
        let dir = tempfile::tempdir().unwrap();
        let (manager, _rx) = test_manager(
            dir.path(),
            &dir.path().join("work"),
            Arc::new(MockDownloader::success(0.0)) as Arc<dyn Downloader>,
        );
        let _ = manager.cancel("ghost").await;
        let _ = manager.pause("ghost").await;
        let _ = manager.resume("ghost").await;
        let _ = manager.delete("ghost", false).await;
        let _ = manager.cancel_all().await;
        let _ = manager.pause_all().await;
        let _ = manager.resume_all().await;
    }

    /// run_bulk's accounting contract: an op error is collected as "id: error"
    /// and never aborts the loop, and only genuine status transitions count.
    ///
    /// Value: protects=the Err arm and the counted() gate of the shared bulk
    /// helper (cancel_all/pause_all/resume_all all report through it);
    /// fails_when=the Err arm propagates (bad-1 aborts the run and ok-1 is
    /// never cancelled) or the counted gate is dropped (the Done row's no-op
    /// cancel inflates the count); why_new=bulk tests only cover happy paths;
    /// seam=none
    #[tokio::test]
    async fn run_bulk_collects_op_errors_and_counts_only_transitions() {
        let dir = tempfile::tempdir().unwrap();
        let (manager, _rx) = test_manager(
            dir.path(),
            &dir.path().join("work"),
            Arc::new(MockDownloader::slow_success(50)) as Arc<dyn Downloader>,
        );

        for (id, status) in [
            ("bad-1", JobStatus::Pending),
            ("ok-1", JobStatus::Pending),
            ("done-1", JobStatus::Done),
        ] {
            let mut job = sample_job(id);
            job.status = status;
            manager.db.lock().unwrap().insert_job(&job).unwrap();
        }

        let (count, errors) = manager
            .run_bulk(
                |j| matches!(j.status, JobStatus::Pending | JobStatus::Done),
                |m, id| {
                    Box::pin(async move {
                        if id == "bad-1" {
                            return Err(AppError::Message("boom".into()));
                        }
                        m.cancel(id).await
                    })
                },
                |s| *s == JobStatus::Failed,
            )
            .await
            .unwrap();

        assert_eq!(errors, vec!["bad-1: boom".to_string()]);
        assert_eq!(count, 1, "only ok-1's cancel is a real transition");
        let jobs = manager.list().unwrap();
        assert!(
            jobs.iter()
                .any(|j| j.id == "ok-1" && j.status == JobStatus::Failed),
            "the loop must continue past a failing op"
        );
        assert!(
            jobs.iter()
                .any(|j| j.id == "bad-1" && j.status == JobStatus::Pending),
            "the failing op must leave its row untouched"
        );
        assert!(
            jobs.iter()
                .any(|j| j.id == "done-1" && j.status == JobStatus::Done),
            "a no-op cancel on a Done row must not be counted nor mutate it"
        );
    }

    /// Clearing history prunes the stop markers of the rows it deletes, or
    /// each cancelled-then-cleared job would leak its flag until app exit.
    ///
    /// Value: protects=the stop_flags retain in clear_finished, and the paused
    /// row (plus its Pause marker) staying operable; fails_when=clear_finished
    /// drops the retain — "failed-1"'s Cancel marker stays in the map — or
    /// widens the delete predicate — the paused row disappears; why_new=pause
    /// markers are only removed by resume/retry, so history-clearing failed
    /// jobs was the untested leak path; seam=none
    #[test]
    fn clear_finished_keeps_files_paused_rows_and_prunes_cleared_flags() {
        let dir = tempfile::tempdir().unwrap();
        let file_path = dir.path().join("video.mp4");
        std::fs::write(&file_path, b"data").unwrap();

        {
            let db = Db::open_with_outcome(&dir.path().join("jobs.db"))
                .unwrap()
                .0;
            let mut pending = sample_job("pending-1");
            pending.status = JobStatus::Pending;
            db.insert_job(&pending).unwrap();

            let mut paused = sample_job("paused-1");
            paused.status = JobStatus::Paused;
            db.insert_job(&paused).unwrap();

            let mut done = sample_job("done-1");
            done.status = JobStatus::Done;
            done.progress = 1.0;
            done.output_path = Some(file_path.to_string_lossy().into());
            db.insert_job(&done).unwrap();

            let mut failed = sample_job("failed-1");
            failed.status = JobStatus::Failed;
            failed.error = Some("用户取消下载".into());
            db.insert_job(&failed).unwrap();
        }

        let (manager, _rx) = test_manager(
            dir.path(),
            &dir.path().join("work"),
            Arc::new(MockDownloader::slow_success(50)) as Arc<dyn Downloader>,
        );
        {
            let mut flags = manager.stop_flags.lock().unwrap();
            flags.insert("failed-1".into(), StopKind::Cancel);
            flags.insert("paused-1".into(), StopKind::Pause);
        }
        let result = manager.clear_finished().unwrap();
        assert_eq!(result.cleared, 2);
        assert!(file_path.is_file(), "local file must remain");

        let jobs = manager.list().unwrap();
        assert_eq!(jobs.len(), 2);
        assert!(jobs.iter().any(|j| j.id == "pending-1"));
        assert!(
            jobs.iter()
                .any(|j| j.id == "paused-1" && j.status == JobStatus::Paused),
            "a paused row must survive clearing history"
        );

        let flags = manager.stop_flags.lock().unwrap();
        assert!(
            !flags.contains_key("failed-1"),
            "the cleared row's stop marker must be pruned with it"
        );
        assert_eq!(
            flags.get("paused-1"),
            Some(&StopKind::Pause),
            "the surviving paused row's marker must stay (resume reads it)"
        );
    }

    type ProgressCallback = Box<dyn Fn(ProgressUpdate) + Send>;
    type ProgressSink = Arc<Mutex<Option<ProgressCallback>>>;

    /// Late yt-dlp progress must not flip a cancelled job back to Running.
    ///
    /// The progress callback is stashed outside the downloader future so we can
    /// invoke it after `cancel()` aborts the JoinHandle (abort alone must not
    /// make this test pass).
    #[tokio::test]
    async fn cancel_ignores_progress_after_cancel() {
        use tokio::sync::Notify;

        let dir = tempfile::tempdir().unwrap();
        let after_first = Arc::new(Notify::new());
        let progress_sink: ProgressSink = Arc::new(Mutex::new(None));

        struct LateProgressMock {
            after_first: Arc<Notify>,
            progress_sink: ProgressSink,
        }

        #[async_trait]
        impl Downloader for LateProgressMock {
            async fn run(
                &self,
                _job: &DownloadJob,
                _token: u64,
                on_progress: ProgressCallback,
            ) -> Result<PathBuf, String> {
                on_progress(ProgressUpdate {
                    percent: 10.0,
                    ..Default::default()
                });
                *self.progress_sink.lock().map_err(|e| e.to_string())? = Some(on_progress);
                self.after_first.notify_one();
                std::future::pending::<()>().await;
                Err("unreachable".into())
            }
        }

        let (manager, mut rx) = test_manager(
            dir.path(),
            &dir.path().join("work"),
            Arc::new(LateProgressMock {
                after_first: Arc::clone(&after_first),
                progress_sink: Arc::clone(&progress_sink),
            }),
        );
        let job = manager
            .enqueue(sample_job("job-cancel-progress"), false)
            .unwrap();

        after_first.notified().await;
        let cancelled = manager.cancel(&job.id).await.unwrap();
        assert_eq!(cancelled.status, JobStatus::Failed);

        let late = progress_sink
            .lock()
            .unwrap()
            .take()
            .expect("progress callback should be stashed before cancel");
        late(ProgressUpdate {
            percent: 90.0,
            ..Default::default()
        });
        sleep(Duration::from_millis(50)).await;

        let final_job = manager
            .list()
            .unwrap()
            .into_iter()
            .find(|j| j.id == job.id)
            .unwrap();
        assert_eq!(final_job.status, JobStatus::Failed);
        assert_eq!(final_job.error.as_deref(), Some("用户取消下载"));
        assert!(final_job.progress < 0.5);

        let mut saw_running_after_cancel = false;
        while let Ok(event) = rx.try_recv() {
            if event.id == job.id && event.status == JobStatus::Running && event.progress >= 0.9 {
                saw_running_after_cancel = true;
            }
        }
        assert!(
            !saw_running_after_cancel,
            "late progress must not emit Running after cancel"
        );
    }

    #[tokio::test]
    async fn dedupe_skips_when_local_file_exists() {
        let dir = tempfile::tempdir().unwrap();
        let file_path = dir.path().join("demo [BV1xx].mp4");
        std::fs::write(&file_path, b"x").unwrap();

        let db = Db::open_with_outcome(&dir.path().join("jobs.db"))
            .unwrap()
            .0;
        let mut done = sample_job("done-1");
        done.status = JobStatus::Done;
        done.progress = 1.0;
        done.output_path = Some(file_path.to_string_lossy().into());
        db.insert_job(&done).unwrap();

        let (manager, _rx) = test_manager(
            dir.path(),
            &dir.path().join("work"),
            Arc::new(MockDownloader::success(100.0)),
        );
        let err = manager
            .enqueue(sample_job("job-dedupe"), false)
            .unwrap_err();
        assert!(err.to_string().contains("已跳过"));
    }

    /// A title-only template (the fresh-install default) predicts one path for
    /// every video sharing a title. A different video id must not inherit a
    /// same-title file's existence, and enqueueing it must reserve the next
    /// copy suffix instead of colliding at relocation.
    #[tokio::test]
    async fn title_only_template_does_not_skip_a_different_video_with_the_same_title() {
        let dir = tempfile::tempdir().unwrap();
        let template = "%(title)s.%(ext)s";
        std::fs::write(dir.path().join("demo.mp4"), b"video A").unwrap();

        let (manager, _rx) = test_manager(
            dir.path(),
            &dir.path().join("work"),
            Arc::new(ParkForeverDownloader),
        );

        let conflict = manager
            .check_conflict("bilibili", "BV1B", &[1], "80", None, "demo", "", template)
            .unwrap();
        assert!(
            !conflict.file_exists,
            "a same-title file belongs to another video id, not this one"
        );
        assert!(!conflict.exists && !conflict.downloading);

        let mut job = sample_job("job-same-title");
        job.video_id = "BV1B".into();
        job.output_template = template.into();
        assert_eq!(
            manager.enqueue_classified(&mut job, false).unwrap(),
            EnqueueKind::Enqueued
        );
        assert_eq!(
            job.output_template, "%(title)s (1).%(ext)s",
            "enqueue must reserve the next copy suffix for a non-unique template"
        );
    }

    /// The video-id-keyed done record remains the authority for a title-only
    /// template: the same video still skips, while a different id sharing the
    /// title does not.
    #[tokio::test]
    async fn title_only_template_still_skips_the_same_video_recorded_as_done() {
        let dir = tempfile::tempdir().unwrap();
        let template = "%(title)s.%(ext)s";
        let file_path = dir.path().join("demo.mp4");
        std::fs::write(&file_path, b"video A").unwrap();
        let db = Db::open_with_outcome(&dir.path().join("jobs.db"))
            .unwrap()
            .0;
        let mut done = sample_job("done-title");
        done.video_id = "BV1A".into();
        done.status = JobStatus::Done;
        done.progress = 1.0;
        done.output_template = template.into();
        done.output_path = Some(file_path.to_string_lossy().into());
        db.insert_job(&done).unwrap();

        let (manager, _rx) = test_manager(
            dir.path(),
            &dir.path().join("work"),
            Arc::new(ParkForeverDownloader),
        );
        let conflict = manager
            .check_conflict("bilibili", "BV1A", &[1], "80", None, "demo", "", template)
            .unwrap();
        assert!(conflict.exists);
        assert!(
            conflict.file_exists,
            "the recorded done path still proves the same video exists"
        );

        let mut job = sample_job("job-title-dedupe");
        job.video_id = "BV1A".into();
        job.output_template = template.into();
        assert_eq!(
            manager.enqueue_classified(&mut job, false).unwrap(),
            EnqueueKind::AlreadyExists
        );
    }

    /// A title-only re-enqueue must still skip on a done row whose display
    /// path cannot name its file: a non-UTF-8 save dir or name melts to
    /// U+FFFD in `output_path`, and with the local-file check gated off for
    /// title-only templates the row is the only skip signal — so the lookup
    /// has to resolve the row's exact-bytes record. macOS cannot create
    /// non-UTF-8 names (EILSEQ), so the melt is pinned with a display that
    /// names no file and a record that names the real one; the Linux case
    /// below covers the real bytes end to end.
    ///
    /// Value: protects=find_done_output_paths resolving output_path_exact;
    /// fails_when=the lookup returns only the display string — the re-enqueue
    /// is admitted and the delivered file gets a numbered duplicate;
    /// why_new=the done-record test above only covers a display string that
    /// still names its file; seam=none
    #[tokio::test]
    async fn title_only_skip_existing_resolves_the_exact_record_of_a_melted_path() {
        let dir = tempfile::tempdir().unwrap();
        let template = "%(title)s.%(ext)s";
        let file_path = dir.path().join("demo.mp4");
        std::fs::write(&file_path, b"video A").unwrap();
        let db = Db::open_with_outcome(&dir.path().join("jobs.db"))
            .unwrap()
            .0;
        let mut done = sample_job("done-melted");
        done.video_id = "BV1A".into();
        done.status = JobStatus::Done;
        done.progress = 1.0;
        done.output_template = template.into();
        // The melt: the display string is not the file's name on disk.
        done.output_path = Some("/save/demo\u{FFFD}.mp4".into());
        db.insert_job(&done).unwrap();
        db.set_output_path_exact(
            "done-melted",
            Some(&fsutil::path_to_record_bytes(&file_path)),
        )
        .unwrap();
        assert!(!Path::new(done.output_path.as_deref().unwrap()).is_file());

        let (manager, _rx) = test_manager(
            dir.path(),
            &dir.path().join("work"),
            Arc::new(ParkForeverDownloader),
        );
        let conflict = manager
            .check_conflict("bilibili", "BV1A", &[1], "80", None, "demo", "", template)
            .unwrap();
        assert!(
            conflict.file_exists,
            "the exact record still proves the same video exists"
        );
        let mut job = sample_job("job-melted-dedupe");
        job.video_id = "BV1A".into();
        job.output_template = template.into();
        assert_eq!(
            manager.enqueue_classified(&mut job, false).unwrap(),
            EnqueueKind::AlreadyExists
        );
    }

    /// The real bytes: a non-UTF-8 save dir kept as the raw session override,
    /// the default title-only template, skip-existing on. Linux only (APFS
    /// rejects such names at creation).
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn title_only_skip_existing_keeps_working_in_a_non_utf8_save_dir() {
        use std::os::unix::ffi::OsStrExt;
        let dir = tempfile::tempdir().unwrap();
        let save_dir = dir
            .path()
            .join(std::ffi::OsStr::from_bytes(b"bad-\xff-dir"));
        std::fs::create_dir_all(&save_dir).unwrap();
        let template = "%(title)s.%(ext)s";
        let file_path = save_dir.join("demo.mp4");
        std::fs::write(&file_path, b"video A").unwrap();
        let display = file_path.to_string_lossy().into_owned();
        assert!(
            !Path::new(&display).is_file(),
            "premise: the melted display path names no file"
        );
        let db = Db::open_with_outcome(&dir.path().join("jobs.db"))
            .unwrap()
            .0;
        let mut done = sample_job("done-nonutf8");
        done.video_id = "BV1A".into();
        done.status = JobStatus::Done;
        done.progress = 1.0;
        done.output_template = template.into();
        done.output_path = Some(display);
        db.insert_job(&done).unwrap();
        db.set_output_path_exact(
            "done-nonutf8",
            Some(&fsutil::path_to_record_bytes(&file_path)),
        )
        .unwrap();

        let (manager, _rx) = test_manager(
            dir.path(),
            &dir.path().join("work"),
            Arc::new(ParkForeverDownloader),
        );
        manager
            .set_save_dir_override(Some(save_dir.clone()))
            .unwrap();
        let mut job = sample_job("job-nonutf8-dedupe");
        job.video_id = "BV1A".into();
        job.output_template = template.into();
        assert_eq!(
            manager.enqueue_classified(&mut job, false).unwrap(),
            EnqueueKind::AlreadyExists,
            "the melted display path names no file; the exact record must"
        );
    }

    /// Templates carrying `%(id)s` keep the filename-prediction check: the same
    /// video's file counts as existing, another id's does not.
    #[tokio::test]
    async fn id_template_still_distinguishes_videos_by_predicted_name() {
        let dir = tempfile::tempdir().unwrap();
        let template = "%(title)s [%(id)s].%(ext)s";
        std::fs::write(dir.path().join("demo [BV1A].mp4"), b"video A").unwrap();

        let (manager, _rx) = test_manager(
            dir.path(),
            &dir.path().join("work"),
            Arc::new(ParkForeverDownloader),
        );
        let same = manager
            .check_conflict("bilibili", "BV1A", &[1], "80", None, "demo", "", template)
            .unwrap();
        assert!(same.file_exists);
        let other = manager
            .check_conflict("bilibili", "BV1B", &[1], "80", None, "demo", "", template)
            .unwrap();
        assert!(!other.file_exists);

        let mut same_job = sample_job("job-id-same");
        same_job.video_id = "BV1A".into();
        same_job.output_template = template.into();
        assert_eq!(
            manager.enqueue_classified(&mut same_job, false).unwrap(),
            EnqueueKind::AlreadyExists
        );
        let mut other_job = sample_job("job-id-other");
        other_job.video_id = "BV1B".into();
        other_job.output_template = template.into();
        assert_eq!(
            manager.enqueue_classified(&mut other_job, false).unwrap(),
            EnqueueKind::Enqueued
        );
        assert_eq!(
            other_job.output_template, template,
            "an identity template keeps its pinned name"
        );
    }

    #[tokio::test]
    async fn title_only_download_of_same_title_different_video_lands_as_a_copy() {
        let dir = tempfile::tempdir().unwrap();
        let work_root = dir.path().join("work");
        let template = "%(title)s.%(ext)s";
        std::fs::write(dir.path().join("demo.mp4"), b"video A").unwrap();

        let (manager, _rx) = test_manager(
            dir.path(),
            &work_root,
            Arc::new(WorkTemplateDownloader {
                work_root: work_root.clone(),
            }),
        );
        let mut job = sample_job("job-title-b");
        job.video_id = "BV1B".into();
        job.output_template = template.into();
        let enqueued = manager.enqueue(job, false).unwrap();
        assert_eq!(enqueued.output_template, "%(title)s (1).%(ext)s");

        let deadline = Instant::now() + Duration::from_secs(30);
        let terminal = loop {
            let listed = manager.list().unwrap();
            let cur = listed.into_iter().find(|j| j.id == enqueued.id).unwrap();
            if matches!(cur.status, JobStatus::Done | JobStatus::Failed) {
                break cur;
            }
            assert!(Instant::now() < deadline, "job must reach a terminal state");
            sleep(Duration::from_millis(20)).await;
        };
        assert_eq!(
            (terminal.status.clone(), terminal.error.clone()),
            (JobStatus::Done, None)
        );
        let delivered = dir.path().join("demo (1).mp4");
        assert_eq!(
            terminal.output_path,
            Some(delivered.to_string_lossy().into_owned())
        );
        assert_eq!(std::fs::read(&delivered).unwrap(), b"new video");
        assert_eq!(
            std::fs::read(dir.path().join("demo.mp4")).unwrap(),
            b"video A",
            "the first video's file must stay untouched"
        );
    }

    /// Relocation is the race backstop for non-unique templates: a file that
    /// appeared between enqueue and completion takes the next copy suffix,
    /// while an identity template keeps reporting the real collision.
    #[test]
    fn relocation_copy_suffixes_only_templates_without_video_identity() {
        let dir = tempfile::tempdir().unwrap();
        let save_dir = dir.path().join("videos");
        let work_root = dir.path().join("work");
        std::fs::create_dir_all(&save_dir).unwrap();
        let (manager, _rx) = test_manager(&save_dir, &work_root, Arc::new(ParkForeverDownloader));
        std::fs::write(save_dir.join("demo.mp4"), b"video A").unwrap();

        let mut job = sample_job("job-title-reloc");
        job.status = JobStatus::Running;
        job.video_id = "BV1B".into();
        job.output_template = "%(title)s.%(ext)s".into();
        manager.db.lock().unwrap().insert_job(&job).unwrap();
        let token = manager.mint_runner_token("job-title-reloc");
        let work = fsutil::work_dir_for(&work_root, "job-title-reloc");
        std::fs::create_dir_all(&work).unwrap();
        let product = work.join("demo.mp4");
        std::fs::write(&product, b"video B").unwrap();

        manager
            .complete_relocation("job-title-reloc", token, &job, &product, &save_dir, None)
            .unwrap();
        assert_eq!(
            std::fs::read(save_dir.join("demo.mp4")).unwrap(),
            b"video A"
        );
        assert_eq!(
            std::fs::read(save_dir.join("demo (1).mp4")).unwrap(),
            b"video B"
        );
        let row = manager
            .db
            .lock()
            .unwrap()
            .get_job("job-title-reloc")
            .unwrap();
        assert_eq!(row.status, JobStatus::Done);
        assert_eq!(
            row.output_path,
            Some(save_dir.join("demo (1).mp4").to_string_lossy().into_owned())
        );

        let mut second = sample_job("job-title-reloc-2");
        second.status = JobStatus::Running;
        second.video_id = "BV1C".into();
        second.output_template = "%(title)s.%(ext)s".into();
        manager.db.lock().unwrap().insert_job(&second).unwrap();
        let second_token = manager.mint_runner_token("job-title-reloc-2");
        let second_work = fsutil::work_dir_for(&work_root, "job-title-reloc-2");
        std::fs::create_dir_all(&second_work).unwrap();
        let second_product = second_work.join("demo.mp4");
        std::fs::write(&second_product, b"video C").unwrap();
        manager
            .complete_relocation(
                "job-title-reloc-2",
                second_token,
                &second,
                &second_product,
                &save_dir,
                None,
            )
            .unwrap();
        assert_eq!(
            std::fs::read(save_dir.join("demo (2).mp4")).unwrap(),
            b"video C",
            "occupied copy suffixes must advance to the next free number"
        );

        let mut id_job = sample_job("job-id-reloc");
        id_job.status = JobStatus::Running;
        id_job.video_id = "BV1B".into();
        id_job.output_template = "%(title)s [%(id)s].%(ext)s".into();
        manager.db.lock().unwrap().insert_job(&id_job).unwrap();
        let id_token = manager.mint_runner_token("job-id-reloc");
        let id_work = fsutil::work_dir_for(&work_root, "job-id-reloc");
        std::fs::create_dir_all(&id_work).unwrap();
        let id_product = id_work.join("demo [BV1B].mp4");
        std::fs::write(&id_product, b"new id copy").unwrap();
        std::fs::write(save_dir.join("demo [BV1B].mp4"), b"existing id copy").unwrap();
        let err = manager
            .complete_relocation(
                "job-id-reloc",
                id_token,
                &id_job,
                &id_product,
                &save_dir,
                None,
            )
            .unwrap_err();
        assert!(
            err.contains("destination exists"),
            "unexpected error: {err}"
        );
        assert_eq!(
            std::fs::read(save_dir.join("demo [BV1B].mp4")).unwrap(),
            b"existing id copy"
        );
        assert!(!save_dir.join("demo [BV1B] (1).mp4").exists());
    }

    /// Regression: the enqueue dedup must predict the output path with the same
    /// uploader the conflict pre-check uses. With a `%(uploader)s` template the
    /// old hardcoded empty uploader predicted a path that never exists, so
    /// "skip existing files" silently re-downloaded the whole video.
    #[tokio::test]
    async fn enqueue_dedup_predicts_the_uploader_path_check_conflict_reports() {
        let dir = tempfile::tempdir().unwrap();
        let template = "%(uploader)s/%(title)s [%(id)s].%(ext)s";
        // The file the built-in "UP主 / 标题" template produced on a previous run.
        std::fs::create_dir_all(dir.path().join("up")).unwrap();
        std::fs::write(dir.path().join("up/demo [BV1xx].mp4"), b"x").unwrap();

        let (manager, _rx) = test_manager(
            dir.path(),
            &dir.path().join("work"),
            Arc::new(MockDownloader::success(100.0)),
        );

        // The pre-check sees the file …
        let conflict = manager
            .check_conflict(
                "bilibili",
                "BV1xx",
                &[1],
                "80",
                None,
                "demo",
                "up",
                template,
            )
            .unwrap();
        assert!(
            conflict.file_exists,
            "pre-check must see the uploader-named file"
        );

        // … so the enqueue dedup must skip it instead of starting a fresh download.
        let mut job = sample_job("job-up-dedupe");
        job.output_template = template.into();
        job.uploader = "up".into();
        let kind = manager.enqueue_classified(&mut job, false).unwrap();
        assert_eq!(kind, EnqueueKind::AlreadyExists);
    }

    /// Regression: the batch path must feed the skip-existing dedup the same
    /// uploader the single-video path uses. It used to hardcode an empty
    /// uploader, so with a `%(uploader)s` template the batch prediction never
    /// matched the real uploader-named file — archiving a whole space
    /// re-downloaded every existing video in full, and relocation then
    /// collided with the real file ("搬迁到保存目录失败: destination exists").
    #[tokio::test]
    async fn batch_enqueue_dedups_on_the_uploader_path_the_pre_check_reports() {
        let dir = tempfile::tempdir().unwrap();
        let template = "%(uploader)s/%(title)s [%(id)s].%(ext)s";
        // The file a previous run left at the real uploader-named path.
        std::fs::create_dir_all(dir.path().join("up")).unwrap();
        std::fs::write(dir.path().join("up/demo [BV1xx].mp4"), b"x").unwrap();

        let (manager, _rx) = test_manager(
            dir.path(),
            &dir.path().join("work"),
            Arc::new(MockDownloader::success(100.0)),
        );

        // The single-video pre-check predicts with the real uploader and sees
        // the existing product …
        let conflict = manager
            .check_conflict(
                "bilibili",
                "BV1xx",
                &[1],
                "80",
                None,
                "demo",
                "up",
                template,
            )
            .unwrap();
        assert!(
            conflict.file_exists,
            "single-video pre-check must see the uploader-named file"
        );

        // … while the batch path, given the same uploader input, must skip
        // instead of enqueueing a full re-download. Built through the batch
        // path's own job construction.
        let args: crate::commands::BilibiliBatchArgs = serde_json::from_value(serde_json::json!({
            "items": [{ "bvid": "BV1xx", "title": "demo" }],
            "format_id": "80",
            "uploader": "up",
        }))
        .unwrap();
        let mut job = crate::commands::batch_item_to_job(&args, &args.items[0], &None, template);
        let kind = manager.enqueue_classified(&mut job, false).unwrap();
        assert_eq!(
            kind,
            EnqueueKind::AlreadyExists,
            "batch enqueue must skip the existing file at the uploader-named path"
        );

        // Both paths must also predict the identical output path for the same
        // uploader input, so the dedup and the pre-check can never disagree.
        let single_predicted = naming::preview_filename(template, "demo", "BV1xx", "up", "mp4", 1);
        let batch_predicted = naming::preview_filename(
            &job.output_template,
            &job.title,
            &job.video_id,
            &job.uploader,
            "mp4",
            job.page_index,
        );
        assert_eq!(
            batch_predicted, single_predicted,
            "batch and single-video paths must predict the identical output path for the same uploader"
        );
    }

    /// Regression: when the enqueue dedup and the pre-check disagree on the
    /// predicted path, yt-dlp writes the real uploader name while the dedup
    /// predicted the empty one — skip-existing waves the download through and
    /// relocation then dies on "搬迁到保存目录失败: destination exists".
    #[tokio::test]
    async fn uploader_template_skip_existing_must_not_collide_at_relocation() {
        let dir = tempfile::tempdir().unwrap();
        let work_root = dir.path().join("work");
        let template = "%(uploader)s/%(title)s [%(id)s].%(ext)s";
        // A finished copy already sits at the path the real uploader expands to.
        std::fs::create_dir_all(dir.path().join("up")).unwrap();
        std::fs::write(dir.path().join("up/demo [BV1xx].mp4"), b"x").unwrap();

        // Mimics yt-dlp: expands job.output_template with the real uploader and
        // drops the product inside the work dir.
        struct UploaderTemplateMockDownloader {
            work_root: PathBuf,
            uploader: &'static str,
        }
        #[async_trait]
        impl Downloader for UploaderTemplateMockDownloader {
            async fn run(
                &self,
                job: &DownloadJob,
                _token: u64,
                _on_progress: Box<dyn Fn(ProgressUpdate) + Send>,
            ) -> Result<PathBuf, String> {
                let work = fsutil::work_dir_for(&self.work_root, &job.id);
                std::fs::create_dir_all(&work).map_err(|e| e.to_string())?;
                let rel = naming::preview_filename(
                    &job.output_template,
                    &job.title,
                    &job.video_id,
                    self.uploader,
                    "mp4",
                    job.page_index,
                );
                let path = work.join(rel);
                if let Some(parent) = path.parent() {
                    std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
                }
                std::fs::write(&path, b"video").map_err(|e| e.to_string())?;
                Ok(path)
            }
        }

        let downloader = Arc::new(UploaderTemplateMockDownloader {
            work_root: work_root.clone(),
            uploader: "up",
        });
        let (manager, _rx) = test_manager(dir.path(), &work_root, downloader);

        let mut job = sample_job("job-up-reloc");
        job.output_template = template.into();
        job.uploader = "up".into();
        match manager.enqueue(job, false) {
            Err(e) => {
                assert!(e.to_string().contains("已跳过"), "unexpected error: {e}");
            }
            Ok(enqueued) => {
                // Old behavior: the download runs and dies at relocation. If a
                // job does get enqueued it must still finish cleanly — never on
                // a relocation collision with the pre-existing copy.
                let mut terminal = None;
                let deadline = Instant::now() + Duration::from_secs(30);
                while Instant::now() < deadline {
                    let listed = manager.list().unwrap();
                    let cur = listed.into_iter().find(|x| x.id == enqueued.id).unwrap();
                    if matches!(cur.status, JobStatus::Done | JobStatus::Failed) {
                        terminal = Some(cur);
                        break;
                    }
                    sleep(Duration::from_millis(20)).await;
                }
                let terminal = terminal.expect("job must reach a terminal state");
                assert_eq!(
                    (terminal.status.clone(), terminal.error.clone()),
                    (JobStatus::Done, None),
                    "skip-existing must stop the copy before relocation collides"
                );
            }
        }
    }

    #[tokio::test]
    async fn allows_redownload_when_done_record_but_file_missing() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open_with_outcome(&dir.path().join("jobs.db"))
            .unwrap()
            .0;
        let mut done = sample_job("done-1");
        done.status = JobStatus::Done;
        done.progress = 1.0;
        done.output_path = Some(dir.path().join("missing.mp4").to_string_lossy().into());
        db.insert_job(&done).unwrap();

        let (manager, _rx) = test_manager(
            dir.path(),
            &dir.path().join("work"),
            Arc::new(MockDownloader::success(50.0)),
        );
        let job = manager
            .enqueue(sample_job("job-redownload"), false)
            .unwrap();
        assert_eq!(job.status, JobStatus::Pending);
    }

    #[tokio::test]
    async fn save_as_copy_uses_numbered_template_when_file_exists() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("demo [BV1xx].mp4"), b"x").unwrap();

        let (manager, _rx) = test_manager(
            dir.path(),
            &dir.path().join("work"),
            Arc::new(MockDownloader::success(50.0)),
        );
        let mut job = sample_job("job-copy");
        job.output_template = naming::next_available_output_template(
            dir.path(),
            "%(title)s [%(id)s].%(ext)s",
            "demo",
            "BV1xx",
            "",
            1,
            None,
        );
        assert!(job.output_template.contains(" (1)"));
        let enqueued = manager.enqueue(job, true).unwrap();
        assert!(enqueued.output_template.contains(" (1)"));
    }

    #[tokio::test]
    async fn force_enqueue_allows_done_duplicate() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open_with_outcome(&dir.path().join("jobs.db"))
            .unwrap()
            .0;
        let mut done = sample_job("done-1");
        done.status = JobStatus::Done;
        done.progress = 1.0;
        done.output_path = Some("virtual/demo.mp4".into());
        db.insert_job(&done).unwrap();

        let (manager, _rx) = test_manager(
            dir.path(),
            &dir.path().join("work"),
            Arc::new(MockDownloader::success(50.0)),
        );
        let job = manager.enqueue(sample_job("job-force"), true).unwrap();
        assert_eq!(job.status, JobStatus::Pending);
    }

    #[tokio::test]
    async fn rejects_active_duplicate_without_force() {
        let dir = tempfile::tempdir().unwrap();
        let (manager, _rx) = test_manager(
            dir.path(),
            &dir.path().join("work"),
            Arc::new(MockDownloader::slow_success(5_000)),
        );
        let first = manager.enqueue(sample_job("job-active-1"), false).unwrap();
        assert_eq!(first.status, JobStatus::Pending);

        // Wait until the first job is actively running so conflict detection is stable.
        wait_for_status(&manager, &first.id, JobStatus::Running).await;

        let err = manager
            .enqueue(sample_job("job-active-2"), false)
            .unwrap_err();
        assert!(err.to_string().contains("已在下载队列"));
    }

    #[tokio::test]
    async fn rejects_active_duplicate_even_with_force() {
        let dir = tempfile::tempdir().unwrap();
        let (manager, _rx) = test_manager(
            dir.path(),
            &dir.path().join("work"),
            Arc::new(MockDownloader::slow_success(5_000)),
        );
        let first = manager.enqueue(sample_job("job-active-1"), false).unwrap();
        wait_for_status(&manager, &first.id, JobStatus::Running).await;

        let err = manager
            .enqueue(sample_job("job-active-force"), true)
            .unwrap_err();
        assert!(err.to_string().contains("已在下载队列"));
    }

    #[tokio::test]
    async fn rejects_active_duplicate_across_formats() {
        let dir = tempfile::tempdir().unwrap();
        let (manager, _rx) = test_manager(
            dir.path(),
            &dir.path().join("work"),
            Arc::new(MockDownloader::slow_success(5_000)),
        );
        let mut first = sample_job("job-fmt-1");
        first.format_id = "80".into();
        let first = manager.enqueue(first, false).unwrap();
        wait_for_status(&manager, &first.id, JobStatus::Running).await;

        let mut second = sample_job("job-fmt-2");
        second.format_id = "64".into();
        let err = manager.enqueue(second, false).unwrap_err();
        assert!(err.to_string().contains("已在下载队列"));
    }

    #[tokio::test]
    async fn check_conflict_reports_downloading_and_exists() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open_with_outcome(&dir.path().join("jobs.db"))
            .unwrap()
            .0;
        let mut done = sample_job("done-1");
        done.status = JobStatus::Done;
        done.page_index = 1;
        db.insert_job(&done).unwrap();

        let (manager, _rx) = test_manager(
            dir.path(),
            &dir.path().join("work"),
            Arc::new(MockDownloader::success(100.0)),
        );
        let mut pending = sample_job("pending-1");
        pending.page_index = 2;
        manager.enqueue(pending, false).unwrap();

        let mut conflict = manager
            .check_conflict(
                "bilibili",
                "BV1xx",
                &[1, 2],
                "80",
                None,
                "demo",
                "",
                "%(title)s [%(id)s].%(ext)s",
            )
            .unwrap();
        assert!(conflict.exists);
        assert!(conflict.downloading);
        assert!(conflict.downloading || conflict.exists);

        // Local file without a matching done job should still count as conflict.
        let file_path = dir.path().join("only-file [BV2yy].mp4");
        std::fs::write(&file_path, b"x").unwrap();
        conflict = manager
            .check_conflict(
                "bilibili",
                "BV2yy",
                &[1],
                "80",
                None,
                "only-file",
                "",
                "%(title)s [%(id)s].%(ext)s",
            )
            .unwrap();
        assert!(conflict.file_exists);
        assert!(!conflict.exists);
        assert!(!conflict.downloading);

        let audio_conflict = manager
            .check_conflict(
                "bilibili",
                "BV2yy",
                &[1],
                "bestaudio",
                Some("m4a"),
                "only-file",
                "",
                "%(title)s [%(id)s].%(ext)s",
            )
            .unwrap();
        assert!(!audio_conflict.file_exists);

        // An existing .m4a must not block a new .mp3 of the same source.
        let m4a_path = dir.path().join("only-file [BV2yy].m4a");
        std::fs::write(&m4a_path, b"x").unwrap();
        let mp3_conflict = manager
            .check_conflict(
                "bilibili",
                "BV2yy",
                &[1],
                "bestaudio",
                Some("mp3"),
                "only-file",
                "",
                "%(title)s [%(id)s].%(ext)s",
            )
            .unwrap();
        assert!(!mp3_conflict.file_exists);
        let m4a_conflict = manager
            .check_conflict(
                "bilibili",
                "BV2yy",
                &[1],
                "bestaudio",
                Some("m4a"),
                "only-file",
                "",
                "%(title)s [%(id)s].%(ext)s",
            )
            .unwrap();
        assert!(m4a_conflict.file_exists);
    }

    #[tokio::test]
    async fn retry_relocates_existing_work_product_without_download() {
        let dir = tempfile::tempdir().unwrap();
        let work_root = dir.path().join("download-work");
        let save_dir = dir.path().join("videos");
        std::fs::create_dir_all(&save_dir).unwrap();

        let job_id = "job-reloc-retry";
        let work = fsutil::work_dir_for(&work_root, job_id);
        std::fs::create_dir_all(&work).unwrap();
        std::fs::write(work.join("demo.mp4"), b"video").unwrap();

        let called = Arc::new(AtomicBool::new(false));
        struct NoCallDownloader {
            called: Arc<AtomicBool>,
        }
        #[async_trait]
        impl Downloader for NoCallDownloader {
            async fn run(
                &self,
                _job: &DownloadJob,
                _token: u64,
                _on_progress: Box<dyn Fn(ProgressUpdate) + Send>,
            ) -> Result<PathBuf, String> {
                self.called.store(true, Ordering::SeqCst);
                Err("downloader should not run".into())
            }
        }

        let db = Db::open_with_outcome(&save_dir.join("jobs.db")).unwrap().0;
        let mut failed = sample_job(job_id);
        failed.status = JobStatus::Failed;
        failed.error = Some("搬迁到保存目录失败: mock".into());
        db.insert_job(&failed).unwrap();

        let (emitter, _rx) = ChannelProgressEmitter::new();
        let manager = DownloadManager::new(
            db,
            test_settings(&save_dir),
            Arc::new(NoCallDownloader {
                called: Arc::clone(&called),
            }) as Arc<dyn Downloader>,
            Arc::new(emitter),
            Arc::new(ChildRegistry::new()),
            work_root.clone(),
        )
        .unwrap();

        manager.retry(job_id).unwrap();
        wait_for_status(&manager, job_id, JobStatus::Done).await;

        assert!(!called.load(Ordering::SeqCst));
        assert!(save_dir.join("demo.mp4").is_file());
        assert!(!work_root.join(job_id).exists());
    }

    #[tokio::test]
    async fn retry_redownloads_when_leftover_is_only_fragments() {
        let dir = tempfile::tempdir().unwrap();
        let work_root = dir.path().join("download-work");
        let save_dir = dir.path().join("videos");
        std::fs::create_dir_all(&save_dir).unwrap();

        let job_id = "job-fragment-retry";
        let work = fsutil::work_dir_for(&work_root, job_id);
        std::fs::create_dir_all(&work).unwrap();
        // What the 0.4.0 macOS bug left behind: two stream fragments, no merge.
        std::fs::write(work.join("demo.f100026.mp4"), b"video-only").unwrap();
        std::fs::write(work.join("demo.f30280.m4a"), b"audio-only").unwrap();

        let called = Arc::new(AtomicBool::new(false));
        struct FragmentRetryMock {
            called: Arc<AtomicBool>,
            scratch: tempfile::TempDir,
        }
        #[async_trait]
        impl Downloader for FragmentRetryMock {
            async fn run(
                &self,
                _job: &DownloadJob,
                _token: u64,
                _on_progress: Box<dyn Fn(ProgressUpdate) + Send>,
            ) -> Result<PathBuf, String> {
                self.called.store(true, Ordering::SeqCst);
                let path = self.scratch.path().join("demo.mp4");
                std::fs::write(&path, b"merged").map_err(|e| e.to_string())?;
                Ok(path)
            }
        }

        let db = Db::open_with_outcome(&save_dir.join("jobs.db")).unwrap().0;
        let mut failed = sample_job(job_id);
        failed.status = JobStatus::Failed;
        failed.error =
            Some("音视频流未合成完整文件（下载组件异常）。请重新安装影取后重试。".into());
        db.insert_job(&failed).unwrap();

        let (emitter, _rx) = ChannelProgressEmitter::new();
        let manager = DownloadManager::new(
            db,
            test_settings(&save_dir),
            Arc::new(FragmentRetryMock {
                called: Arc::clone(&called),
                scratch: tempfile::tempdir().unwrap(),
            }) as Arc<dyn Downloader>,
            Arc::new(emitter),
            Arc::new(ChildRegistry::new()),
            work_root.clone(),
        )
        .unwrap();

        manager.retry(job_id).unwrap();
        wait_for_status(&manager, job_id, JobStatus::Done).await;

        assert!(
            called.load(Ordering::SeqCst),
            "a fragment-only work dir must be re-downloaded, not relocated"
        );
        assert!(save_dir.join("demo.mp4").is_file());
        assert!(!save_dir.join("demo.f100026.mp4").exists());
        assert!(!work_root.join(job_id).exists());
    }

    #[tokio::test]
    async fn retry_reruns_failed_job() {
        let dir = tempfile::tempdir().unwrap();
        let attempt = Arc::new(AtomicBool::new(false));
        let downloader = {
            let attempt = Arc::clone(&attempt);
            struct RetryMock {
                attempt: Arc<AtomicBool>,
                scratch: tempfile::TempDir,
            }
            #[async_trait]
            impl Downloader for RetryMock {
                async fn run(
                    &self,
                    _job: &DownloadJob,
                    _token: u64,
                    _on_progress: Box<dyn Fn(ProgressUpdate) + Send>,
                ) -> Result<PathBuf, String> {
                    if self
                        .attempt
                        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                        .is_ok()
                    {
                        Err("first attempt failed".into())
                    } else {
                        let path = self.scratch.path().join("retry.mp4");
                        std::fs::write(&path, b"x").map_err(|e| e.to_string())?;
                        Ok(path)
                    }
                }
            }
            Arc::new(RetryMock {
                attempt,
                scratch: tempfile::tempdir().expect("retry scratch"),
            }) as Arc<dyn Downloader>
        };

        let (manager, _rx) = test_manager(dir.path(), &dir.path().join("work"), downloader);
        let job = manager.enqueue(sample_job("job-retry"), false).unwrap();
        wait_for_status(&manager, &job.id, JobStatus::Failed).await;

        manager.retry(&job.id).unwrap();
        wait_for_status(&manager, &job.id, JobStatus::Done).await;
        let done = manager
            .list()
            .unwrap()
            .into_iter()
            .find(|j| j.id == job.id)
            .unwrap();
        assert_eq!(done.status, JobStatus::Done);
    }

    #[tokio::test]
    async fn raising_concurrency_allows_parallel_downloads() {
        let dir = tempfile::tempdir().unwrap();
        // Hold downloads long enough that CI scheduling still leaves a window
        // where both jobs are Running after concurrency is raised.
        let (manager, _rx) = test_manager(
            dir.path(),
            &dir.path().join("work"),
            Arc::new(MockDownloader::slow_success(2_000)),
        );

        let mut a = sample_job("job-conc-a");
        a.page_index = 1;
        let mut b = sample_job("job-conc-b");
        b.page_index = 2;
        manager.enqueue(a, false).unwrap();
        manager.enqueue(b, false).unwrap();

        // Concurrency is pinned to 1 in test_settings — only one should run.
        let mut saw_one_running = false;
        let deadline = Instant::now() + Duration::from_secs(30);
        while Instant::now() < deadline {
            let jobs = manager.list().unwrap();
            let running = jobs
                .iter()
                .filter(|j| j.status == JobStatus::Running)
                .count();
            let pending = jobs
                .iter()
                .filter(|j| j.status == JobStatus::Pending)
                .count();
            if running == 1 && pending == 1 {
                saw_one_running = true;
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
        assert!(
            saw_one_running,
            "expected one running and one pending under concurrency 1"
        );

        let mut settings = test_settings(dir.path());
        settings.concurrency = 2;
        manager.update_settings(settings).unwrap();

        // After raising the limit, the waiting job should start.
        let deadline = Instant::now() + Duration::from_secs(30);
        while Instant::now() < deadline {
            let jobs = manager.list().unwrap();
            let running = jobs
                .iter()
                .filter(|j| j.status == JobStatus::Running)
                .count();
            if running == 2 {
                return;
            }
            sleep(Duration::from_millis(20)).await;
        }
        panic!("expected both jobs running after concurrency increase");
    }

    /// Holds each run until the test releases that job id, and records every id
    /// currently inside `run` so a test can see how many downloads really
    /// overlap. Releasing one id must not release the rest: the concurrency
    /// tests need to observe exactly which queued runner a freed permit woke.
    struct LatchedDownloader {
        released: Arc<Mutex<HashSet<String>>>,
        wake: Arc<tokio::sync::Notify>,
        running: Arc<Mutex<HashSet<String>>>,
        peak: Arc<AtomicUsize>,
        /// Fires inside the check→wait window so a test can stage a release
        /// exactly where a `notify_waiters` used to be lost.
        after_check: Mutex<Option<Box<dyn Fn() + Send + Sync>>>,
        scratch: tempfile::TempDir,
    }

    impl LatchedDownloader {
        fn new() -> Self {
            Self {
                released: Arc::new(Mutex::new(HashSet::new())),
                wake: Arc::new(tokio::sync::Notify::new()),
                running: Arc::new(Mutex::new(HashSet::new())),
                peak: Arc::new(AtomicUsize::new(0)),
                after_check: Mutex::new(None),
                scratch: tempfile::tempdir().unwrap(),
            }
        }

        fn set_after_check(&self, hook: impl Fn() + Send + Sync + 'static) {
            *self.after_check.lock().unwrap() = Some(Box::new(hook));
        }

        fn release(&self, id: &str) {
            if let Ok(mut released) = self.released.lock() {
                released.insert(id.to_string());
            }
            self.wake.notify_waiters();
        }

        fn running_ids(&self) -> Vec<String> {
            let mut ids: Vec<String> = match self.running.lock() {
                Ok(running) => running.iter().cloned().collect(),
                Err(_) => return Vec::new(),
            };
            ids.sort();
            ids
        }
    }

    #[async_trait]
    impl Downloader for LatchedDownloader {
        async fn run(
            &self,
            job: &DownloadJob,
            _token: u64,
            _on_progress: Box<dyn Fn(ProgressUpdate) + Send>,
        ) -> Result<PathBuf, String> {
            {
                let mut running = match self.running.lock() {
                    Ok(running) => running,
                    Err(_) => return Err("running lock poisoned".into()),
                };
                running.insert(job.id.clone());
                self.peak.fetch_max(running.len(), Ordering::SeqCst);
            }
            loop {
                // Arm the wait before checking: `notify_waiters` stores no
                // permit, so a release between an unarmed check and the wait
                // would be lost and this runner would park forever.
                let notified = self.wake.notified();
                tokio::pin!(notified);
                notified.as_mut().enable();
                let released = match self.released.lock() {
                    Ok(released) => released.contains(&job.id),
                    Err(_) => true,
                };
                if let Ok(hook) = self.after_check.lock()
                    && let Some(hook) = hook.as_ref()
                {
                    hook();
                }
                if released {
                    break;
                }
                notified.await;
            }
            if let Ok(mut running) = self.running.lock() {
                running.remove(&job.id);
            }
            let path = self.scratch.path().join(format!("{}.mp4", job.id));
            std::fs::write(&path, b"mock").map_err(|e| e.to_string())?;
            Ok(path)
        }
    }

    /// Reproduces the wake-up window deterministically: the hook fires after
    /// the release check and before the wait. A `notify_waiters` landing in
    /// that window (it stores no permit) must not be lost.
    ///
    /// Value: protects=the enabled-before-check wait in `LatchedDownloader`;
    /// fails_when=the wait is armed after the check, so the hook's wake-up is
    /// dropped and the run parks until the timeout; why_new=the post-0.4.2
    /// review found the lost-wakeup window; seam=the after-check hook.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_release_between_the_check_and_the_wait_is_not_lost() {
        let d = Arc::new(LatchedDownloader::new());
        let released = d.released.clone();
        let wake = d.wake.clone();
        d.set_after_check(move || {
            if let Ok(mut released) = released.lock() {
                released.insert("job-hook".into());
            }
            wake.notify_waiters();
        });

        let d2 = d.clone();
        let waiter = tokio::spawn(async move {
            let job = sample_job("job-hook");
            d2.run(&job, 0, Box::new(|_| {})).await
        });
        let done = tokio::time::timeout(Duration::from_millis(500), waiter).await;
        assert!(
            done.is_ok(),
            "a release inside the check→wait window was lost"
        );
        done.unwrap().unwrap().unwrap();
    }

    /// Enqueue `count` distinct jobs and return their ids in enqueue order.
    fn enqueue_distinct_jobs(manager: &DownloadManager, prefix: &str, count: usize) -> Vec<String> {
        let mut ids = Vec::new();
        for i in 1..=count {
            let id = format!("{prefix}-{i}");
            let mut job = sample_job(&id);
            job.video_id = format!("BV{prefix}{i}");
            manager.enqueue(job, false).unwrap();
            ids.push(id);
        }
        ids
    }

    /// The reported semaphore drift. A limit round-trip (3 → 1 → 3) while all
    /// slots are busy must leave the semaphore at the stated limit of 3: the
    /// downgrade reclaims zero permits while every one of them is held, and the
    /// upgrade must not hand out `new - old` on top of a capacity the
    /// downgrade never shrank. Before the fix the two paths compose to
    /// effective concurrency 5 — and repeated toggles grow monotonically — so
    /// a user lowering the limit to dodge Bilibili risk controls gets the
    /// opposite.
    ///
    /// Value: protects=concurrency resize accounting (desired limit + active
    /// runner count as the source of truth, reconciled at permit returns);
    /// fails_when=the upgrade adds permits against the previously stated limit
    /// while the downgrade gave up on the first held permit; why_new=no test
    /// changed the limit while slots were saturated
    #[tokio::test]
    async fn concurrency_toggle_under_load_does_not_inflate_the_limit() {
        let dir = tempfile::tempdir().unwrap();
        let downloader = Arc::new(LatchedDownloader::new());
        let (manager, _rx) = test_manager(dir.path(), &dir.path().join("work"), downloader.clone());
        let mut settings = test_settings(dir.path());
        settings.concurrency = 3;
        manager.update_settings(settings).unwrap();
        enqueue_distinct_jobs(&manager, "job-toggle", 5);

        // Saturate: three permits held by runs that never finish on their own,
        // two runners parked on the semaphore. A wall-clock ceiling — the old
        // 4-second poll budget turned slow CI runners into red builds.
        let deadline = Instant::now() + Duration::from_secs(30);
        while downloader.running_ids().len() != 3 && Instant::now() < deadline {
            sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(
            downloader.running_ids().len(),
            3,
            "expected three downloads running under concurrency 3"
        );
        wait_for_available_permits(&manager, 0, "all three permits must be held under load").await;

        // The round-trip under load: nothing is reclaimable on the way down,
        // and the way up must reconcile against the true capacity rather than
        // the previously stated limit.
        let mut lowered = test_settings(dir.path());
        lowered.concurrency = 1;
        manager.update_settings(lowered).unwrap();
        let mut restored = test_settings(dir.path());
        restored.concurrency = 3;
        manager.update_settings(restored).unwrap();

        // The two parked runners must stay parked: the toggle may not raise
        // effective concurrency past the stated limit of 3. Watched over a
        // wall-clock window; inflation is a steady state, not a race, so a
        // couple of poll ticks is enough to observe it.
        let mut inflated: Option<Vec<String>> = None;
        let watch = Instant::now() + Duration::from_secs(2);
        while Instant::now() < watch {
            let running = downloader.running_ids();
            if running.len() > 3 {
                inflated = Some(running);
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(
            inflated, None,
            "effective concurrency exceeded the stated limit of 3: {inflated:?}"
        );
        assert_eq!(
            downloader.peak.load(Ordering::SeqCst),
            3,
            "peak concurrent downloads must never exceed the stated limit"
        );

        // Release every latch first, then wait: which jobs hold permits is
        // whichever runners acquired first, not a stable 1..3 — releasing
        // one at a time in id order parks the whole drain whenever the
        // first-released id happens to be one of the QUEUED jobs (its
        // release wakes no permit, so its Done never arrives). The macOS CI
        // runner hung 30 seconds on exactly that schedule.
        let all = [
            "job-toggle-1",
            "job-toggle-2",
            "job-toggle-3",
            "job-toggle-4",
            "job-toggle-5",
        ];
        for id in &all {
            downloader.release(id);
        }
        for id in &all {
            wait_for_status(&manager, id, JobStatus::Done).await;
        }

        // The drained semaphore must be back at exactly the stated limit, not
        // the inflated leftover of the toggle.
        wait_for_available_permits(
            &manager,
            3,
            "the semaphore must drain back to the stated limit of 3",
        )
        .await;
    }

    /// Repeated limit round-trips under load must not grow the pool. A4's
    /// original bug was exactly this shape: every downgrade reclaims nothing
    /// while the slots are busy, and every upgrade then adds `new - old` on
    /// top of a capacity the downgrade never shrank, so toggling the limit
    /// under load made effective concurrency grow monotonically round after
    /// round. The accounting is convergent for any number of round trips;
    /// this test pins several of them.
    ///
    /// Value: protects=concurrency resize accounting across repeated limit
    /// toggles; fails_when=each upgrade adds `new - old` while each downgrade
    /// gives up on the held permits, so repeated round trips inflate the pool
    /// monotonically; why_new=the existing tests drive a single round trip,
    /// which proves one toggle but not convergence
    #[tokio::test]
    async fn repeated_concurrency_toggles_stay_convergent_under_load() {
        let dir = tempfile::tempdir().unwrap();
        let downloader = Arc::new(LatchedDownloader::new());
        let (manager, _rx) = test_manager(dir.path(), &dir.path().join("work"), downloader.clone());
        let mut settings = test_settings(dir.path());
        settings.concurrency = 3;
        manager.update_settings(settings).unwrap();
        let ids = enqueue_distinct_jobs(&manager, "job-rt", 6);

        // Saturate: three permits held by runs that never finish on their own,
        // three runners parked on the semaphore.
        let deadline = Instant::now() + Duration::from_secs(30);
        while Instant::now() < deadline {
            if downloader.running_ids().len() == 3 {
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(
            downloader.running_ids().len(),
            3,
            "expected three downloads running under concurrency 3"
        );
        assert_eq!(manager.semaphore.available_permits(), 0);

        // 3 -> 1 -> 3 -> 1 -> 3 under load. Every hop must leave effective
        // concurrency at the stated limit of 3: the pool must not grow a
        // single permit, however many times the limit is toggled.
        for round in 0..2 {
            for limit in [1u32, 3] {
                let mut settings = test_settings(dir.path());
                settings.concurrency = limit;
                manager.update_settings(settings).unwrap();
                // Give any wrongly-woken runner time to enter `run`.
                let mut inflated: Option<Vec<String>> = None;
                for _ in 0..10 {
                    let running = downloader.running_ids();
                    if running.len() > 3 {
                        inflated = Some(running);
                        break;
                    }
                    sleep(Duration::from_millis(20)).await;
                }
                assert_eq!(
                    inflated, None,
                    "round {round} hop to {limit}: effective concurrency exceeded the stated limit of 3: {inflated:?}"
                );
            }
        }
        assert_eq!(
            downloader.peak.load(Ordering::SeqCst),
            3,
            "peak concurrent downloads must never exceed the stated limit"
        );

        // Drain everything. The pool must settle at the final stated limit of
        // 3 — not the inflated leftover the repeated toggles would leave.
        // Retry-until, not a one-shot read: Done is committed before the
        // runner's permit is returned, so a direct read can catch the gap.
        // Release every latch before waiting, same rule as the single
        // round-trip test: the queued subset is arbitrary, and releasing a
        // queued job first would park the whole drain (a release wakes no
        // permit while nothing is latched onto it).
        for id in &ids {
            downloader.release(id);
        }
        for id in &ids {
            wait_for_status(&manager, id, JobStatus::Done).await;
        }
        wait_for_available_permits(
            &manager,
            3,
            "after repeated round trips the pool must settle at the final limit of 3",
        )
        .await;
    }

    /// A downgrade must take effect even while every slot is busy: the surplus
    /// permits cannot be reclaimed up front (every one of them is held), so
    /// they must be absorbed as the running jobs return them. Only one queued
    /// runner may start per free slot — a return that re-enters the pool while
    /// the active count is still at the new limit wakes the whole queue past
    /// it.
    ///
    /// Value: protects=RunnerPermit's absorb-on-return accounting and the
    /// capacity reconciliation behind it; fails_when=returns always re-enter
    /// the pool, letting the freed permits start more downloads than the new
    /// limit allows; why_new=the existing tests never lowered the limit under
    /// load, where try_acquire reclaims nothing
    #[tokio::test]
    async fn downgrade_takes_effect_while_saturated() {
        let dir = tempfile::tempdir().unwrap();
        let downloader = Arc::new(LatchedDownloader::new());
        let (manager, _rx) = test_manager(dir.path(), &dir.path().join("work"), downloader.clone());
        let mut settings = test_settings(dir.path());
        settings.concurrency = 3;
        manager.update_settings(settings).unwrap();
        let ids = enqueue_distinct_jobs(&manager, "job-down", 5);

        let deadline = Instant::now() + Duration::from_secs(30);
        while Instant::now() < deadline {
            if downloader.running_ids().len() == 3 {
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
        let held = downloader.running_ids();
        assert_eq!(held.len(), 3, "expected three downloads running: {held:?}");
        wait_for_available_permits(&manager, 0, "all three permits must be held under load").await;

        // Lower to 1 while all three slots are busy.
        let mut lowered = test_settings(dir.path());
        lowered.concurrency = 1;
        manager.update_settings(lowered).unwrap();

        // Let the saturated batch finish. Exactly one queued runner may start;
        // the surplus returns must be absorbed, not handed to the queue.
        for id in &held {
            downloader.release(id);
        }
        let mut fresh_running = String::new();
        let deadline = Instant::now() + Duration::from_secs(30);
        while Instant::now() < deadline {
            let running = downloader.running_ids();
            let fresh: Vec<String> = running
                .iter()
                .filter(|id| !held.contains(id))
                .cloned()
                .collect();
            if fresh.len() > 1 {
                panic!("downgrade let {fresh:?} run together under concurrency 1");
            }
            if let Some(id) = fresh.first() {
                fresh_running = id.clone();
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
        assert!(
            !fresh_running.is_empty(),
            "no queued runner started after the batch finished"
        );

        // Hold the window open: the fifth runner must still be parked behind
        // the one free slot the new limit allows.
        let parked: Vec<String> = ids
            .iter()
            .filter(|id| !held.contains(id) && **id != fresh_running)
            .cloned()
            .collect();
        assert_eq!(parked.len(), 1);
        for _ in 0..50 {
            assert_eq!(
                downloader.running_ids(),
                vec![fresh_running.clone()],
                "a second download started under concurrency 1: {:?}",
                downloader.running_ids()
            );
            let jobs = manager.list().unwrap();
            let parked_job = jobs.iter().find(|j| j.id == parked[0]).unwrap();
            assert_eq!(
                parked_job.status,
                JobStatus::Pending,
                "the parked job must stay Pending until its slot frees"
            );
            sleep(Duration::from_millis(20)).await;
        }

        // Drain the rest: one at a time, then the capacity bookkeeping must
        // survive the absorbed returns — the pool ends at the stated limit,
        // and a later raise grows from there, not from a stale leftover.
        downloader.release(&fresh_running);
        wait_for_status(&manager, &fresh_running, JobStatus::Done).await;
        downloader.release(&parked[0]);
        wait_for_status(&manager, &parked[0], JobStatus::Done).await;
        for id in &held {
            wait_for_status(&manager, id, JobStatus::Done).await;
        }

        wait_for_available_permits(
            &manager,
            1,
            "after draining under concurrency 1 the pool must hold exactly one permit",
        )
        .await;
        let mut raised = test_settings(dir.path());
        raised.concurrency = 3;
        manager.update_settings(raised).unwrap();
        wait_for_available_permits(
            &manager,
            3,
            "a raise must add permits relative to the true capacity, not a stale leftover",
        )
        .await;
        let mut idle_lower = test_settings(dir.path());
        idle_lower.concurrency = 2;
        manager.update_settings(idle_lower).unwrap();
        wait_for_available_permits(&manager, 2, "a lower limit must withdraw idle permits").await;
    }

    /// RunnerPermit's drop is the reconciliation point the books hang on, and
    /// both dispositions must complete under the state lock: the absorb branch
    /// forgets the permit and the capacity with it; the return branch lands
    /// the permit back in the pool without touching capacity. Repeated
    /// acquire/return cycles through both branches must leave the books
    /// balanced after every drop — `capacity == active + available` — and the
    /// pool back at the stated limit once every holder is gone.
    ///
    /// Value: protects=RunnerPermit's absorb/return accounting in both
    /// branches; fails_when=a cycle strands a permit or lets capacity drift
    /// from the pool; why_new=the existing tests observe the books only
    /// through whole download runs, never the drop's two branches in isolation
    /// across repeated cycles; scope=quiescent bookkeeping only — this test
    /// passes on the pre-fix tree, so the return-before-lock-release race it
    /// accompanies rides on review, not on this pin (the interleaving window
    /// is a few instructions wide and was verified unpinnable)
    #[test]
    fn permit_books_balance_across_acquire_return_cycles() {
        let dir = tempfile::tempdir().unwrap();
        let downloader = Arc::new(LatchedDownloader::new());
        let (manager, _rx) = test_manager(dir.path(), &dir.path().join("work"), downloader);

        for _ in 0..64 {
            // Two holders under limit 2.
            manager.resize_concurrency(2);
            {
                let s = lock_concurrency(&manager.concurrency);
                assert_eq!((s.desired, s.active, s.capacity), (2, 0, 2));
            }
            assert_eq!(manager.semaphore.available_permits(), 2);
            let r1 = RunnerPermit::new(
                manager.semaphore.try_acquire().unwrap(),
                &manager.concurrency,
            );
            let r2 = RunnerPermit::new(
                manager.semaphore.try_acquire().unwrap(),
                &manager.concurrency,
            );
            {
                let s = lock_concurrency(&manager.concurrency);
                assert_eq!((s.desired, s.active, s.capacity), (2, 2, 2));
            }
            assert_eq!(manager.semaphore.available_permits(), 0);

            // Downgrade while both are held: nothing is reclaimable up front.
            manager.resize_concurrency(1);
            {
                let s = lock_concurrency(&manager.concurrency);
                assert_eq!((s.desired, s.active, s.capacity), (1, 2, 2));
            }

            // Absorb branch: still at or over the limit after the decrement,
            // so the permit is forgotten and the capacity with it.
            drop(r1);
            {
                let s = lock_concurrency(&manager.concurrency);
                assert_eq!((s.desired, s.active, s.capacity), (1, 1, 1));
            }
            assert_eq!(manager.semaphore.available_permits(), 0);

            // Return branch: a free slot under the limit re-enters the pool.
            drop(r2);
            {
                let s = lock_concurrency(&manager.concurrency);
                assert_eq!((s.desired, s.active, s.capacity), (1, 0, 1));
            }
            assert_eq!(manager.semaphore.available_permits(), 1);
        }
    }

    /// The override flag backs the startup notice's live derivation: set at
    /// startup alongside the fallback, dropped the moment the user picks a
    /// different save dir. (The same-path recovery case is pinned by
    /// `saving_settings_drops_the_override_once_the_configured_dir_returns`.)
    #[test]
    fn save_dir_override_active_tracks_update_settings() {
        let dir = tempfile::tempdir().unwrap();
        let (manager, _rx) = test_manager(
            dir.path(),
            &dir.path().join("work"),
            Arc::new(MockDownloader::failure()),
        );
        assert!(!manager.save_dir_override_active().unwrap());

        manager
            .set_save_dir_override(Some(PathBuf::from("/tmp/vf-fallback")))
            .unwrap();
        assert!(manager.save_dir_override_active().unwrap());

        // A changed save dir ends it, and with it the hint.
        let mut settings = manager.settings.lock().unwrap().clone();
        settings.save_dir = dir.path().join("elsewhere").to_string_lossy().into();
        manager.update_settings(settings).unwrap();
        assert!(!manager.save_dir_override_active().unwrap());
    }

    /// B22: AppState.settings and the manager's settings are one shared Arc
    /// — the handle exposed to the app state is the same storage
    /// update_settings writes, so the IPC surface and the download pipeline
    /// cannot diverge.
    ///
    /// Value: protects=settings_handle's Arc identity and write-through;
    /// fails_when=the handle is fresh storage or misses an update;
    /// why_new=two independent settings copies could split-brain between
    /// IPC reads and the download pipeline (B22); seam=none
    #[test]
    fn the_settings_handle_is_the_same_storage_as_the_manager() {
        let dir = tempfile::tempdir().unwrap();
        let (manager, _rx) = test_manager(
            dir.path(),
            &dir.path().join("work"),
            Arc::new(MockDownloader::failure()),
        );
        let h1 = manager.settings_handle();
        let h2 = manager.settings_handle();
        assert!(
            Arc::ptr_eq(&h1, &h2),
            "every handle must name the same shared storage"
        );
        let picked = dir.path().join("picked");
        manager.update_settings(test_settings(&picked)).unwrap();
        let seen = h1.lock().unwrap();
        assert_eq!(
            seen.save_dir,
            picked.to_string_lossy(),
            "update_settings must write the same storage the handle exposes"
        );
    }

    #[test]
    fn save_dir_must_be_writable() {
        let dir = tempfile::tempdir().unwrap();
        check_save_dir_writable(dir.path()).unwrap();
    }

    /// The startup fallback is a session stand-in: once the user picks a save
    /// dir in settings, that explicit choice replaces the stand-in and
    /// downloads must follow the configured path again.
    #[test]
    fn changing_save_dir_in_settings_clears_the_session_override() {
        let dir = tempfile::tempdir().unwrap();
        let (manager, _rx) = test_manager(
            dir.path(),
            &dir.path().join("work"),
            Arc::new(MockDownloader::success(1.0)),
        );
        // Simulate the startup fallback: configured dir unusable, the session
        // redirected elsewhere for the rest of the run.
        let fallback = dir.path().join("session-fallback");
        std::fs::create_dir_all(&fallback).unwrap();
        manager
            .set_save_dir_override(Some(fallback.clone()))
            .unwrap();
        assert_eq!(manager.effective_save_dir().unwrap(), fallback);

        // The user changes save_dir in settings: the stand-in must go.
        let picked = dir.path().join("picked");
        manager.update_settings(test_settings(&picked)).unwrap();

        assert_eq!(
            manager.effective_save_dir().unwrap(),
            picked,
            "an explicit save_dir choice must replace the session fallback"
        );
    }

    /// Only a save_dir change may drop the stand-in while the configured dir
    /// is unusable; once it becomes usable again (the drive was remounted),
    /// saving settings must drop the fallback instead of writing into it until
    /// the next restart.
    ///
    /// Value: protects=the recovery probe in `update_settings`; fails_when=the
    /// same-path branch keeps the override unconditionally; why_new=the
    /// post-0.4.2 review found the fallback sticking after a remount;
    /// seam=none
    #[test]
    fn saving_settings_drops_the_override_once_the_configured_dir_returns() {
        let dir = tempfile::tempdir().unwrap();
        // The configured dir does not exist yet (the drive is still
        // unmounted). The db lives elsewhere so removing the directory is
        // never needed — on Windows an open db file blocks that.
        let missing = dir.path().join("not-mounted-yet");
        let mut settings = test_settings(dir.path());
        settings.save_dir = missing.to_string_lossy().into();
        let (emitter, _rx) = ChannelProgressEmitter::new();
        let manager = DownloadManager::new(
            Db::open_with_outcome(&dir.path().join("jobs.db"))
                .unwrap()
                .0,
            settings.clone(),
            Arc::new(MockDownloader::success(1.0)),
            Arc::new(emitter),
            Arc::new(ChildRegistry::new()),
            dir.path().join("work"),
        )
        .unwrap();
        let fallback = dir.path().join("session-fallback");
        std::fs::create_dir_all(&fallback).unwrap();
        manager
            .set_save_dir_override(Some(fallback.clone()))
            .unwrap();

        // Still unmounted: an unrelated settings edit must leave the fallback
        // in place.
        let mut edited = settings;
        edited.concurrency = 2;
        manager.update_settings(edited.clone()).unwrap();
        assert_eq!(
            manager.effective_save_dir().unwrap(),
            fallback,
            "an unrelated settings change must not drop a still-needed fallback"
        );

        // The drive is back: the same settings save now drops the fallback.
        std::fs::create_dir_all(&missing).unwrap();
        manager.update_settings(edited).unwrap();
        assert_eq!(
            manager.effective_save_dir().unwrap(),
            missing,
            "a recovered save dir must replace the session fallback"
        );
    }

    #[tokio::test]
    async fn enqueue_classified_flags_duplicate_active() {
        let dir = tempfile::tempdir().unwrap();
        let save_dir = dir.path().join("videos");
        std::fs::create_dir_all(&save_dir).unwrap();
        let db = Db::open_with_outcome(&save_dir.join("jobs.db")).unwrap().0;

        // Pre-seed a Pending job with the same video/page: the second enqueue must report DuplicateActive.
        let mut active = sample_job("job-active");
        active.video_id = "BV1active".into();
        active.page_index = 1;
        active.status = JobStatus::Pending;
        db.insert_job(&active).unwrap();

        let (emitter, _rx) = ChannelProgressEmitter::new();
        struct NeverDownloader;
        #[async_trait]
        impl Downloader for NeverDownloader {
            async fn run(
                &self,
                _: &DownloadJob,
                _: u64,
                _: Box<dyn Fn(ProgressUpdate) + Send>,
            ) -> Result<PathBuf, String> {
                Err("should not run".into())
            }
        }
        let manager = DownloadManager::new(
            db,
            test_settings(&save_dir),
            Arc::new(NeverDownloader) as Arc<dyn Downloader>,
            Arc::new(emitter),
            Arc::new(ChildRegistry::new()),
            dir.path().join("work"),
        )
        .unwrap();

        let mut fresh = sample_job("job-fresh");
        fresh.video_id = "BV1other".into();
        fresh.page_index = 1;
        assert_eq!(
            manager.enqueue_classified(&mut fresh, false).unwrap(),
            EnqueueKind::Enqueued
        );

        let mut dup = sample_job("job-dup");
        dup.video_id = "BV1active".into();
        dup.page_index = 1;
        assert_eq!(
            manager.enqueue_classified(&mut dup, false).unwrap(),
            EnqueueKind::DuplicateActive
        );

        // Single-video path message regression: must contain the exact existing notice.
        let err = manager.enqueue(dup, false).unwrap_err().to_string();
        assert!(err.contains("已在下载队列中"), "unexpected: {err}");
        assert!(err.contains("BV1active"), "unexpected: {err}");
    }

    /// Park forever so the inserted row never leaves the active set between the
    /// two enqueues' checks; the race assertions must not depend on runner
    /// completion timing.
    struct ParkForeverDownloader;

    #[async_trait]
    impl Downloader for ParkForeverDownloader {
        async fn run(
            &self,
            _: &DownloadJob,
            _token: u64,
            _: Box<dyn Fn(ProgressUpdate) + Send>,
        ) -> Result<PathBuf, String> {
            std::future::pending::<()>().await;
            unreachable!("pending future never resolves")
        }
    }

    /// Counts the times a successor runner reached its download. With the
    /// relocation wait in place a successor whose predecessor is still moving
    /// the product never gets here.
    struct RecordingSuccessorDownloader {
        runs: Arc<AtomicUsize>,
    }

    #[async_trait]
    impl Downloader for RecordingSuccessorDownloader {
        async fn run(
            &self,
            _job: &DownloadJob,
            _token: u64,
            _: Box<dyn Fn(ProgressUpdate) + Send>,
        ) -> Result<PathBuf, String> {
            self.runs.fetch_add(1, Ordering::SeqCst);
            std::future::pending::<()>().await;
            unreachable!("pending future never resolves")
        }
    }

    /// Two concurrent enqueues for the same video page must not both pass the
    /// active check and insert — two runners would write one output file. A
    /// barrier releases every thread into `enqueue_classified` together, the
    /// moment a split check/insert critical section lets several through; the
    /// fixed code performs the check and the insert under one lock.
    ///
    /// Value: protects=the single db critical section around the active check
    /// and the insert; fails_when=the check and insert take the db lock
    /// separately (the barrier admits several threads past the check before
    /// any insert); why_new=the old rendezvous hook waited inside the very
    /// lock its peer needed, so it always timed out and pinned nothing;
    /// seam=none
    #[test]
    fn concurrent_enqueue_classified_admits_a_single_active_job() {
        let dir = tempfile::tempdir().unwrap();
        let save_dir = dir.path().join("videos");
        std::fs::create_dir_all(&save_dir).unwrap();
        let (manager, _rx) = test_manager(
            &save_dir,
            &dir.path().join("work"),
            Arc::new(ParkForeverDownloader),
        );

        for round in 0..16 {
            let video_id = format!("BV1race{round}");
            let barrier = Arc::new(std::sync::Barrier::new(4));
            let mut handles = Vec::new();
            for n in 0..4 {
                let manager = manager.clone();
                let barrier = barrier.clone();
                let video_id = video_id.clone();
                let mut job = sample_job(&format!("job-{round}-{n}"));
                job.video_id = video_id;
                handles.push(std::thread::spawn(move || {
                    barrier.wait();
                    manager.enqueue_classified(&mut job, false)
                }));
            }
            let kinds: Vec<EnqueueKind> = handles
                .into_iter()
                .map(|h| h.join().unwrap().unwrap())
                .collect();
            let enqueued = kinds
                .iter()
                .filter(|k| **k == EnqueueKind::Enqueued)
                .count();
            assert_eq!(
                enqueued, 1,
                "round {round}: exactly one enqueue may win the active slot: {kinds:?}"
            );
            let rows = manager
                .list()
                .unwrap()
                .into_iter()
                .filter(|j| j.video_id == video_id)
                .count();
            assert_eq!(
                rows, 1,
                "round {round}: check-then-insert must not insert two active rows"
            );
        }
    }

    // ---- pause / resume ----

    fn manager_for(
        dir: &Path,
        downloader: Arc<dyn Downloader>,
        stop_flags: StopFlags,
    ) -> DownloadManager {
        let db = Db::open_with_outcome(&dir.join("jobs.db")).unwrap().0;
        let (emitter, _rx) = ChannelProgressEmitter::new();
        DownloadManager::new_with_stop_flags(
            db,
            test_settings(dir),
            downloader,
            Arc::new(emitter),
            Arc::new(ChildRegistry::new()),
            dir.join("work"),
            stop_flags,
        )
        .unwrap()
    }

    struct CountingDownloader {
        runs: Arc<Mutex<Vec<String>>>,
        sleep_ms: u64,
        succeed: bool,
        scratch: tempfile::TempDir,
        park_first_run: bool,
    }

    impl CountingDownloader {
        fn new(sleep_ms: u64, succeed: bool) -> Self {
            Self {
                runs: Arc::new(Mutex::new(Vec::new())),
                sleep_ms,
                succeed,
                scratch: tempfile::tempdir().unwrap(),
                park_first_run: false,
            }
        }

        /// Park the first run forever (the future is dropped when the runner
        /// task is aborted) and apply `sleep_ms` only to later runs, so a
        /// pause oracle does not have to win a race against a short completion.
        fn parking_first_run(mut self) -> Self {
            self.park_first_run = true;
            self
        }
    }

    #[async_trait]
    impl Downloader for CountingDownloader {
        async fn run(
            &self,
            job: &DownloadJob,
            _token: u64,
            _on_progress: Box<dyn Fn(ProgressUpdate) + Send>,
        ) -> Result<PathBuf, String> {
            let nth_run = match self.runs.lock() {
                Ok(mut runs) => {
                    runs.push(job.id.clone());
                    runs.len()
                }
                Err(_) => 0,
            };
            if self.park_first_run && nth_run == 1 {
                std::future::pending::<()>().await;
            }
            if self.sleep_ms > 0 {
                sleep(Duration::from_millis(self.sleep_ms)).await;
            }
            if !self.succeed {
                return Err("mock failure".into());
            }
            let path = self.scratch.path().join(format!("{}.mp4", job.id));
            std::fs::write(&path, b"mock").map_err(|e| e.to_string())?;
            Ok(path)
        }
    }

    /// Holds the permit until the test releases it, then delivers like
    /// CountingDownloader. Stands in for the running download whose death is
    /// what frees the permit a queued job's runner is parked on, without
    /// needing a real child to kill.
    struct GatedDownloader {
        runs: Arc<Mutex<Vec<String>>>,
        release: Arc<tokio::sync::Notify>,
        scratch: tempfile::TempDir,
    }

    impl GatedDownloader {
        fn new() -> Self {
            Self {
                runs: Arc::new(Mutex::new(Vec::new())),
                release: Arc::new(tokio::sync::Notify::new()),
                scratch: tempfile::tempdir().unwrap(),
            }
        }
    }

    #[async_trait]
    impl Downloader for GatedDownloader {
        async fn run(
            &self,
            job: &DownloadJob,
            _token: u64,
            _on_progress: Box<dyn Fn(ProgressUpdate) + Send>,
        ) -> Result<PathBuf, String> {
            if let Ok(mut runs) = self.runs.lock() {
                runs.push(job.id.clone());
            }
            self.release.notified().await;
            let path = self.scratch.path().join(format!("{}.mp4", job.id));
            std::fs::write(&path, b"mock").map_err(|e| e.to_string())?;
            Ok(path)
        }
    }

    #[test]
    fn stop_disposition_covers_both_kinds() {
        assert_eq!(stop_disposition(None), None);
        assert_eq!(
            stop_disposition(Some(StopKind::Cancel)),
            Some(StopDisposition::MarkCancelled)
        );
        assert_eq!(
            stop_disposition(Some(StopKind::Pause)),
            Some(StopDisposition::ReturnSilently)
        );
    }

    #[tokio::test]
    async fn pause_pending_job_never_starts_the_downloader() {
        let dir = tempfile::tempdir().unwrap();
        // concurrency=1 (test_settings): job-a holds the only permit, so job-b
        // stays Pending while paused. This also pins the lock-order fix — the
        // paused row must survive job-b's runner waking up later.
        let downloader = Arc::new(CountingDownloader::new(400, true));
        let manager = manager_for(
            dir.path(),
            downloader.clone(),
            Arc::new(Mutex::new(HashMap::new())),
        );

        let mut a = sample_job("job-a");
        a.video_id = "BV1a".into();
        manager.enqueue(a, false).unwrap();
        let mut b = sample_job("job-b");
        b.video_id = "BV1b".into();
        manager.enqueue(b, false).unwrap();

        sleep(Duration::from_millis(80)).await;
        let paused = manager.pause("job-b").await.unwrap();
        assert_eq!(paused.status, JobStatus::Paused);

        wait_for_status(&manager, "job-a", JobStatus::Done).await;
        sleep(Duration::from_millis(120)).await;
        let jobs = manager.list().unwrap();
        let b_status = jobs
            .iter()
            .find(|j| j.id == "job-b")
            .map(|j| j.status.clone());
        assert_eq!(b_status, Some(JobStatus::Paused));
        let runs = downloader.runs.lock().unwrap().clone();
        assert!(
            !runs.contains(&"job-b".to_string()),
            "downloader ran for a paused job: {runs:?}"
        );
    }

    #[tokio::test]
    async fn pause_running_job_keeps_progress_and_workdir() {
        let dir = tempfile::tempdir().unwrap();
        // Park the first run: the pause oracle must not have to win a race
        // against the downloader's own failure (a loaded Windows runner once
        // let the 600ms Err land first, leaving Failed where the test asserts
        // Paused — the parking helper exists for exactly this).
        let downloader = Arc::new(CountingDownloader::new(600, false).parking_first_run());
        let manager = manager_for(dir.path(), downloader, Arc::new(Mutex::new(HashMap::new())));
        let mut job = sample_job("job-p");
        job.video_id = "BV1p".into();
        manager.enqueue(job, false).unwrap();
        wait_for_status(&manager, "job-p", JobStatus::Running).await;

        {
            let db = manager.db.lock().unwrap();
            let mut j = db.get_job("job-p").unwrap();
            j.progress = 0.42;
            db.update_job(&j).unwrap();
        }
        let work = fsutil::work_dir_for(&manager.work_root, "job-p");
        std::fs::create_dir_all(&work).unwrap();
        std::fs::write(work.join("demo.f30064.mp4.part"), b"x").unwrap();

        let paused = manager.pause("job-p").await.unwrap();
        assert_eq!(paused.status, JobStatus::Paused);
        assert_eq!(paused.progress, 0.42, "progress must survive a pause");
        assert!(paused.error.is_none(), "a pause is not a failure");
        assert!(
            work.join("demo.f30064.mp4.part").exists(),
            "the work dir (partial files) must be kept"
        );

        // Whatever abort-vs-error race plays out, the final state stays Paused.
        sleep(Duration::from_millis(200)).await;
        let jobs = manager.list().unwrap();
        let j = jobs.iter().find(|j| j.id == "job-p").unwrap();
        assert_eq!(j.status, JobStatus::Paused);
        assert!(j.error.is_none());
    }

    /// A pause that lands while a transport retry waits must go through the
    /// real manager and end the run Paused: the composed pause path must
    /// stop the runner mid-wait and the row must stay Paused. Individual
    /// guards are pinned at the downloader level (the wait's sliced stop
    /// poll has its own deterministic tests); this is the manager-level
    /// integration smoke for token retirement, abort, the row write and the
    /// shared child registry together.
    ///
    /// Value: protects=the manager⇄retry-wait seam end to end; fails_when=
    /// pause's runner-stop machinery breaks as a whole (neither the stop
    /// marker nor abort reaches the wait, so the retry budget exhausts and
    /// the row lands Failed with the transport hint) or a respawn leaks a
    /// child into the registry; why_new=the downloader-level tests write the
    /// stop flag directly, bypassing the manager; seam=none
    #[cfg(unix)]
    #[tokio::test]
    async fn pausing_during_the_retry_wait_ends_paused_without_a_respawn() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("fake-yt-dlp");
        // Transport-failing fake: records each spawn, publishes its pid,
        // and dies with the reported dead-node stderr.
        std::fs::write(
            &script,
            "#!/bin/sh\n\
             d=$(dirname \"$0\")\n\
             echo $$ > \"$d/child.pid\"\n\
             n=0\n\
             while [ -e \"$d/spawn-$n.done\" ]; do n=$((n+1)); done\n\
             : > \"$d/spawn-$n.done\"\n\
             printf 'ERROR: [download] Got error: [SSL: UNEXPECTED_EOF_WHILE_READING] EOF occurred in violation of protocol (_ssl.c:1082). Giving up after 3 retries\\n' >&2\n\
             exit 1\n",
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

        let children: DownloadChildren = Arc::new(ChildRegistry::new());
        let stop_flags: StopFlags = Arc::new(Mutex::new(HashMap::new()));
        let work_root = dir.path().join("work");
        let downloader = Arc::new(YtDlpDownloader::new(
            YtDlpConfig {
                yt_dlp_path: script,
                ffmpeg_path: None,
                deno_path: None,
            },
            work_root.clone(),
            None,
            Arc::clone(&children),
            Arc::clone(&stop_flags),
        ));
        let db = Db::open_with_outcome(&dir.path().join("jobs.db"))
            .unwrap()
            .0;
        let (emitter, _rx) = ChannelProgressEmitter::new();
        let manager = DownloadManager::new_with_stop_flags(
            db,
            test_settings(dir.path()),
            downloader,
            Arc::new(emitter),
            Arc::clone(&children),
            work_root,
            Arc::clone(&stop_flags),
        )
        .unwrap();
        manager
            .enqueue(sample_job("job-pause-retry"), false)
            .unwrap();

        // Wait until the first attempt has exited and been reaped (its pid
        // stops resolving): the retry wait is now running.
        let pid_file = dir.path().join("child.pid");
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            assert!(Instant::now() < deadline, "the fake yt-dlp never exited");
            if let Ok(text) = std::fs::read_to_string(&pid_file)
                && let Ok(pid) = text.trim().parse::<i32>()
                && unsafe { libc::kill(pid, 0) } != 0
            {
                break;
            }
            sleep(Duration::from_millis(10)).await;
        }
        manager.pause("job-pause-retry").await.unwrap();

        wait_for_status(&manager, "job-pause-retry", JobStatus::Paused).await;
        // The pause must win inside the retry wait: no second spawn happens
        // and no child lingers registered. The settle window must outlast
        // the retry backoff (~1s in ytdlp::RETRY_BACKOFF) — a shorter window
        // would pass while an illegal respawn is still pending behind it.
        sleep(Duration::from_millis(1300)).await;
        assert!(
            !dir.path().join("spawn-1.done").exists(),
            "a paused retry wait must not respawn the downloader"
        );
        assert!(
            children.lock().unwrap().is_empty(),
            "no child may stay registered after a pause"
        );
        let jobs = manager.list().unwrap();
        let job = jobs.iter().find(|j| j.id == "job-pause-retry").unwrap();
        assert_eq!(job.status, JobStatus::Paused);
        assert!(job.error.is_none(), "a pause is not a failure: {job:?}");
    }

    /// A progress tick is persisted and emitted only when it moves the bar
    /// at least PROGRESS_MIN_DELTA percent or PROGRESS_MIN_INTERVAL has
    /// passed since the last persisted tick: yt-dlp reports several lines a
    /// second and every one of them used to cost a full-row read+write under
    /// the db lock plus an IPC emit.
    ///
    /// Value: protects=should_persist_progress; fails_when=every tick hits
    /// the db (no bound at all); why_new=the hot path had no throttle;
    /// seam=none (pure decision function)
    #[test]
    fn progress_persistence_is_delta_or_time_bounded() {
        let t0 = std::time::Instant::now();
        // First tick always lands.
        assert!(should_persist_progress(None, 0.0, t0));
        // Below-delta, below-interval: suppressed.
        let t1 = t0 + std::time::Duration::from_millis(50);
        assert!(!should_persist_progress(Some((0.0, t0)), 0.2, t1));
        // Delta alone carries it.
        assert!(should_persist_progress(Some((0.0, t0)), 0.6, t1));
        // Interval alone carries it (keeps speed/eta fresh on a stall).
        let t2 = t0 + std::time::Duration::from_millis(600);
        assert!(should_persist_progress(Some((0.0, t0)), 0.1, t2));
    }

    /// The gate is wired into the live on_progress path, not just the pure
    /// function: a burst fired with no awaits between ticks (the interval
    /// arm out of play) must persist and emit exactly the first tick plus
    /// each >=0.5 step.
    ///
    /// Value: protects=run_job's on_progress gate wiring; fails_when=the
    /// call site drops the gate (every tick hits the db and the bridge);
    /// why_new=#268 pinned only the pure function; seam=mock progress burst
    #[tokio::test]
    async fn progress_burst_persists_only_gate_passing_ticks() {
        let dir = tempfile::tempdir().unwrap();
        // Non-zero script: the enqueue and start-section baseline emits both
        // carry progress 0.0, so the non-zero events are exactly the ticks
        // that passed the gate.
        let mock = Arc::new(MockDownloader::progress_burst(&[0.2, 0.3, 0.4, 0.9, 0.95]));
        let (manager, mut rx) = test_manager(
            dir.path(),
            &dir.path().join("work"),
            mock as Arc<dyn Downloader>,
        );
        let job = sample_job("job-burst");
        let id = job.id.clone();
        manager.enqueue(job, false).unwrap();
        wait_for_status(&manager, &id, JobStatus::Running).await;

        let mut percents: Vec<f64> = Vec::new();
        for _ in 0..300 {
            while let Ok(ev) = rx.try_recv() {
                assert_eq!(ev.id, id);
                if ev.progress > 1e-9 {
                    percents.push(ev.progress * 100.0);
                }
            }
            if percents.len() >= 2 {
                break;
            }
            sleep(Duration::from_millis(10)).await;
        }
        // Give any wrongly-emitted tick a beat to arrive.
        sleep(Duration::from_millis(120)).await;
        while let Ok(ev) = rx.try_recv() {
            if ev.progress > 1e-9 {
                percents.push(ev.progress * 100.0);
            }
        }
        assert_eq!(percents.len(), 2, "got: {percents:?}");
        assert!((percents[0] - 0.2).abs() < 1e-6);
        assert!((percents[1] - 0.9).abs() < 1e-6);

        manager.cancel(&id).await.unwrap();
    }

    #[tokio::test]
    async fn pause_error_path_never_marks_failed() {
        let dir = tempfile::tempdir().unwrap();
        let downloader = Arc::new(CountingDownloader::new(300, false));
        let manager = manager_for(dir.path(), downloader, Arc::new(Mutex::new(HashMap::new())));
        let mut job = sample_job("job-e");
        job.video_id = "BV1e".into();
        manager.enqueue(job, false).unwrap();
        wait_for_status(&manager, "job-e", JobStatus::Running).await;

        // Simulate the state pause() leaves WITHOUT aborting the runner, so the
        // downloader's Err actually reaches run_job's error handling.
        manager
            .stop_flags
            .lock()
            .unwrap()
            .insert("job-e".into(), StopKind::Pause);
        {
            let db = manager.db.lock().unwrap();
            let mut j = db.get_job("job-e").unwrap();
            j.status = JobStatus::Paused;
            db.update_job(&j).unwrap();
        }
        // A pause's error must leave the fragments alone: they are what 继续
        // resumes from.
        let work = fsutil::work_dir_for(&manager.work_root, "job-e");
        std::fs::create_dir_all(&work).unwrap();
        std::fs::write(work.join("demo.f30064.mp4.part"), b"x").unwrap();

        sleep(Duration::from_millis(500)).await;
        let jobs = manager.list().unwrap();
        let j = jobs.iter().find(|j| j.id == "job-e").unwrap();
        assert_eq!(
            j.status,
            JobStatus::Paused,
            "a downloader Err after pause must not fail the job"
        );
        assert!(j.error.is_none());
        assert!(
            work.join("demo.f30064.mp4.part").exists(),
            "a pause's error must keep the partial files resume needs"
        );
    }

    #[tokio::test]
    async fn resume_keeps_progress_and_reruns_the_downloader() {
        let dir = tempfile::tempdir().unwrap();
        // First run parks until the pause aborts it: a live 300ms run races CI
        // scheduling jitter (observed red on ubuntu-24.04, 2026-10-07), and the
        // race's outcome (completion beats pause) is intentional product
        // behavior this oracle should not wager on.
        let downloader = Arc::new(CountingDownloader::new(300, true).parking_first_run());
        let manager = manager_for(
            dir.path(),
            downloader.clone(),
            Arc::new(Mutex::new(HashMap::new())),
        );
        let mut job = sample_job("job-r");
        job.video_id = "BV1r".into();
        manager.enqueue(job, false).unwrap();
        wait_for_status(&manager, "job-r", JobStatus::Running).await;
        {
            let db = manager.db.lock().unwrap();
            let mut j = db.get_job("job-r").unwrap();
            j.progress = 0.37;
            db.update_job(&j).unwrap();
        }
        manager.pause("job-r").await.unwrap();

        let resumed = manager.resume("job-r").await.unwrap();
        assert_eq!(resumed.status, JobStatus::Pending);
        assert_eq!(resumed.progress, 0.37, "resume must not reset progress");
        assert!(resumed.error.is_none());

        wait_for_status(&manager, "job-r", JobStatus::Done).await;
        let runs = downloader.runs.lock().unwrap().clone();
        assert_eq!(runs, vec!["job-r".to_string(), "job-r".to_string()]);
    }

    #[tokio::test]
    async fn pause_and_resume_reject_terminal_and_missing_jobs() {
        let dir = tempfile::tempdir().unwrap();
        let manager = manager_for(
            dir.path(),
            Arc::new(CountingDownloader::new(0, true)),
            Arc::new(Mutex::new(HashMap::new())),
        );

        let mut done = sample_job("job-done");
        done.status = JobStatus::Done;
        manager.db.lock().unwrap().insert_job(&done).unwrap();
        // A finished job is returned unchanged (silent no-op), not an error —
        // the UI renders the "job already ended" toast from the returned status.
        let returned = manager.pause("job-done").await.unwrap();
        assert_eq!(returned.status, JobStatus::Done);
        let jobs = manager.list().unwrap();
        assert_eq!(
            jobs.iter().find(|j| j.id == "job-done").unwrap().status,
            JobStatus::Done,
            "a finished job must not be overwritten to Paused"
        );

        let mut failed = sample_job("job-f");
        failed.status = JobStatus::Failed;
        failed.error = Some("原始错误".into());
        manager.db.lock().unwrap().insert_job(&failed).unwrap();
        let returned = manager.pause("job-f").await.unwrap();
        assert_eq!(returned.status, JobStatus::Failed);
        let jobs = manager.list().unwrap();
        let j = jobs.iter().find(|j| j.id == "job-f").unwrap();
        assert_eq!(j.status, JobStatus::Failed);
        assert_eq!(j.error.as_deref(), Some("原始错误"), "error must survive");

        // Double-pausing an already-paused job stays an error (the intended
        // backstop for a stale double click).
        let mut paused = sample_job("job-p2");
        paused.video_id = "BV1p2".into();
        paused.status = JobStatus::Paused;
        manager.db.lock().unwrap().insert_job(&paused).unwrap();
        let err = manager.pause("job-p2").await.unwrap_err().to_string();
        assert!(err.contains("只能暂停"), "unexpected: {err}");

        let err = manager.resume("job-done").await.unwrap_err().to_string();
        assert!(err.contains("只能继续"), "unexpected: {err}");
        let err = manager.pause("ghost").await.unwrap_err().to_string();
        assert!(err.contains("该任务已不存在"), "unexpected: {err}");
        let err = manager.resume("ghost").await.unwrap_err().to_string();
        assert!(err.contains("该任务已不存在"), "unexpected: {err}");
    }

    #[tokio::test]
    async fn delete_paused_removes_row_workdir_and_flag() {
        let dir = tempfile::tempdir().unwrap();
        let flags: StopFlags = Arc::new(Mutex::new(HashMap::new()));
        let manager = manager_for(
            dir.path(),
            Arc::new(CountingDownloader::new(0, true)),
            flags.clone(),
        );

        let mut job = sample_job("job-del");
        job.status = JobStatus::Paused;
        manager.db.lock().unwrap().insert_job(&job).unwrap();
        let work = fsutil::work_dir_for(&manager.work_root, "job-del");
        std::fs::create_dir_all(&work).unwrap();
        std::fs::write(work.join("demo.f30064.mp4.part"), b"x").unwrap();
        flags
            .lock()
            .unwrap()
            .insert("job-del".into(), StopKind::Pause);

        manager.delete("job-del", false).await.unwrap();
        assert!(
            manager
                .db
                .lock()
                .unwrap()
                .find_job("job-del")
                .unwrap()
                .is_none(),
            "row must be deleted"
        );
        assert!(!work.exists(), "paused work dir must be removed on delete");
        assert!(
            stop_kind_of(&flags, "job-del").is_none(),
            "the stop flag entry must be cleared"
        );
    }

    #[tokio::test]
    async fn cancel_all_includes_paused() {
        let dir = tempfile::tempdir().unwrap();
        let manager = manager_for(
            dir.path(),
            Arc::new(CountingDownloader::new(0, true)),
            Arc::new(Mutex::new(HashMap::new())),
        );
        for (id, status) in [
            ("job-1", JobStatus::Pending),
            ("job-2", JobStatus::Running),
            ("job-3", JobStatus::Paused),
        ] {
            let mut job = sample_job(id);
            job.video_id = format!("BV1{id}");
            job.status = status;
            manager.db.lock().unwrap().insert_job(&job).unwrap();
        }

        let result = manager.cancel_all().await.unwrap();
        assert_eq!(result.cancelled, 3, "errors: {:?}", result.errors);
        assert!(result.errors.is_empty());
        for job in manager.list().unwrap() {
            assert_eq!(
                job.status,
                JobStatus::Failed,
                "job {} not cancelled",
                job.id
            );
        }
    }

    #[tokio::test]
    async fn paused_job_still_blocks_duplicate_enqueue() {
        let dir = tempfile::tempdir().unwrap();
        let manager = manager_for(
            dir.path(),
            Arc::new(CountingDownloader::new(0, true)),
            Arc::new(Mutex::new(HashMap::new())),
        );
        let mut active = sample_job("job-held");
        active.video_id = "BV1held".into();
        active.status = JobStatus::Paused;
        manager.db.lock().unwrap().insert_job(&active).unwrap();

        let mut dup = sample_job("job-dup2");
        dup.video_id = "BV1held".into();
        assert_eq!(
            manager.enqueue_classified(&mut dup, false).unwrap(),
            EnqueueKind::DuplicateActive,
            "a paused job must still hold the active slot"
        );
    }

    #[tokio::test]
    async fn retry_clears_stop_flags() {
        let dir = tempfile::tempdir().unwrap();
        let flags: StopFlags = Arc::new(Mutex::new(HashMap::new()));
        let manager = manager_for(
            dir.path(),
            Arc::new(CountingDownloader::new(0, true)),
            flags.clone(),
        );
        let mut job = sample_job("job-rt");
        job.status = JobStatus::Failed;
        manager.db.lock().unwrap().insert_job(&job).unwrap();
        flags
            .lock()
            .unwrap()
            .insert("job-rt".into(), StopKind::Cancel);

        manager.retry("job-rt").unwrap();
        assert!(
            stop_kind_of(&flags, "job-rt").is_none(),
            "retry must clear the stop flag (else the new runner exits instantly)"
        );
    }

    /// A cancel that can never reach the runner Err dispatch — unknown id or an
    /// already-Done row — must retire its marker instead of leaking it.
    #[tokio::test]
    async fn cancel_of_unknown_or_finished_job_leaves_no_stop_marker() {
        let dir = tempfile::tempdir().unwrap();
        let flags: StopFlags = Arc::new(Mutex::new(HashMap::new()));
        let manager = manager_for(
            dir.path(),
            Arc::new(CountingDownloader::new(0, true)),
            flags.clone(),
        );

        assert!(manager.cancel("ghost").await.is_err());
        assert!(
            stop_kind_of(&flags, "ghost").is_none(),
            "a failed cancel must not leak its marker"
        );

        let mut done = sample_job("job-done-cancel");
        done.status = JobStatus::Done;
        manager.db.lock().unwrap().insert_job(&done).unwrap();
        manager.cancel("job-done-cancel").await.unwrap();
        assert!(
            stop_kind_of(&flags, "job-done-cancel").is_none(),
            "a no-op cancel on a done row must not leak its marker"
        );
    }

    /// A relaunch must not leave zombie rows: interrupted runs and queued
    /// pendings come back as paused with their progress kept, and only those
    /// two statuses flip.
    ///
    /// Value: protects=the startup reconciliation build_app_state runs, and its
    /// status filter; fails_when=mark_running_and_pending_as_paused widens or
    /// narrows its WHERE (paused/done rows flipped, or running/pending rows
    /// left behind); why_new=quit-while-running left a frozen running row and
    /// quit-while-pending a forever-waiting one, neither covered; seam=none
    #[test]
    fn reconcile_interrupted_runs_turns_running_and_pending_into_paused() {
        let dir = tempfile::tempdir().unwrap();
        let (manager, _rx) = test_manager(
            dir.path(),
            &dir.path().join("work"),
            Arc::new(MockDownloader::slow_success(50)) as Arc<dyn Downloader>,
        );
        for (id, status, progress) in [
            ("run-1", JobStatus::Running, 0.42),
            ("pending-1", JobStatus::Pending, 0.0),
            ("paused-1", JobStatus::Paused, 0.3),
            ("done-1", JobStatus::Done, 1.0),
        ] {
            let mut job = sample_job(id);
            job.status = status;
            job.progress = progress;
            manager.db.lock().unwrap().insert_job(&job).unwrap();
        }

        assert_eq!(manager.reconcile_interrupted_runs().unwrap(), 2);

        let jobs = manager.list().unwrap();
        let by_id = |id: &str| jobs.iter().find(|j| j.id == id).unwrap();
        let run = by_id("run-1");
        assert_eq!(run.status, JobStatus::Paused);
        assert!(
            (run.progress - 0.42).abs() < f64::EPSILON,
            "progress must survive the interrupted-to-paused flip"
        );
        // A pending row lost its queued runner to the restart too; it must be
        // resumable, not a forever-waiting zombie.
        assert_eq!(by_id("pending-1").status, JobStatus::Paused);
        assert_eq!(by_id("paused-1").status, JobStatus::Paused);
        assert_eq!(by_id("done-1").status, JobStatus::Done);
    }

    /// App exit must take the whole download process group down with it.
    ///
    /// Value: protects=shutdown_for_exit's kill half on the verb production
    /// calls, and its registry walk; fails_when=the walk is a no-op or misses
    /// an id — the spawned child survives and the registry stays populated;
    /// why_new=exit-time teardown had no coverage; seam=none
    #[cfg(unix)]
    #[tokio::test]
    async fn exit_teardown_empties_the_registry_and_kills_the_tree() {
        let dir = tempfile::tempdir().unwrap();
        let (manager, _rx) = test_manager(
            dir.path(),
            &dir.path().join("work"),
            Arc::new(MockDownloader::slow_success(50)) as Arc<dyn Downloader>,
        );

        let mut cmd = tokio::process::Command::new("sleep");
        cmd.arg("30");
        cmd.process_group(0);
        let child = cmd.spawn().unwrap();
        let pid = child.id().unwrap() as i32;
        manager.children.lock().unwrap().insert(
            "job-exit".into(),
            crate::ytdlp::RegisteredChild { token: 1, child },
        );

        manager.shutdown_for_exit();
        assert!(manager.children.lock().unwrap().is_empty());

        let mut dead = false;
        let deadline = Instant::now() + Duration::from_secs(30);
        while Instant::now() < deadline {
            if unsafe { libc::kill(pid, 0) } != 0 {
                dead = true;
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
        assert!(dead, "the spawned download child must not outlive the app");
    }

    /// The exit sweep cannot see a child already taken off the registry for
    /// an async kill, and the process ends without waiting for the blocking
    /// pool: the kill in its stop-settle window must finish (its group
    /// SIGKILL lands) before kill_all_children returns, or the group it
    /// stopped would stay frozen forever.
    ///
    /// Value: protects=kill_all_children's bounded wait on in-flight kills;
    /// fails_when=the wait is missing (kill_all_children returns while the
    /// child of an in-flight kill is still alive); why_new=the stop-settle
    /// wait widened the take-then-kill window to tens of milliseconds;
    /// seam=none
    #[cfg(unix)]
    #[tokio::test]
    async fn kill_all_children_waits_for_a_kill_already_taken_off_the_registry() {
        let dir = tempfile::tempdir().unwrap();
        let (manager, _rx) = test_manager(
            dir.path(),
            &dir.path().join("work"),
            Arc::new(MockDownloader::slow_success(50)) as Arc<dyn Downloader>,
        );

        let mut cmd = tokio::process::Command::new("sleep");
        cmd.arg("30");
        cmd.process_group(0);
        cmd.kill_on_drop(true);
        let child = cmd.spawn().unwrap();
        let pid = child.id().unwrap();
        manager.children.lock().unwrap().insert(
            "job-in-flight".into(),
            crate::ytdlp::RegisteredChild { token: 1, child },
        );

        let killing = tokio::spawn({
            let children = Arc::clone(&manager.children);
            async move { crate::ytdlp::kill_download(&children, "job-in-flight").await }
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while !manager.children.lock().unwrap().is_empty() {
            assert!(
                Instant::now() < deadline,
                "the kill never took the child off the registry"
            );
            sleep(Duration::from_millis(2)).await;
        }

        manager.kill_all_children();

        // kill_all_children waited for the in-flight kill, so the group
        // SIGKILL landed before it returned: the child is already dead even
        // though the kill task has not been awaited.
        let state = tokio::process::Command::new("ps")
            .args(["-o", "stat=", "-p", &pid.to_string()])
            .output()
            .await
            .unwrap();
        let stat = String::from_utf8_lossy(&state.stdout).trim().to_string();
        assert!(
            stat.is_empty() || stat.starts_with('Z'),
            "kill_all_children returned before the in-flight kill's SIGKILL landed; child stat: {stat:?}"
        );
        assert_eq!(
            killing.await.unwrap(),
            crate::ytdlp::KillOutcome::TreeKillLanded
        );
    }

    /// The fixture both exit-teardown tests need: concurrency=1
    /// (test_settings), so job-a holds the only permit and job-b queues behind
    /// it with a runner of its own parked on the semaphore.
    async fn exit_teardown_fixture() -> (tempfile::TempDir, Arc<GatedDownloader>, DownloadManager) {
        let dir = tempfile::tempdir().unwrap();
        let downloader = Arc::new(GatedDownloader::new());
        let manager = manager_for(
            dir.path(),
            downloader.clone(),
            Arc::new(Mutex::new(HashMap::new())),
        );
        let mut a = sample_job("job-a");
        a.video_id = "BV1a".into();
        manager.enqueue(a, false).unwrap();
        let mut b = sample_job("job-b");
        b.video_id = "BV1b".into();
        manager.enqueue(b, false).unwrap();
        wait_for_status(&manager, "job-a", JobStatus::Running).await;
        (dir, downloader, manager)
    }

    /// Exit teardown must abandon the runners too. Killing the running download
    /// is what frees the permit a queued job's runner is parked on, and that
    /// runner would wake, read its row as still Pending, and start a download
    /// the exit path has no teardown left to kill.
    ///
    /// Value: protects=shutdown_for_exit's abandon half (the window between
    /// RunEvent::Exit's kill and the process actually ending);
    /// fails_when=shutdown_for_exit kills children only — job-b's parked runner
    /// wakes on job-a's freed permit and reaches the downloader;
    /// why_new=the exit test covers a live child and the pause test covers a
    /// row-driven standdown, but never the permit a teardown itself frees;
    /// seam=none
    ///
    /// This asserts on the downloader rather than on rows, and that is the
    /// point: the release below can arrive before job-a parks, and then it is
    /// stored, so job-a runs to completion inside the poll that reaches it —
    /// cancellation only lands at an await, so a runner already inside a
    /// synchronous stretch survives the abort and writes its row. job-b's park
    /// on the semaphore is a real await, so what the teardown decided about it
    /// is what this reads.
    #[tokio::test]
    async fn exit_teardown_abandons_a_runner_parked_on_the_semaphore() {
        let (_dir, downloader, manager) = exit_teardown_fixture().await;

        manager.shutdown_for_exit();
        // In production the kill frees the permit; here the release does, so a
        // runner the teardown left behind is offered the wake either way.
        downloader.release.notify_one();
        sleep(Duration::from_millis(300)).await;

        let runs = downloader.runs.lock().unwrap().clone();
        assert!(
            !runs.contains(&"job-b".to_string()),
            "a parked runner started a download after the exit teardown: {runs:?}"
        );
    }

    /// The teardown is also a latch, pinned deterministically here: a runner
    /// spawned after `shutdown_for_exit` must never reach the downloader,
    /// however late its abort lands. This is the parked-runner wake the
    /// sibling test can only observe through timing — the flake it carries.
    ///
    /// Value: protects=the abandoned latch checked right after the permit;
    /// fails_when=the wake proceeds into a download after the teardown
    /// (abort delivery lost the race against the freed permit — the
    /// teardown flake the sibling test observes on windows and macos);
    /// why_new=abort_runners only schedules cancellation, so a permit freed
    /// by kill_all_children can reach an aborted-but-still-running task
    /// first; seam=none
    #[tokio::test]
    async fn exit_teardown_makes_a_later_runner_inert() {
        let (_dir, downloader, manager) = exit_teardown_fixture().await;

        manager.shutdown_for_exit();
        // A fresh runner over the untouched row stands in for every wake the
        // teardown can still deliver: with the latch it retires on sight.
        manager.spawn_runner("job-b".to_string());
        sleep(Duration::from_millis(300)).await;

        // By id, not by count: the fixture's own job-a runner can still be
        // between its Running write and its downloader entry (no await in
        // between), so it may legitimately record itself after any baseline
        // sampled here — the windows CI run proved the count raced exactly
        // that window.
        assert!(
            !downloader
                .runs
                .lock()
                .unwrap()
                .contains(&"job-b".to_string()),
            "a runner spawned after the teardown must never reach the downloader"
        );
    }

    /// The teardown writes no rows: the next launch's recovery owns the
    /// transition, so a quit lands the same way a crash does.
    ///
    /// Value: protects=shutdown_for_exit leaving every row untouched;
    /// fails_when=the teardown starts writing rows (pausing, failing or
    /// reconciling them) — a quit would then land differently from a crash, and
    /// job-b would learn about the permit job-a's cancellation frees;
    /// why_new=nothing asserted the teardown's silence about rows; seam=none
    ///
    /// Nothing is released here, so no runner has a wake to complete on and the
    /// row assertions cannot race the scheduling described above.
    #[tokio::test]
    async fn exit_teardown_leaves_the_rows_alone() {
        let (_dir, _downloader, manager) = exit_teardown_fixture().await;

        manager.shutdown_for_exit();
        sleep(Duration::from_millis(300)).await;

        let jobs = manager.list().unwrap();
        let status = |id: &str| jobs.iter().find(|j| j.id == id).map(|j| j.status.clone());
        assert_eq!(
            status("job-a"),
            Some(JobStatus::Running),
            "the running row belongs to the next launch's recovery"
        );
        assert_eq!(
            status("job-b"),
            Some(JobStatus::Pending),
            "the queued row belongs to the next launch's recovery"
        );
    }

    /// A merge killed mid-flight leaves yt-dlp's `….temp.<ext>` writer file
    /// behind; the recovery shortcut must re-run instead of delivering it.
    ///
    /// Value: protects=the `.temp.` exclusion that stops a half-merged file
    /// from being relocated to the save dir as a finished download (the 0.4.0
    /// macOS class bug); fails_when=find_work_product accepts `….temp.<ext>`
    /// again — the temp file is then relocated and the downloader never runs;
    /// why_new=existing tests cover a fragment-only leftover and a normal
    /// product, but never the in-flight merge file;
    /// seam=none
    #[tokio::test]
    async fn retry_reruns_when_leftover_is_only_an_inflight_temp_file() {
        let dir = tempfile::tempdir().unwrap();
        let work_root = dir.path().join("download-work");
        let save_dir = dir.path().join("videos");
        std::fs::create_dir_all(&save_dir).unwrap();

        let job_id = "job-temp-merge";
        let work = fsutil::work_dir_for(&work_root, job_id);
        std::fs::create_dir_all(&work).unwrap();
        // What a pause during the ffmpeg merge leaves: `<final>.temp.<ext>`,
        // half-written. Only ffmpeg's rename makes it a real product.
        std::fs::write(work.join("demo.temp.mp4"), b"half-merged").unwrap();

        let called = Arc::new(AtomicBool::new(false));
        struct TempMergeRetryMock {
            called: Arc<AtomicBool>,
            scratch: tempfile::TempDir,
        }
        #[async_trait]
        impl Downloader for TempMergeRetryMock {
            async fn run(
                &self,
                _job: &DownloadJob,
                _token: u64,
                _on_progress: Box<dyn Fn(ProgressUpdate) + Send>,
            ) -> Result<PathBuf, String> {
                self.called.store(true, Ordering::SeqCst);
                let path = self.scratch.path().join("demo.mp4");
                std::fs::write(&path, b"complete").map_err(|e| e.to_string())?;
                Ok(path)
            }
        }

        let db = Db::open_with_outcome(&save_dir.join("jobs.db")).unwrap().0;
        let mut failed = sample_job(job_id);
        failed.status = JobStatus::Failed;
        failed.error = Some("用户暂停下载".into());
        db.insert_job(&failed).unwrap();

        let (emitter, _rx) = ChannelProgressEmitter::new();
        let manager = DownloadManager::new(
            db,
            test_settings(&save_dir),
            Arc::new(TempMergeRetryMock {
                called: Arc::clone(&called),
                scratch: tempfile::tempdir().unwrap(),
            }) as Arc<dyn Downloader>,
            Arc::new(emitter),
            Arc::new(ChildRegistry::new()),
            work_root.clone(),
        )
        .unwrap();

        manager.retry(job_id).unwrap();
        wait_for_status(&manager, job_id, JobStatus::Done).await;

        assert!(
            called.load(Ordering::SeqCst),
            "an in-flight merge file must be re-downloaded, not relocated"
        );
        assert!(
            !save_dir.join("demo.temp.mp4").exists(),
            "the half-merged temp file must never reach the save dir"
        );
        assert_eq!(
            std::fs::read(save_dir.join("demo.mp4")).unwrap(),
            b"complete"
        );
        assert!(!work_root.join(job_id).exists());
    }

    /// A candidate product sitting next to stream fragments (a `-k` config, or
    /// a killed merge) must be re-run, not relocated. The fragment is left
    /// empty on purpose: find_work_product skips empty files, so the stale
    /// product is picked deterministically and the has_fragment_leftovers
    /// filter is the only check that can block the relocation (a non-empty
    /// fragment could be picked first by read_dir order, in which case the
    /// fragment-infix check in looks_unmerged would mask this filter).
    ///
    /// Value: protects=the has_fragment_leftovers coexist filter in run_job;
    /// fails_when=that filter is dropped — the stale demo.mp4 is relocated as
    /// a finished download and the downloader never runs; why_new=existing
    /// tests cover a fragment-only leftover and a product-only leftover, but
    /// never a product coexisting with fragments; seam=none
    #[tokio::test]
    async fn retry_reruns_when_product_coexists_with_fragments() {
        let dir = tempfile::tempdir().unwrap();
        let work_root = dir.path().join("download-work");
        let save_dir = dir.path().join("videos");
        std::fs::create_dir_all(&save_dir).unwrap();

        let job_id = "job-product-plus-fragments";
        let work = fsutil::work_dir_for(&work_root, job_id);
        std::fs::create_dir_all(&work).unwrap();
        std::fs::write(work.join("demo.mp4"), b"stale-product").unwrap();
        std::fs::write(work.join("demo.f30016.mp4"), b"").unwrap();

        let called = Arc::new(AtomicBool::new(false));
        struct ProductFragmentRetryMock {
            called: Arc<AtomicBool>,
            scratch: tempfile::TempDir,
        }
        #[async_trait]
        impl Downloader for ProductFragmentRetryMock {
            async fn run(
                &self,
                _job: &DownloadJob,
                _token: u64,
                _on_progress: Box<dyn Fn(ProgressUpdate) + Send>,
            ) -> Result<PathBuf, String> {
                self.called.store(true, Ordering::SeqCst);
                let path = self.scratch.path().join("demo.mp4");
                std::fs::write(&path, b"complete").map_err(|e| e.to_string())?;
                Ok(path)
            }
        }

        let db = Db::open_with_outcome(&save_dir.join("jobs.db")).unwrap().0;
        let mut failed = sample_job(job_id);
        failed.status = JobStatus::Failed;
        failed.error = Some("用户暂停下载".into());
        db.insert_job(&failed).unwrap();

        let (emitter, _rx) = ChannelProgressEmitter::new();
        let manager = DownloadManager::new(
            db,
            test_settings(&save_dir),
            Arc::new(ProductFragmentRetryMock {
                called: Arc::clone(&called),
                scratch: tempfile::tempdir().unwrap(),
            }) as Arc<dyn Downloader>,
            Arc::new(emitter),
            Arc::new(ChildRegistry::new()),
            work_root.clone(),
        )
        .unwrap();

        manager.retry(job_id).unwrap();
        wait_for_status(&manager, job_id, JobStatus::Done).await;

        assert!(
            called.load(Ordering::SeqCst),
            "a product coexisting with fragments must be re-downloaded, not relocated"
        );
        assert_eq!(
            std::fs::read(save_dir.join("demo.mp4")).unwrap(),
            b"complete",
            "the stale work-dir product must never be delivered"
        );
        assert!(!save_dir.join("demo.f30016.mp4").exists());
        assert!(!work_root.join(job_id).exists());
    }

    /// A resume must reuse the exact output name the paused run was writing.
    /// A `%(timestamp>…)s`-style token is baked once and persisted with the
    /// Running write; re-baking on resume would rename the target and restart
    /// the download instead of continuing the .part files.
    ///
    /// Value: protects=the baked-template persistence in run_job (resume and
    /// retry target the same work-dir names); fails_when=the bake result is
    /// not persisted — the mock receives the raw token on the first run, and a
    /// resume re-bakes different bytes (the 1.1s gap forces a new second);
    /// why_new=every other test template is token-free, while timestamp
    /// templates are a supported, user-visible settings shape; seam=none
    #[tokio::test]
    async fn resume_reuses_the_baked_output_template() {
        let dir = tempfile::tempdir().unwrap();
        let seen: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        struct TemplateCapturingDownloader {
            seen: Arc<Mutex<Vec<String>>>,
        }
        #[async_trait]
        impl Downloader for TemplateCapturingDownloader {
            async fn run(
                &self,
                job: &DownloadJob,
                _token: u64,
                _on_progress: Box<dyn Fn(ProgressUpdate) + Send>,
            ) -> Result<PathBuf, String> {
                if let Ok(mut seen) = self.seen.lock() {
                    seen.push(job.output_template.clone());
                }
                sleep(Duration::from_millis(5000)).await;
                Err("unreachable".into())
            }
        }

        let manager = manager_for(
            dir.path(),
            Arc::new(TemplateCapturingDownloader {
                seen: Arc::clone(&seen),
            }),
            Arc::new(Mutex::new(HashMap::new())),
        );

        let job_id = "job-token-template";
        let mut job = sample_job(job_id);
        job.output_template = "%(timestamp>%Y-%m-%dT%H-%M-%S)s_demo [%(id)s].%(ext)s".into();
        manager.enqueue(job, false).unwrap();
        wait_for_status(&manager, job_id, JobStatus::Running).await;

        let deadline = Instant::now() + Duration::from_secs(30);
        while Instant::now() < deadline {
            if !seen.lock().unwrap().is_empty() {
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
        manager.pause(job_id).await.unwrap();

        // Cross a wall-clock second so any re-bake at resume produces different bytes.
        sleep(Duration::from_millis(1100)).await;
        manager.resume(job_id).await.unwrap();
        let deadline = Instant::now() + Duration::from_secs(30);
        while Instant::now() < deadline {
            if seen.lock().unwrap().len() >= 2 {
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }

        let seen = seen.lock().unwrap().clone();
        assert_eq!(seen.len(), 2, "the resume must re-run the downloader");
        assert!(
            !seen[0].contains("timestamp"),
            "the token must be baked before the downloader sees it: {}",
            seen[0]
        );
        assert_eq!(
            seen[0], seen[1],
            "resume must reuse the baked name from the paused run"
        );
        let jobs = manager.list().unwrap();
        let row = jobs.iter().find(|j| j.id == job_id).unwrap();
        assert_eq!(
            row.output_template, seen[0],
            "the baked template must be persisted on the job row"
        );
    }

    /// why_new=every other test template is ASCII-only, while CJK templates
    /// are a supported, user-visible settings shape whose bytes a byte-wise
    /// bake would turn into Latin-1 mojibake; seam=none
    #[tokio::test]
    async fn resume_keeps_a_non_ascii_template_intact() {
        let dir = tempfile::tempdir().unwrap();
        let seen: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        struct TemplateCapturingDownloader {
            seen: Arc<Mutex<Vec<String>>>,
        }
        #[async_trait]
        impl Downloader for TemplateCapturingDownloader {
            async fn run(
                &self,
                job: &DownloadJob,
                _token: u64,
                _on_progress: Box<dyn Fn(ProgressUpdate) + Send>,
            ) -> Result<PathBuf, String> {
                if let Ok(mut seen) = self.seen.lock() {
                    seen.push(job.output_template.clone());
                }
                sleep(Duration::from_millis(5000)).await;
                Err("unreachable".into())
            }
        }

        let manager = manager_for(
            dir.path(),
            Arc::new(TemplateCapturingDownloader {
                seen: Arc::clone(&seen),
            }),
            Arc::new(Mutex::new(HashMap::new())),
        );

        let job_id = "job-cjk-template";
        let template = "【%(uploader)s】%(title)s.%(ext)s";
        let mut job = sample_job(job_id);
        job.output_template = template.into();
        manager.enqueue(job, false).unwrap();
        wait_for_status(&manager, job_id, JobStatus::Running).await;

        let deadline = Instant::now() + Duration::from_secs(30);
        while Instant::now() < deadline {
            if !seen.lock().unwrap().is_empty() {
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
        manager.pause(job_id).await.unwrap();
        // No clock crossing here: for a CJK template the resume drift under
        // the old bake came from re-encoding mojibake, not from the clock.
        manager.resume(job_id).await.unwrap();
        let deadline = Instant::now() + Duration::from_secs(30);
        while Instant::now() < deadline {
            if seen.lock().unwrap().len() >= 2 {
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }

        let seen = seen.lock().unwrap().clone();
        assert_eq!(seen.len(), 2, "the resume must re-run the downloader");
        assert_eq!(
            seen[0], template,
            "the first run must see the template with its non-ASCII bytes intact"
        );
        assert_eq!(
            seen[1], seen[0],
            "resume must not re-encode the template into mojibake"
        );
        let jobs = manager.list().unwrap();
        let row = jobs.iter().find(|j| j.id == job_id).unwrap();
        assert_eq!(
            row.output_template, template,
            "the job row must persist the template with its non-ASCII bytes intact"
        );
    }

    /// Queue-level pause/resume: pause_all covers exactly Pending|Running and
    /// resume_all covers exactly Paused; counts reflect actual changes.
    ///
    /// Value: protects=the header buttons' contract — which rows each bulk
    /// action may touch and what count is reported; fails_when=pause_all drops
    /// a state or double-counts an already-paused row, or resume_all resumes/
    /// counts the wrong set; why_new=cancel_all has a test but the two new
    /// bulk methods have none; seam=none
    #[tokio::test]
    async fn pause_all_and_resume_all_count_only_actual_changes() {
        fn status_of(jobs: &[DownloadJob], id: &str) -> JobStatus {
            jobs.iter().find(|j| j.id == id).unwrap().status.clone()
        }

        let dir = tempfile::tempdir().unwrap();
        let manager = manager_for(
            dir.path(),
            Arc::new(CountingDownloader::new(0, true)),
            Arc::new(Mutex::new(HashMap::new())),
        );
        for (id, status) in [
            ("job-open", JobStatus::Pending),
            ("job-held", JobStatus::Paused),
            ("job-done", JobStatus::Done),
            ("job-failed", JobStatus::Failed),
        ] {
            let mut job = sample_job(id);
            job.video_id = format!("BV{id}");
            job.status = status;
            manager.db.lock().unwrap().insert_job(&job).unwrap();
        }

        let paused = manager.pause_all().await.unwrap();
        assert!(paused.errors.is_empty(), "errors: {:?}", paused.errors);
        assert_eq!(
            paused.paused, 1,
            "only the pending row changed; an already-paused row is not re-counted"
        );
        let jobs = manager.list().unwrap();
        assert_eq!(status_of(&jobs, "job-open"), JobStatus::Paused);
        assert_eq!(status_of(&jobs, "job-held"), JobStatus::Paused);
        assert_eq!(status_of(&jobs, "job-done"), JobStatus::Done);
        assert_eq!(status_of(&jobs, "job-failed"), JobStatus::Failed);

        let resumed = manager.resume_all().await.unwrap();
        assert!(resumed.errors.is_empty(), "errors: {:?}", resumed.errors);
        assert_eq!(resumed.resumed, 2, "both paused rows must resume");
        // Resumed rows re-enter the pipeline and complete.
        wait_for_status(&manager, "job-open", JobStatus::Done).await;
        wait_for_status(&manager, "job-held", JobStatus::Done).await;
    }

    /// A stop flag landing after the runner's early checks but before it
    /// writes Running must not leave a zombie Running row (no process, no
    /// runner) behind. The runner is parked on the settings lock `run_job`
    /// takes for effective_save_dir(); the pause flag is set in that window, with the
    /// row deliberately still Pending — exactly the interleaving pause()'s
    /// flag-set / DB-write split can produce.
    ///
    /// Value: protects=the in-critical-section stop re-check that keeps a
    /// paused row out of "downloading"; fails_when=the re-check is dropped — the
    /// runner writes Running even though a stop flag is set, and the row stays
    /// Running with nothing behind it; why_new=pause_pending_job_never_starts
    /// _the_downloader aborts the runner, so no test exercises the
    /// critical-section write path under a racing flag; seam=none
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn pause_flag_racing_runner_start_never_writes_running() {
        let dir = tempfile::tempdir().unwrap();
        let downloader = Arc::new(CountingDownloader::new(0, true));
        let manager = manager_for(
            dir.path(),
            downloader.clone(),
            Arc::new(Mutex::new(HashMap::new())),
        );

        let mut job = sample_job("job-race");
        job.video_id = "BV1race".into();
        manager.db.lock().unwrap().insert_job(&job).unwrap();

        // Park the runner before the "write Running" critical section.
        let settings_guard = manager.settings.lock().unwrap();
        manager.spawn_runner("job-race".to_string());
        std::thread::sleep(Duration::from_millis(150));

        manager
            .stop_flags
            .lock()
            .unwrap()
            .insert("job-race".into(), StopKind::Pause);
        drop(settings_guard);
        sleep(Duration::from_millis(200)).await;

        let jobs = manager.list().unwrap();
        let j = jobs.iter().find(|j| j.id == "job-race").unwrap();
        assert_eq!(
            j.status,
            JobStatus::Pending,
            "the runner must not write Running once a stop flag is set"
        );
        assert!(
            !downloader
                .runs
                .lock()
                .unwrap()
                .contains(&"job-race".to_string()),
            "the downloader must never start for the stopped job"
        );
    }

    /// Value: protects=the terminal-state re-read in pause() — a download that
    /// finishes mid-kill must stay Done and its Pause marker must be dropped;
    /// fails_when=the locked re-read writes Paused unconditionally or skips the
    /// marker cleanup; why_new=existing tests only hit the early guard, never
    /// this locked branch; seam=none
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn pause_never_overwrites_a_job_that_finished_mid_kill() {
        let dir = tempfile::tempdir().unwrap();
        let flags: StopFlags = Arc::new(Mutex::new(HashMap::new()));
        let manager = manager_for(
            dir.path(),
            Arc::new(CountingDownloader::new(0, true)),
            flags.clone(),
        );

        let mut job = sample_job("job-race-done");
        job.video_id = "BV1race".into();
        job.status = JobStatus::Running;
        manager.db.lock().unwrap().insert_job(&job).unwrap();

        // Park pause() at kill_download by holding the children lock: the Pause
        // marker appearing proves the preliminary read already passed, so the
        // interleaving is deterministic — no sleeps guessing at a race window.
        let children_guard = manager.children.lock().unwrap();
        let paused_manager = manager.clone();
        let rt = tokio::runtime::Handle::current();
        let handle = std::thread::spawn(move || rt.block_on(paused_manager.pause("job-race-done")));
        for _ in 0..400 {
            if stop_kind_of(&flags, "job-race-done") == Some(StopKind::Pause) {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(
            stop_kind_of(&flags, "job-race-done"),
            Some(StopKind::Pause),
            "pause() must have passed its preliminary guard and set the marker"
        );

        // The download reaches Done while pause() is parked mid-kill.
        {
            let db = manager.db.lock().unwrap();
            let mut j = db.get_job("job-race-done").unwrap();
            j.status = JobStatus::Done;
            j.progress = 1.0;
            db.update_job(&j).unwrap();
        }
        drop(children_guard);

        let returned = handle.join().unwrap().unwrap();
        assert_eq!(
            returned.status,
            JobStatus::Done,
            "a finished job must not be flipped to Paused"
        );
        let jobs = manager.list().unwrap();
        assert_eq!(
            jobs.iter()
                .find(|j| j.id == "job-race-done")
                .unwrap()
                .status,
            JobStatus::Done
        );
        assert!(
            stop_kind_of(&flags, "job-race-done").is_none(),
            "the pause marker must be dropped when the job won the race"
        );
    }

    /// Value: protects=pause_all_for/resume_all_for platform predicates;
    /// fails_when=either bulk action touches the other platform's rows.
    #[tokio::test]
    async fn pause_and_resume_all_for_scope_to_platform() {
        fn status_of(jobs: &[DownloadJob], id: &str) -> JobStatus {
            jobs.iter().find(|j| j.id == id).unwrap().status.clone()
        }
        let dir = tempfile::tempdir().unwrap();
        let manager = manager_for(
            dir.path(),
            Arc::new(CountingDownloader::new(0, true)),
            Arc::new(Mutex::new(HashMap::new())),
        );
        for (id, platform, status) in [
            ("b-open", "bilibili", JobStatus::Pending),
            ("y-open", "youtube", JobStatus::Pending),
            ("y-held", "youtube", JobStatus::Paused),
        ] {
            let mut job = sample_job(id);
            job.video_id = format!("id-{id}");
            job.platform = platform.into();
            job.status = status;
            manager.db.lock().unwrap().insert_job(&job).unwrap();
        }
        let paused = manager.pause_all_for(Some("youtube")).await.unwrap();
        assert!(paused.errors.is_empty(), "errors: {:?}", paused.errors);
        assert_eq!(paused.paused, 1);
        let jobs = manager.list().unwrap();
        assert_eq!(status_of(&jobs, "b-open"), JobStatus::Pending);
        assert_eq!(status_of(&jobs, "y-open"), JobStatus::Paused);
        assert_eq!(status_of(&jobs, "y-held"), JobStatus::Paused);

        let resumed = manager.resume_all_for(Some("youtube")).await.unwrap();
        assert!(resumed.errors.is_empty(), "errors: {:?}", resumed.errors);
        assert_eq!(resumed.resumed, 2);
        // The mock finishes immediately, so wait for both resumed rows to
        // settle instead of racing the runner with a Pending snapshot.
        wait_for_status(&manager, "y-open", JobStatus::Done).await;
        wait_for_status(&manager, "y-held", JobStatus::Done).await;
        let jobs = manager.list().unwrap();
        assert_eq!(status_of(&jobs, "b-open"), JobStatus::Pending);
    }

    #[tokio::test]
    async fn cancel_all_for_scopes_to_platform() {
        let dir = tempfile::tempdir().unwrap();
        let manager = manager_for(
            dir.path(),
            Arc::new(CountingDownloader::new(0, true)),
            Arc::new(Mutex::new(HashMap::new())),
        );
        for (id, platform) in [("b-cancel", "bilibili"), ("y-cancel", "youtube")] {
            let mut job = sample_job(id);
            job.video_id = format!("id-{id}");
            job.platform = platform.into();
            job.status = JobStatus::Pending;
            manager.db.lock().unwrap().insert_job(&job).unwrap();
        }
        let result = manager.cancel_all_for(Some("youtube")).await.unwrap();
        assert!(result.errors.is_empty(), "errors: {:?}", result.errors);
        assert_eq!(result.cancelled, 1);
        let jobs = manager.list().unwrap();
        assert_eq!(
            jobs.iter().find(|j| j.id == "y-cancel").unwrap().status,
            JobStatus::Failed
        );
        assert_eq!(
            jobs.iter().find(|j| j.id == "b-cancel").unwrap().status,
            JobStatus::Pending
        );
    }

    #[test]
    fn clear_finished_for_prunes_only_scoped_stop_flags_and_tokens() {
        let dir = tempfile::tempdir().unwrap();
        let manager = manager_for(
            dir.path(),
            Arc::new(CountingDownloader::new(0, true)),
            Arc::new(Mutex::new(HashMap::new())),
        );
        for (id, platform) in [("b-done", "bilibili"), ("y-done", "youtube")] {
            let mut job = sample_job(id);
            job.video_id = format!("id-{id}");
            job.platform = platform.into();
            job.status = JobStatus::Done;
            manager.db.lock().unwrap().insert_job(&job).unwrap();
            manager
                .stop_flags
                .lock()
                .unwrap()
                .insert(id.to_string(), StopKind::Cancel);
            lock_tokens(&manager.runner_tokens).insert(id.to_string(), 9);
        }
        let result = manager.clear_finished_for(Some("youtube"), None).unwrap();
        assert_eq!(result.cleared, 1);
        let flags = manager.stop_flags.lock().unwrap();
        assert!(flags.contains_key("b-done"));
        assert!(!flags.contains_key("y-done"));
        let tokens = lock_tokens(&manager.runner_tokens);
        assert!(tokens.contains_key("b-done"));
        assert!(!tokens.contains_key("y-done"));
    }

    /// Value: protects=clear_finished_for's status scope reaching both the
    /// deleted rows and the stop-flag/token prune; fails_when=the status
    /// argument is dropped before delete_finished_jobs_for (failed rows
    /// survive) or the prune clears flags of rows that survived the scoped
    /// delete; why_new=status-scoped clears are new surface;
    /// seam=clear_finished_for(status)
    #[test]
    fn clear_finished_for_status_scope_keeps_unmatched_flags_and_tokens() {
        let dir = tempfile::tempdir().unwrap();
        let manager = manager_for(
            dir.path(),
            Arc::new(CountingDownloader::new(0, true)),
            Arc::new(Mutex::new(HashMap::new())),
        );
        for (id, status) in [("d-done", JobStatus::Done), ("f-failed", JobStatus::Failed)] {
            let mut job = sample_job(id);
            job.video_id = format!("id-{id}");
            job.status = status;
            manager.db.lock().unwrap().insert_job(&job).unwrap();
            manager
                .stop_flags
                .lock()
                .unwrap()
                .insert(id.to_string(), StopKind::Cancel);
            lock_tokens(&manager.runner_tokens).insert(id.to_string(), 9);
        }
        let result = manager
            .clear_finished_for(None, Some(JobStatus::Failed))
            .unwrap();
        assert_eq!(result.cleared, 1);
        let remaining: Vec<String> = manager.list().unwrap().into_iter().map(|j| j.id).collect();
        assert_eq!(remaining, vec!["d-done".to_string()]);
        let flags = manager.stop_flags.lock().unwrap();
        assert!(flags.contains_key("d-done"));
        assert!(!flags.contains_key("f-failed"));
        let tokens = lock_tokens(&manager.runner_tokens);
        assert!(tokens.contains_key("d-done"));
        assert!(!tokens.contains_key("f-failed"));
    }

    /// Value: protects=resume()'s guarded marker clear — a racing Cancel marker
    /// survives and the spawned runner re-asserts Failed (no ghost Pending);
    /// fails_when=resume clears the marker unconditionally; why_new=no test
    /// covered the resume-vs-cancel marker asymmetry; seam=none
    #[tokio::test]
    async fn resume_does_not_clobber_a_racing_cancel_marker() {
        let dir = tempfile::tempdir().unwrap();
        let flags: StopFlags = Arc::new(Mutex::new(HashMap::new()));
        let manager = manager_for(
            dir.path(),
            Arc::new(CountingDownloader::new(0, true)),
            flags.clone(),
        );
        let mut job = sample_job("job-rv");
        job.video_id = "BV1rv".into();
        job.status = JobStatus::Paused;
        manager.db.lock().unwrap().insert_job(&job).unwrap();
        flags
            .lock()
            .unwrap()
            .insert("job-rv".into(), StopKind::Cancel);

        let resumed = manager.resume("job-rv").await.unwrap();
        assert_eq!(resumed.status, JobStatus::Pending);
        assert_eq!(
            stop_kind_of(&flags, "job-rv"),
            Some(StopKind::Cancel),
            "resume must not erase a Cancel marker"
        );
        // The spawned runner sees the marker and re-asserts Failed.
        wait_for_status(&manager, "job-rv", JobStatus::Failed).await;
    }

    /// Value: protects=pause()'s mid-flight row-vanish cleanup (the Pause
    /// marker must not outlive its deleted row); fails_when=the locked
    /// re-read's None arm returns without flags.remove; why_new=only the
    /// preliminary guard's missing-row path had a test; seam=none
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn pause_row_vanishing_mid_flight_drops_the_marker() {
        let dir = tempfile::tempdir().unwrap();
        let flags: StopFlags = Arc::new(Mutex::new(HashMap::new()));
        let manager = manager_for(
            dir.path(),
            Arc::new(CountingDownloader::new(0, true)),
            flags.clone(),
        );
        let mut job = sample_job("job-vanish");
        job.video_id = "BV1vanish".into();
        job.status = JobStatus::Running;
        manager.db.lock().unwrap().insert_job(&job).unwrap();

        // Park pause() after its marker insert (same technique as the
        // terminal-race test), then delete the row out from under it.
        let children_guard = manager.children.lock().unwrap();
        let paused_manager = manager.clone();
        let rt = tokio::runtime::Handle::current();
        let handle = std::thread::spawn(move || rt.block_on(paused_manager.pause("job-vanish")));
        for _ in 0..400 {
            if stop_kind_of(&flags, "job-vanish") == Some(StopKind::Pause) {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(stop_kind_of(&flags, "job-vanish"), Some(StopKind::Pause));
        // manager.delete would block on the children lock this test holds.
        manager.db.lock().unwrap().delete_job("job-vanish").unwrap();
        drop(children_guard);

        let err = handle.join().unwrap().unwrap_err().to_string();
        assert!(err.contains("该任务已不存在"), "unexpected: {err}");
        assert!(
            stop_kind_of(&flags, "job-vanish").is_none(),
            "the pause marker must not outlive its deleted row"
        );
    }

    // ---- stop signals vs. the runner that reports them ----

    /// A pause that lands while an error is being reported must not lose: the
    /// row belongs to the pause now (`resume` is the way out of it), and the
    /// marker pause() just raised is what its runner needs to see.
    ///
    /// Value: protects=fail_job's single read-check-write critical section (the
    /// marker is read under the same db lock the row is written under);
    /// fails_when=the write ignores the marker — the error of a runner the user
    /// just paused paints a Failed row and wipes the Pause marker with it;
    /// why_new=the pause-vs-error race was only covered through the downloader's
    /// own error path (pause_error_path_never_marks_failed), never for fail_job
    /// writing over a pause; seam=none
    #[test]
    fn fail_job_leaves_a_job_a_pause_owns_alone() {
        let dir = tempfile::tempdir().unwrap();
        let flags: StopFlags = Arc::new(Mutex::new(HashMap::new()));
        let manager = manager_for(
            dir.path(),
            Arc::new(CountingDownloader::new(0, true)),
            flags.clone(),
        );
        let mut job = sample_job("job-fail-paused");
        job.video_id = "BV1fp".into();
        job.status = JobStatus::Running;
        manager.db.lock().unwrap().insert_job(&job).unwrap();
        flags
            .lock()
            .unwrap()
            .insert("job-fail-paused".into(), StopKind::Pause);
        // The failing runner still owns the job: the marker alone must be what
        // stops it, and the ownership it keeps must survive the attempt.
        let owner = manager.mint_runner_token("job-fail-paused");

        manager.try_fail_job("job-fail-paused", owner, stop_message(StopKind::Pause));

        let jobs = manager.list().unwrap();
        let j = jobs.iter().find(|j| j.id == "job-fail-paused").unwrap();
        assert_eq!(
            j.status,
            JobStatus::Running,
            "a job a pause owns must not be failed"
        );
        assert!(j.error.is_none(), "a pause is not a failure");
        assert_eq!(
            stop_kind_of(&flags, "job-fail-paused"),
            Some(StopKind::Pause),
            "the marker belongs to the pause that raised it and must survive"
        );
        assert!(
            owns_job(&manager.runner_tokens, "job-fail-paused", owner),
            "the failed attempt must not retire its own token either"
        );
    }

    /// A runner that a pause superseded must not fail the job its successor
    /// owns: its error lands after the resume (a killed child's 用户暂停下载),
    /// and the write would both fail a live download and retire the successor's
    /// token, leaving the job with nobody driving it.
    ///
    /// Value: protects=fail_job's ownership check and its compare-and-retire;
    /// fails_when=either is missing — a stale runner's failure lands on the
    /// resumed job, or its cleanup revokes the current runner's token;
    /// why_new=the Err dispatch's own check cannot cover the windows inside
    /// run_job that call fail_job directly (the save-dir probe, the relocation
    /// failure, the missing product); seam=none
    #[test]
    fn a_superseded_runner_cannot_fail_the_job_it_lost() {
        let dir = tempfile::tempdir().unwrap();
        let manager = manager_for(
            dir.path(),
            Arc::new(CountingDownloader::new(0, true)),
            Arc::new(Mutex::new(HashMap::new())),
        );
        let mut job = sample_job("job-lost");
        job.video_id = "BV1lost".into();
        job.status = JobStatus::Running;
        manager.db.lock().unwrap().insert_job(&job).unwrap();

        // The paused life's token, then the one the resume minted for its own
        // runner — the second replaces the first.
        let stale = manager.mint_runner_token("job-lost");
        let owner = manager.mint_runner_token("job-lost");

        manager.try_fail_job("job-lost", stale, stop_message(StopKind::Pause));

        let jobs = manager.list().unwrap();
        let j = jobs.iter().find(|j| j.id == "job-lost").unwrap();
        assert_eq!(
            j.status,
            JobStatus::Running,
            "the resumed job must not be failed by the runner it replaced"
        );
        assert!(j.error.is_none());
        assert!(
            owns_job(&manager.runner_tokens, "job-lost", owner),
            "a stale runner's failure must not retire the current runner's token"
        );
    }

    /// A download that a pause superseded may still finish: its product must
    /// not be moved out of the work dir the resumed runner is filling. The move
    /// itself is a long synchronous stretch (a cross-volume copy is the worst
    /// case), exactly where the abort cannot reach the runner.
    ///
    /// Value: protects=complete_relocation's ownership check; fails_when=it is
    /// missing — the stale runner relocates the product, deletes the work dir
    /// under its successor and writes Done over the resumed row; why_new=the
    /// check before the call in run_job cannot cover the move; seam=none
    #[test]
    fn a_superseded_runner_cannot_deliver_its_product() {
        let dir = tempfile::tempdir().unwrap();
        let work_root = dir.path().join("work");
        let save_dir = dir.path().join("videos");
        std::fs::create_dir_all(&save_dir).unwrap();
        let manager = manager_for(
            dir.path(),
            Arc::new(CountingDownloader::new(0, true)),
            Arc::new(Mutex::new(HashMap::new())),
        );
        let mut job = sample_job("job-late");
        job.video_id = "BV1late".into();
        job.status = JobStatus::Running;
        manager.db.lock().unwrap().insert_job(&job).unwrap();

        let work = fsutil::work_dir_for(&work_root, "job-late");
        std::fs::create_dir_all(&work).unwrap();
        let product = work.join("demo.mp4");
        std::fs::write(&product, b"video").unwrap();

        let stale = manager.mint_runner_token("job-late");
        let owner = manager.mint_runner_token("job-late");

        manager
            .complete_relocation("job-late", stale, &job, &product, &save_dir, None)
            .unwrap();

        assert!(product.is_file(), "the product must stay in the work dir");
        assert!(
            !save_dir.join("demo.mp4").exists(),
            "a superseded runner must not deliver"
        );
        let j = manager
            .list()
            .unwrap()
            .into_iter()
            .find(|j| j.id == "job-late")
            .unwrap();
        assert_eq!(
            j.status,
            JobStatus::Running,
            "the resumed row must be left alone"
        );
        assert!(owns_job(&manager.runner_tokens, "job-late", owner));
    }

    /// A cancel that lands while the product is being moved has already
    /// written the Failed row: the Done write after the move must not go
    /// over it (events Failed→Done would break the cancel contract).
    ///
    /// Value: protects=land_done_row's post-relocation re-check; fails_when=
    /// the check is missing — the unconditional Done write lands on the
    /// cancel's terminal row; why_new=the existing relocation test only
    /// covers a stale token checked BEFORE the move; seam=none
    #[test]
    fn a_cancel_landing_during_relocation_keeps_the_failed_row() {
        let dir = tempfile::tempdir().unwrap();
        let save_dir = dir.path().join("videos");
        std::fs::create_dir_all(&save_dir).unwrap();
        let manager = manager_for(
            dir.path(),
            Arc::new(CountingDownloader::new(0, true)),
            Arc::new(Mutex::new(HashMap::new())),
        );
        let mut job = sample_job("job-mid");
        job.status = JobStatus::Running;
        manager.db.lock().unwrap().insert_job(&job).unwrap();

        let token = manager.mint_runner_token("job-mid");
        // The cancel completed during the move: marker up, row already Failed.
        manager
            .stop_flags
            .lock()
            .unwrap()
            .insert("job-mid".into(), StopKind::Cancel);
        let mut failed = job.clone();
        failed.status = JobStatus::Failed;
        failed.error = Some("已取消".into());
        manager.db.lock().unwrap().update_job(&failed).unwrap();

        let dest = save_dir.join("demo.mp4");
        std::fs::write(&dest, b"video").unwrap();

        manager
            .land_done_row("job-mid", token, &job, &dest, None)
            .unwrap();

        let j = manager
            .list()
            .unwrap()
            .into_iter()
            .find(|j| j.id == "job-mid")
            .unwrap();
        assert_eq!(j.status, JobStatus::Failed, "cancel must stay terminal");
        // The relocation delivered the file before the cancel landed; the
        // message must name where the finished product is.
        let msg = j.error.as_deref().unwrap_or_default();
        assert!(
            msg.contains("已取消") && msg.contains("videos"),
            "the cancel note must name the delivered location: {msg}"
        );
    }

    /// A pause landing after the pre-move stop check (the cross-volume copy
    /// is a synchronous stretch no abort reaches) finds the product delivered
    /// and the work dir gone when the Done write runs: the row must record the
    /// delivery, not stay Paused with nothing to resume from.
    ///
    /// Value: protects=land_done_row's post-relocation pause arm;
    /// fails_when=the arm returns without a write — the row stays Paused with
    /// output_path None, and a resume re-downloads onto the delivered file (a
    /// copy suffix for a title-only template, a relocation failure for an
    /// identity one); why_new=the cancel test above covers only the cancel
    /// arm; seam=relocation_hook
    fn assert_pause_during_relocation_lands_done(id: &str, template: &str, file_name: &str) {
        let dir = tempfile::tempdir().unwrap();
        let save_dir = dir.path().join("videos");
        let work_root = save_dir.join("work");
        std::fs::create_dir_all(&save_dir).unwrap();
        let manager = manager_for(
            &save_dir,
            Arc::new(ParkForeverDownloader),
            Arc::new(Mutex::new(HashMap::new())),
        );
        let mut job = sample_job(id);
        job.status = JobStatus::Running;
        job.output_template = template.into();
        manager.db.lock().unwrap().insert_job(&job).unwrap();
        let token = manager.mint_runner_token(id);
        let work = fsutil::work_dir_for(&work_root, id);
        std::fs::create_dir_all(&work).unwrap();
        // The downloader names the work product by the template, and the
        // relocation keeps that name.
        let product = work.join(file_name);
        std::fs::write(&product, b"video").unwrap();

        // The real pause command lands between the stop check and the move,
        // driven on a throwaway runtime as the async command would be.
        let pausing = manager.clone();
        let pausing_id = id.to_owned();
        relocation_hook::arm(id, move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            let paused = rt.block_on(pausing.pause(&pausing_id)).unwrap();
            assert_eq!(paused.status, JobStatus::Paused);
        });

        manager
            .complete_relocation(id, token, &job, &product, &save_dir, None)
            .unwrap();

        let dest = save_dir.join(file_name);
        assert_eq!(std::fs::read(&dest).unwrap(), b"video");
        assert!(!work.exists(), "the work dir goes with the delivery");
        let row = manager
            .list()
            .unwrap()
            .into_iter()
            .find(|j| j.id == id)
            .unwrap();
        assert_eq!(row.status, JobStatus::Done);
        assert_eq!(row.progress, 1.0);
        assert_eq!(row.output_path, Some(dest.to_string_lossy().into_owned()));
        assert!(row.error.is_none());
        assert_eq!(
            stop_kind_of(&manager.stop_flags, id),
            None,
            "the delivered job must not keep its pause marker"
        );
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        assert!(
            rt.block_on(manager.resume(id)).is_err(),
            "a delivered job has nothing to resume"
        );
        // A re-enqueue meets skip-existing on the recorded delivery instead of
        // a second download next to it.
        let mut again = sample_job("job-pause-mid-again");
        again.video_id = job.video_id.clone();
        again.output_template = template.into();
        assert_eq!(
            manager.enqueue_classified(&mut again, false).unwrap(),
            EnqueueKind::AlreadyExists
        );
    }

    #[test]
    fn a_pause_during_relocation_lands_done_for_a_title_only_template() {
        assert_pause_during_relocation_lands_done(
            "job-pause-mid-title",
            "%(title)s.%(ext)s",
            "demo.mp4",
        );
    }

    #[test]
    fn a_pause_during_relocation_lands_done_for_an_identity_template() {
        assert_pause_during_relocation_lands_done(
            "job-pause-mid-id",
            "%(title)s [%(id)s].%(ext)s",
            "demo [BV1xx].mp4",
        );
    }

    /// The post-move arm decides on the row it re-reads under the lock: a
    /// pause marker whose Paused write has not landed yet (the row is still
    /// Pending or Running) still takes the Done write — that write would
    /// otherwise turn the delivered job Paused; a token retired by a resume
    /// (the row back to Pending) takes it too, and the respawned runner finds
    /// a terminal row at its start section; a Running row under a retired
    /// token alone is the new runner's and stays untouched.
    ///
    /// Value: protects=the status arm of the post-relocation re-read;
    /// fails_when=Running is missing from the pause-marker arm (the pause
    /// write lands on the delivered job) or Pending from the retired-token
    /// arm (the respawned runner re-downloads beside the delivered file);
    /// why_new=the relocation tests above only produce an already-Paused row;
    /// seam=none
    #[test]
    fn post_move_pause_arm_decides_on_the_reread_row() {
        let dir = tempfile::tempdir().unwrap();
        let save_dir = dir.path().join("videos");
        std::fs::create_dir_all(&save_dir).unwrap();
        let manager = manager_for(
            &save_dir,
            Arc::new(ParkForeverDownloader),
            Arc::new(Mutex::new(HashMap::new())),
        );
        let cases: [(&str, JobStatus); 3] = [
            ("job-marker-running", JobStatus::Running),
            ("job-resumed-pending", JobStatus::Pending),
            ("job-new-runner", JobStatus::Running),
        ];
        let mut tokens = Vec::new();
        for (id, status) in &cases {
            let mut job = sample_job(id);
            job.status = status.clone();
            manager.db.lock().unwrap().insert_job(&job).unwrap();
            // Each command retires the runner's token before its row write.
            let stale = manager.mint_runner_token(id);
            manager.retire_runner_token(id);
            tokens.push(stale);
        }
        manager
            .stop_flags
            .lock()
            .unwrap()
            .insert("job-marker-running".into(), StopKind::Pause);
        let new_owner = manager.mint_runner_token("job-new-runner");
        let dest = save_dir.join("demo.mp4");
        std::fs::write(&dest, b"video").unwrap();

        for ((id, _), token) in cases.iter().zip(tokens) {
            let job = manager.db.lock().unwrap().get_job(id).unwrap();
            manager.land_done_row(id, token, &job, &dest, None).unwrap();
        }

        let status_of = |id: &str| {
            manager
                .list()
                .unwrap()
                .into_iter()
                .find(|j| j.id == id)
                .unwrap()
                .status
        };
        assert_eq!(status_of("job-marker-running"), JobStatus::Done);
        assert_eq!(status_of("job-resumed-pending"), JobStatus::Done);
        assert_eq!(
            status_of("job-new-runner"),
            JobStatus::Running,
            "a running successor owns its row"
        );
        assert!(
            owns_job(&manager.runner_tokens, "job-new-runner", new_owner),
            "the successor keeps its token"
        );
        assert_eq!(
            stop_kind_of(&manager.stop_flags, "job-marker-running"),
            None
        );
    }

    /// pause() writes marker, token, row in that order. The post-move arm
    /// whose marker read lands before the marker and whose token read lands
    /// after the retire must still classify the job as paused: taken for a
    /// plain supersede, the Running row (its Paused write not landed yet)
    /// is handed back to the pause, which pauses a job whose product is
    /// delivered and whose work dir is gone — the resume re-downloads beside
    /// the file.
    ///
    /// Value: protects=the marker re-read in stop_disposition_for;
    /// fails_when=the retired token alone decides (StandDown on a Running row
    /// writes nothing, and the pause lands on the delivered job);
    /// why_new=the relocation tests above complete the whole pause inside
    /// the hook, so the arm never sees the window between the marker and the
    /// token; seam=relocation_hook arming stop_read_hook
    #[test]
    fn a_pause_split_between_the_marker_and_token_reads_still_lands_done() {
        let dir = tempfile::tempdir().unwrap();
        let save_dir = dir.path().join("videos");
        std::fs::create_dir_all(&save_dir).unwrap();
        let manager = manager_for(
            &save_dir,
            Arc::new(ParkForeverDownloader),
            Arc::new(Mutex::new(HashMap::new())),
        );
        let id = "job-pause-split";
        let mut job = sample_job(id);
        job.status = JobStatus::Running;
        manager.db.lock().unwrap().insert_job(&job).unwrap();
        let token = manager.mint_runner_token(id);
        let work = fsutil::work_dir_for(&save_dir.join("work"), id);
        std::fs::create_dir_all(&work).unwrap();
        let product = work.join("demo.mp4");
        std::fs::write(&product, b"video").unwrap();

        // pause()'s first two writes land between the post-move arm's marker
        // read and its token read; its row write is what follows below.
        let pausing = manager.clone();
        let split_id = id.to_owned();
        let armed_id = split_id.clone();
        relocation_hook::arm(id, move || {
            stop_read_hook::arm(&split_id, move || {
                pausing
                    .stop_flags
                    .lock()
                    .unwrap()
                    .insert(armed_id.clone(), StopKind::Pause);
                pausing.retire_runner_token(&armed_id);
            });
        });

        manager
            .complete_relocation(id, token, &job, &product, &save_dir, None)
            .unwrap();

        // The rest of pause(): the kill finds nothing, and the row write
        // must step back from a job that finished under it.
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let paused = rt.block_on(manager.pause_marked(id)).unwrap();
        assert_eq!(paused.status, JobStatus::Done);

        let dest = save_dir.join("demo.mp4");
        let row = manager
            .list()
            .unwrap()
            .into_iter()
            .find(|j| j.id == id)
            .unwrap();
        assert_eq!(row.status, JobStatus::Done);
        assert_eq!(row.progress, 1.0);
        assert_eq!(row.output_path, Some(dest.to_string_lossy().into_owned()));
        assert!(row.error.is_none());
        assert_eq!(stop_kind_of(&manager.stop_flags, id), None);
        assert!(!work.exists(), "the work dir goes with the delivery");
    }

    /// The job's own runner always claims the move registration (taking over
    /// a superseded predecessor's stale entry); a superseded runner may only
    /// register into an empty map and never takes an owner's entry over, so
    /// its exit cannot clear the owner's registration and let a third runner
    /// start beside the move.
    #[test]
    fn a_late_relocation_registration_keeps_the_existing_owner() {
        let dir = tempfile::tempdir().unwrap();
        let save_dir = dir.path().join("videos");
        std::fs::create_dir_all(&save_dir).unwrap();
        let manager = manager_for(
            &save_dir,
            Arc::new(ParkForeverDownloader),
            Arc::new(Mutex::new(HashMap::new())),
        );
        let id = "job-owner";
        let superseded = manager.mint_runner_token(id);
        let owner = manager.mint_runner_token(id);

        let owner_guard = manager.begin_relocation(id, owner);
        let late_guard = manager.begin_relocation(id, superseded);
        drop(late_guard);
        assert!(
            manager.relocation_in_flight(id, superseded),
            "the owner's registration survives the superseded runner's exit"
        );
        assert!(!manager.relocation_in_flight(id, owner));
        drop(owner_guard);
        assert!(
            !manager.relocation_in_flight(id, superseded),
            "the owner's guard clears the entry when the move settles"
        );

        // The reverse order: a runner that owned the job when it registered,
        // then got superseded, leaves its entry behind — the new owner's
        // claim takes the entry over, and the superseded runner's exit cannot
        // clear it.
        let first = manager.mint_runner_token(id);
        let stale_guard = manager.begin_relocation(id, first);
        let owner = manager.mint_runner_token(id);
        let owner_guard = manager.begin_relocation(id, owner);
        drop(stale_guard);
        assert!(
            manager.relocation_in_flight(id, first),
            "the owner's claim replaces the superseded runner's registration"
        );
        assert!(!manager.relocation_in_flight(id, owner));
        drop(owner_guard);
        assert!(!manager.relocation_in_flight(id, first));
    }

    /// A pause + immediate resume while the predecessor's cross-volume move
    /// is running: the successor must wait for the move to settle instead of
    /// relocating the same product beside it or finding the work dir already
    /// emptied by that move and downloading the video again. The superseded
    /// runner still lands the row Done (a Pending row under a retired token
    /// takes the write) and removes the work dir with it; the successor then
    /// reads the Done row and exits without touching anything.
    ///
    /// Value: protects=the relocation wait in run_job (begin_relocation /
    /// relocation_in_flight); fails_when=the successor starts at once (it
    /// writes Running and reaches its downloader, or collides on the move);
    /// why_new=the earlier version let the successor download into the dir
    /// mid-move, which this wait makes impossible; seam=relocation_hook
    /// running pause + resume
    #[test]
    fn a_successor_waits_for_a_relocation_in_flight_and_the_row_decides() {
        let dir = tempfile::tempdir().unwrap();
        let save_dir = dir.path().join("videos");
        std::fs::create_dir_all(&save_dir).unwrap();
        let runs = Arc::new(AtomicUsize::new(0));
        let manager = manager_for(
            &save_dir,
            Arc::new(RecordingSuccessorDownloader {
                runs: Arc::clone(&runs),
            }),
            Arc::new(Mutex::new(HashMap::new())),
        );
        let id = "job-wait";
        let mut job = sample_job(id);
        job.status = JobStatus::Running;
        manager.db.lock().unwrap().insert_job(&job).unwrap();
        let token = manager.mint_runner_token(id);
        let work = fsutil::work_dir_for(&save_dir.join("work"), id);
        std::fs::create_dir_all(&work).unwrap();
        let product = work.join("demo.mp4");
        std::fs::write(&product, b"video").unwrap();

        let _wait_armed = relocation_wait_hook::arm(id);
        let pausing = manager.clone();
        let resumed_id = id.to_owned();
        relocation_hook::arm(id, move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            let paused = rt.block_on(pausing.pause(&resumed_id)).unwrap();
            assert_eq!(paused.status, JobStatus::Paused);
            rt.block_on(pausing.resume(&resumed_id)).unwrap();
            // The move is registered before the hook fires, and the successor
            // reaches its wait for it while the predecessor is still inside
            // the move: both are barriers, not timing luck.
            assert!(
                pausing.relocation_in_flight(&resumed_id, u64::MAX),
                "the move must be registered before the pre-move check"
            );
            assert!(
                relocation_wait_hook::wait_seen(&resumed_id, std::time::Duration::from_secs(10)),
                "the successor never reached its wait for the move"
            );
        });

        manager
            .complete_relocation(id, token, &job, &product, &save_dir, None)
            .unwrap();

        // The move delivered the file; the superseded runner landed Done on
        // the Pending row the resume wrote, and the work dir went with it.
        let dest = save_dir.join("demo.mp4");
        assert_eq!(std::fs::read(&dest).unwrap(), b"video");
        let row = manager
            .list()
            .unwrap()
            .into_iter()
            .find(|j| j.id == id)
            .unwrap();
        assert_eq!(row.status, JobStatus::Done);
        assert_eq!(row.output_path, Some(dest.to_string_lossy().into_owned()));
        assert_eq!(stop_kind_of(&manager.stop_flags, id), None);
        assert!(!work.exists(), "the work dir goes with the delivery");
        assert!(
            !manager.relocation_in_flight(id, token),
            "the move's registration clears when it settles"
        );

        // The successor's runner waits on the move, then reads the Done row
        // and exits: it never downloads, never rewrites the row, and leaves
        // the task registry empty.
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while !lock_running_tasks(&manager.running_tasks).is_empty()
            && std::time::Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            lock_running_tasks(&manager.running_tasks).is_empty(),
            "the successor runner must exit once the row it waited on is settled"
        );
        assert_eq!(
            runs.load(Ordering::SeqCst),
            0,
            "the successor must not download"
        );
        assert_eq!(
            manager
                .list()
                .unwrap()
                .into_iter()
                .find(|j| j.id == id)
                .unwrap()
                .status,
            JobStatus::Done,
            "the successor must not rewrite the row"
        );
    }

    /// A cancel whose marker lands after the post-move snapshot but before
    /// its token retire: the snapshot still reads the token as owned, and a
    /// Done write on that alone would go over the cancel in flight and clear
    /// its marker. The marker re-read before the write stands down instead;
    /// the cancel's own Failed write, waiting on the db lock, lands.
    ///
    /// Value: protects=the Cancel re-read before the Done write in
    /// land_done_row; fails_when=the owned token alone decides (the row ends
    /// Done, the marker is gone and the cancel returns the Done row);
    /// why_new=the cancel test above completes the whole cancel before the
    /// snapshot, so the token never reads as owned under a Cancel marker;
    /// seam=relocation_hook arming stop_read_hook
    #[test]
    fn a_cancel_between_the_post_move_snapshot_and_the_done_write_wins() {
        let dir = tempfile::tempdir().unwrap();
        let save_dir = dir.path().join("videos");
        std::fs::create_dir_all(&save_dir).unwrap();
        let manager = manager_for(
            &save_dir,
            Arc::new(ParkForeverDownloader),
            Arc::new(Mutex::new(HashMap::new())),
        );
        let id = "job-cancel-split";
        let mut job = sample_job(id);
        job.status = JobStatus::Running;
        manager.db.lock().unwrap().insert_job(&job).unwrap();
        let token = manager.mint_runner_token(id);
        let work = fsutil::work_dir_for(&save_dir.join("work"), id);
        std::fs::create_dir_all(&work).unwrap();
        let product = work.join("demo.mp4");
        std::fs::write(&product, b"video").unwrap();

        // cancel()'s marker write lands between the post-move snapshot's
        // marker read and its token read; its retire and row write are what
        // the rest of this test performs.
        let cancelling = manager.clone();
        let armed_id = id.to_owned();
        let split_id = armed_id.clone();
        relocation_hook::arm(id, move || {
            stop_read_hook::arm(&armed_id, move || {
                cancelling
                    .stop_flags
                    .lock()
                    .unwrap()
                    .insert(split_id, StopKind::Cancel);
            });
        });

        manager
            .complete_relocation(id, token, &job, &product, &save_dir, None)
            .unwrap();

        let dest = save_dir.join("demo.mp4");
        assert_eq!(
            std::fs::read(&dest).unwrap(),
            b"video",
            "the move had delivered"
        );
        let row = manager
            .list()
            .unwrap()
            .into_iter()
            .find(|j| j.id == id)
            .unwrap();
        assert_eq!(
            row.status,
            JobStatus::Running,
            "the runner must not write Done over the cancel in flight"
        );
        assert_eq!(
            stop_kind_of(&manager.stop_flags, id),
            Some(StopKind::Cancel),
            "the cancel's marker is not the runner's to clear"
        );

        // The rest of cancel(): the retire, then the Failed row.
        manager.retire_runner_token(id);
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let cancelled = rt.block_on(manager.cancel_marked(id)).unwrap();
        assert_eq!(cancelled.status, JobStatus::Failed);
        assert_eq!(
            cancelled.error.as_deref(),
            Some(stop_message(StopKind::Cancel))
        );
        assert!(dest.is_file(), "the delivered product stays");
    }

    /// The same window under a Pause marker lands Done: the product is
    /// delivered, so a pause in flight steps back from the finished job —
    /// only a cancel stands the runner down.
    ///
    /// Value: protects=the Cancel-only scope of the pre-write re-read;
    /// fails_when=the re-read stands down on any marker (the pause's row
    /// write then turns the delivered job Paused); why_new=the cancel test
    /// above pins only the cancel arm; seam=relocation_hook arming
    /// stop_read_hook
    #[test]
    fn a_pause_between_the_post_move_snapshot_and_the_done_write_lands_done() {
        let dir = tempfile::tempdir().unwrap();
        let save_dir = dir.path().join("videos");
        std::fs::create_dir_all(&save_dir).unwrap();
        let manager = manager_for(
            &save_dir,
            Arc::new(ParkForeverDownloader),
            Arc::new(Mutex::new(HashMap::new())),
        );
        let id = "job-pause-presplit";
        let mut job = sample_job(id);
        job.status = JobStatus::Running;
        manager.db.lock().unwrap().insert_job(&job).unwrap();
        let token = manager.mint_runner_token(id);
        let work = fsutil::work_dir_for(&save_dir.join("work"), id);
        std::fs::create_dir_all(&work).unwrap();
        let product = work.join("demo.mp4");
        std::fs::write(&product, b"video").unwrap();

        let pausing = manager.clone();
        let armed_id = id.to_owned();
        let split_id = armed_id.clone();
        relocation_hook::arm(id, move || {
            stop_read_hook::arm(&armed_id, move || {
                pausing
                    .stop_flags
                    .lock()
                    .unwrap()
                    .insert(split_id, StopKind::Pause);
            });
        });

        manager
            .complete_relocation(id, token, &job, &product, &save_dir, None)
            .unwrap();

        let dest = save_dir.join("demo.mp4");
        assert_eq!(std::fs::read(&dest).unwrap(), b"video");
        assert!(!work.exists(), "the work dir goes with the delivery");
        assert_eq!(stop_kind_of(&manager.stop_flags, id), None);
        // The rest of pause(): the kill finds nothing, and the row write
        // steps back from a job that finished under it.
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let paused = rt.block_on(manager.pause_marked(id)).unwrap();
        assert_eq!(paused.status, JobStatus::Done);
        assert_eq!(paused.progress, 1.0);
        assert_eq!(
            paused.output_path,
            Some(dest.to_string_lossy().into_owned())
        );
    }

    /// A deleted job with delete_file=true must remove the real file through
    /// the recorded exact bytes, not the display string: for a non-UTF-8
    /// delivery the display string is melted and can never match. macOS
    /// cannot create non-UTF-8 filenames (EILSEQ), so the record-precedence
    /// mechanism is pinned with a display that points elsewhere and a valid
    /// recorded path.
    ///
    /// Value: protects=delete's exact-path resolution; fails_when=delete
    /// builds the path from the display string only — the real file
    /// survives silently while the row goes; why_new=the exact record
    /// exists for open() but delete never consulted it; seam=db
    /// exact_output_path record
    #[test]
    fn delete_removes_the_file_through_its_recorded_exact_path() {
        let dir = tempfile::tempdir().unwrap();
        let save = dir.path().join("videos");
        std::fs::create_dir_all(&save).unwrap();
        let manager = manager_for(
            dir.path(),
            Arc::new(CountingDownloader::new(0, true)),
            Arc::new(Mutex::new(HashMap::new())),
        );

        let real = save.join("real.mp4");
        std::fs::write(&real, b"v").unwrap();
        // The display string a melted path would leave: it resolves to a
        // file that does not exist.
        let display = save.join("melted.mp4").to_string_lossy().into_owned();

        let mut job = sample_job("job-exact");
        job.status = JobStatus::Done;
        job.output_path = Some(display);
        manager.db.lock().unwrap().insert_job(&job).unwrap();
        manager
            .db
            .lock()
            .unwrap()
            .set_output_path_exact(
                "job-exact",
                Some(fsutil::path_to_record_bytes(&real).as_slice()),
            )
            .unwrap();

        tokio::runtime::Runtime::new()
            .unwrap()
            .block_on(manager.delete("job-exact", true))
            .unwrap();

        assert!(
            !real.exists(),
            "the real file must be deleted via the exact record"
        );
    }

    /// Two rows whose display strings melt identically must not cross-delete:
    /// delete resolves the exact record by job id, not by the melted display
    /// (a display-keyed LIMIT 1 lookup answers with whichever row comes
    /// first and can remove the OTHER row's file).
    ///
    /// Value: protects=delete's by-id exact resolution; fails_when=the lookup
    /// keys on the display string again; why_new=the melted-display collision
    /// was review-confirmed but untestable via real non-UTF-8 names on macOS;
    /// seam=two rows sharing one display, distinct exact records
    #[test]
    fn delete_resolves_the_exact_record_by_job_id_not_display() {
        let dir = tempfile::tempdir().unwrap();
        let save = dir.path().join("videos");
        std::fs::create_dir_all(&save).unwrap();
        let manager = manager_for(
            dir.path(),
            Arc::new(CountingDownloader::new(0, true)),
            Arc::new(Mutex::new(HashMap::new())),
        );
        let melted = save.join("melted.mp4").to_string_lossy().into_owned();

        let file_a = save.join("a.mp4");
        let file_b = save.join("b.mp4");
        std::fs::write(&file_a, b"a").unwrap();
        std::fs::write(&file_b, b"b").unwrap();

        let mut first = sample_job("job-first");
        first.status = JobStatus::Done;
        first.output_path = Some(melted.clone());
        let mut second = sample_job("job-second");
        second.status = JobStatus::Done;
        second.output_path = Some(melted);
        {
            let db = manager.db.lock().unwrap();
            db.insert_job(&first).unwrap();
            db.insert_job(&second).unwrap();
            db.set_output_path_exact(
                "job-first",
                Some(fsutil::path_to_record_bytes(&file_a).as_slice()),
            )
            .unwrap();
            db.set_output_path_exact(
                "job-second",
                Some(fsutil::path_to_record_bytes(&file_b).as_slice()),
            )
            .unwrap();
        }

        // Delete the SECOND row: a display-keyed lookup answers with the
        // first row's record (lower rowid) and would remove a.mp4 instead.
        tokio::runtime::Runtime::new()
            .unwrap()
            .block_on(manager.delete("job-second", true))
            .unwrap();

        assert!(
            !file_b.exists() && file_a.exists(),
            "delete must remove its own row's file (b), never the sibling's (a)"
        );
    }

    /// The manager's active-job count is the db aggregate: running and
    /// pending rows count, a terminal or paused row does not.
    #[test]
    fn active_job_count_reads_running_and_pending_rows() {
        let dir = tempfile::tempdir().unwrap();
        let manager = manager_for(
            dir.path(),
            Arc::new(CountingDownloader::new(0, true)),
            Arc::new(Mutex::new(HashMap::new())),
        );
        assert_eq!(manager.active_job_count().unwrap(), 0);
        for (id, status) in [
            ("run", JobStatus::Running),
            ("pending", JobStatus::Pending),
            ("paused", JobStatus::Paused),
            ("done", JobStatus::Done),
            ("failed", JobStatus::Failed),
        ] {
            let mut row = sample_job(id);
            row.status = status;
            manager.db.lock().unwrap().insert_job(&row).unwrap();
        }

        assert_eq!(manager.active_job_count().unwrap(), 2);
    }

    /// The count is the SQL aggregate alone: a stored row that cannot decode
    /// into DownloadJob (an unknown status string) breaks the full listing
    /// but not the count, which never reads that row's columns.
    ///
    /// Value: protects=active_job_count's aggregate call site; fails_when=
    /// the count is taken by listing and filtering rows (the undecodable row
    /// fails the whole count); why_new=the test above asserts only the
    /// number, which a list-and-filter count also produces; seam=a second
    /// raw connection writing a row with an unknown status
    #[test]
    fn active_job_count_does_not_decode_job_rows() {
        let dir = tempfile::tempdir().unwrap();
        let manager = manager_for(
            dir.path(),
            Arc::new(CountingDownloader::new(0, true)),
            Arc::new(Mutex::new(HashMap::new())),
        );
        for (id, status) in [("run", JobStatus::Running), ("pending", JobStatus::Pending)] {
            let mut row = sample_job(id);
            row.status = status;
            manager.db.lock().unwrap().insert_job(&row).unwrap();
        }
        let conn = rusqlite::Connection::open(dir.path().join("jobs.db")).unwrap();
        conn.execute(
            "INSERT INTO jobs (id, url, video_id, page_index, format_id, title,
                 output_template, status, created_at, updated_at)
             VALUES ('odd', 'https://www.bilibili.com/video/BV1odd', 'BV1odd', 1,
                 '80', '合集', '%(title)s.%(ext)s', 'archived', 'now', 'now')",
            [],
        )
        .unwrap();

        assert!(
            manager.list().is_err(),
            "the odd row must not decode into a job"
        );
        assert_eq!(manager.active_job_count().unwrap(), 2);
    }

    /// The yt-dlp argv carries the page index baked into the template: the
    /// run is one video (`--no-playlist`), so a `%(playlist_index)` token
    /// left in the argv renders `NA` and the delivered name stops matching
    /// the preview the queue, skip-existing and the copy-suffix reservation
    /// predict with.
    ///
    /// Value: protects=YtDlpDownloader's template bake; fails_when=the
    /// `playlist_index` token reaches yt-dlp unexpanded; why_new=multi-P
    /// names came out as `[PNA]` while every prediction said `[P2]`;
    /// seam=unix fake sidecar recording its `-o` value
    #[cfg(unix)]
    async fn assert_ytdlp_argv_bakes_page_index(page_index: u32, baked: &str) {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("fake-yt-dlp");
        // Records the `-o` value it was given and delivers a product next to it.
        std::fs::write(
            &script,
            "#!/bin/sh\n\
             d=$(dirname \"$0\")\n\
             o=\"\"\n\
             prev=\"\"\n\
             for a in \"$@\"; do\n\
               if [ \"$prev\" = \"-o\" ]; then o=\"$a\"; fi\n\
               prev=\"$a\"\n\
             done\n\
             printf '%s' \"$o\" > \"$d/template.txt\"\n\
             out=\"$(dirname \"$o\")/fake-product.mp4\"\n\
             : > \"$out\"\n\
             printf '%s\\n' \"$out\"\n",
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

        let downloader = YtDlpDownloader::new(
            YtDlpConfig {
                yt_dlp_path: script,
                ffmpeg_path: None,
                deno_path: None,
            },
            dir.path().join("work"),
            None,
            Arc::new(ChildRegistry::new()),
            Arc::new(Mutex::new(HashMap::new())),
        );
        let mut job = sample_job("job-page");
        job.page_index = page_index;
        job.output_template = "%(title)s [P%(playlist_index)02d].%(ext)s".into();

        let path = downloader.run(&job, 0, Box::new(|_| {})).await.unwrap();

        let template = std::fs::read_to_string(dir.path().join("template.txt")).unwrap();
        assert!(
            template.ends_with(&format!("/{baked}")),
            "the argv must carry the baked page index: {template}"
        );
        assert!(
            !template.contains("playlist_index"),
            "no playlist_index token may reach yt-dlp: {template}"
        );
        assert_eq!(path.file_name().unwrap(), "fake-product.mp4");
    }

    /// The yt-dlp argv carries the page index baked into the template: the
    /// run is one video (`--no-playlist`), so a `%(playlist_index)` token
    /// left in the argv renders `NA` and the delivered name stops matching
    /// the preview the queue, skip-existing and the copy-suffix reservation
    /// predict with.
    #[cfg(unix)]
    #[tokio::test]
    async fn the_ytdlp_argv_carries_the_baked_page_index() {
        assert_ytdlp_argv_bakes_page_index(2, "%(title)s [P02].%(ext)s").await;
    }

    /// The bake is not gated on the job being one of several pages: a
    /// one-page selection (page_index 1) whose template carries the token
    /// gets the same `NA` from yt-dlp, and the preview and the conflict
    /// check predict `P01` for it just the same. Page index 0 is not a state
    /// a job can hold — every enqueue path writes the 1-based page — so
    /// there is nothing to leave the token alone for.
    ///
    /// Value: protects=the unconditional bake at YtDlpDownloader::run;
    /// fails_when=the bake is skipped for page_index below 2 (the delivered
    /// name regresses to `[PNA]`); why_new=the multi-P test above cannot
    /// tell a gated bake from an unconditional one; seam=unix fake sidecar
    #[cfg(unix)]
    #[tokio::test]
    async fn a_single_page_job_bakes_its_page_index_too() {
        assert_ytdlp_argv_bakes_page_index(1, "%(title)s [P01].%(ext)s").await;
    }

    /// An undeletable file (Windows lock, read-only dir) must surface as an
    /// error and keep the row, not vanish the row and strand the file.
    ///
    /// Value: protects=delete's remove error surfacing; fails_when=the error
    /// is swallowed and the row is deleted anyway — the user keeps a file
    /// the app can no longer manage; why_new=no test covered the swallowed
    /// `let _` on remove_file; seam=unix dir permissions
    #[cfg(unix)]
    #[test]
    fn delete_reports_a_failed_file_removal_and_keeps_the_row() {
        let dir = tempfile::tempdir().unwrap();
        let save = dir.path().join("videos");
        std::fs::create_dir_all(&save).unwrap();
        let manager = manager_for(
            dir.path(),
            Arc::new(CountingDownloader::new(0, true)),
            Arc::new(Mutex::new(HashMap::new())),
        );
        let real = save.join("demo.mp4");
        std::fs::write(&real, b"v").unwrap();

        let mut job = sample_job("job-lock");
        job.status = JobStatus::Done;
        job.output_path = Some(real.to_string_lossy().into_owned());
        manager.db.lock().unwrap().insert_job(&job).unwrap();

        let parent = real.parent().unwrap();
        let mut perms = std::fs::metadata(parent).unwrap().permissions();
        use std::os::unix::fs::PermissionsExt as _;
        perms.set_mode(0o555);
        std::fs::set_permissions(parent, perms).unwrap();

        let result = tokio::runtime::Runtime::new()
            .unwrap()
            .block_on(manager.delete("job-lock", true));

        let mut perms = std::fs::metadata(parent).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(parent, perms).unwrap();

        assert!(result.is_err(), "an undeletable file must surface");
        assert!(
            manager.list().unwrap().iter().any(|j| j.id == "job-lock"),
            "the row stays until the file can go"
        );
    }

    /// A fresh runner must not die on a poisoned db lock: resume/retry wrote
    /// its Pending row through lock_db recovery, and the start section dying
    /// on the same poison is exactly what lock_db exists to prevent.
    ///
    /// Value: protects=run_job's start-section poison recovery; fails_when=
    /// the bare self.db.lock() turns the poison into a Failed row;
    /// why_new=the existing poisoned-lock tests cover user commands, never
    /// the runner start; seam=db lock poisoning
    #[tokio::test]
    async fn a_runner_starting_on_a_poisoned_db_lock_still_delivers() {
        let dir = tempfile::tempdir().unwrap();
        let manager = manager_for(
            dir.path(),
            Arc::new(CountingDownloader::new(0, true)),
            Arc::new(Mutex::new(HashMap::new())),
        );
        let mut job = sample_job("job-poison");
        job.status = JobStatus::Pending;
        manager.db.lock().unwrap().insert_job(&job).unwrap();
        // test_settings pins save_dir to the tempdir itself; pre-place a
        // finished product so the runner takes the recovery path to Done.
        let work = fsutil::work_dir_for(&dir.path().join("work"), "job-poison");
        std::fs::create_dir_all(&work).unwrap();
        std::fs::write(work.join("demo.mp4"), b"video").unwrap();

        poison_db(&manager);

        let token = manager.mint_runner_token("job-poison");
        manager.run_job("job-poison".into(), token).await;

        let j = manager
            .list()
            .unwrap()
            .into_iter()
            .find(|j| j.id == "job-poison")
            .unwrap();
        assert_eq!(j.status, JobStatus::Done, "poison must not fail the runner");
    }

    /// A poisoned task-map lock must not disarm cancel's immediate abort:
    /// the map holds plain ids and handles, so recovering beats skipping.
    ///
    /// Moves into a spawned task; aborting the task drops the future and, with
    /// it, this probe — the only channel through which an abort is observable
    /// (a detached handle and an aborted one both leave the map entry gone).
    struct AbortProbe(Arc<std::sync::atomic::AtomicBool>);

    impl Drop for AbortProbe {
        fn drop(&mut self) {
            self.0.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    }

    /// The name promises the immediate abort, not just the map cleanup: the
    /// Ok-only lock regression this test was written for is what makes the
    /// removal poison-recoverable, while a cancel that merely drops the handle
    /// would leave a Pending job's runner parked on the semaphore.
    ///
    /// Value: protects=cancel/pause's handle removal on a poisoned
    /// running_tasks lock; fails_when=the Ok-only lock skips remove+abort
    /// forever; why_new=all five running_tasks sites are Ok-only with no
    /// into_inner recovery; seam=lock poisoning + a registered handle
    #[tokio::test]
    async fn cancel_aborts_the_runner_even_after_the_task_map_lock_was_poisoned() {
        let dir = tempfile::tempdir().unwrap();
        let manager = manager_for(
            dir.path(),
            Arc::new(CountingDownloader::new(0, true)),
            Arc::new(Mutex::new(HashMap::new())),
        );
        let mut job = sample_job("job-abort");
        job.status = JobStatus::Running;
        manager.db.lock().unwrap().insert_job(&job).unwrap();
        let token = manager.mint_runner_token("job-abort");
        let aborted = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let probe = AbortProbe(Arc::clone(&aborted));
        let handle = tauri::async_runtime::spawn(async move {
            let _probe = probe;
            std::future::pending::<()>().await;
        });
        manager
            .running_tasks
            .lock()
            .unwrap()
            .insert("job-abort".into(), (token, handle));

        poison_running_tasks(&manager);

        manager.cancel("job-abort").await.unwrap();

        assert!(
            manager
                .running_tasks
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get("job-abort")
                .is_none(),
            "the poisoned map must not swallow the handle removal"
        );
        // Abort drops the task's future asynchronously; wait for the probe to
        // flip instead of asserting straight off the cancel call.
        let deadline = Instant::now() + Duration::from_secs(30);
        while Instant::now() < deadline {
            if aborted.load(std::sync::atomic::Ordering::SeqCst) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(
            aborted.load(std::sync::atomic::Ordering::SeqCst),
            "cancel must abort the runner, not just drop the handle"
        );
    }

    /// A relocation that cannot land has to name both ends: the destination the
    /// user must deal with, and the work dir holding the finished download —
    /// nothing in the UI ever shows that directory, so a bare "destination
    /// exists" leaves them with an undeliverable file and no way to find it.
    /// The blocked move must also leave both files alone.
    ///
    /// Value: protects=complete_relocation's failure message and its
    /// no-clobber behaviour; fails_when=the message drops the work path (the
    /// download is stranded invisibly) or the move overwrites the file already
    /// at the destination; why_new=the relocation tests cover a successful move
    /// and the ownership check, never the failure text; seam=none
    #[test]
    fn a_blocked_relocation_names_the_destination_and_the_stranded_product() {
        let dir = tempfile::tempdir().unwrap();
        let work_root = dir.path().join("work");
        let save_dir = dir.path().join("videos");
        std::fs::create_dir_all(&save_dir).unwrap();
        let manager = manager_for(
            dir.path(),
            Arc::new(CountingDownloader::new(0, true)),
            Arc::new(Mutex::new(HashMap::new())),
        );
        let mut job = sample_job("job-blocked");
        job.video_id = "BV1blocked".into();
        job.status = JobStatus::Running;
        manager.db.lock().unwrap().insert_job(&job).unwrap();

        let work = fsutil::work_dir_for(&work_root, "job-blocked");
        std::fs::create_dir_all(&work).unwrap();
        let product = work.join("demo.mp4");
        std::fs::write(&product, b"video").unwrap();
        let occupied = save_dir.join("demo.mp4");
        std::fs::write(&occupied, b"someone else's file").unwrap();

        let token = manager.mint_runner_token("job-blocked");
        let err = manager
            .complete_relocation("job-blocked", token, &job, &product, &save_dir, None)
            .unwrap_err();

        assert!(
            err.contains(&occupied.to_string_lossy().into_owned()),
            "the message must name the blocked destination: {err}"
        );
        assert!(
            err.contains(&product.to_string_lossy().into_owned()),
            "the message must name where the finished download sits: {err}"
        );
        // Read through `ok()` so a destination that a regression deleted fails
        // this assertion with its own message rather than a NotFound panic.
        assert_eq!(
            std::fs::read(&occupied).ok().as_deref(),
            Some(&b"someone else's file"[..]),
            "a blocked move must not touch the file already at the destination"
        );
        assert!(product.is_file(), "the product must stay in the work dir");
    }

    /// The same race one step later: the runner a pause aborted can already be
    /// inside the transfer. `abort()` cannot interrupt a synchronous stretch —
    /// here a blocking std mutex inside the mock; parking on a `Notify` await
    /// instead would let the abort land and never reach the error path — so the
    /// task survives to return the error its killed child produced. By then the
    /// user has resumed: that stale error must not fail the resumed job, delete
    /// the work dir its new runner is filling, or drive the progress bar.
    ///
    /// Value: protects=the StandDown arm of run_job's Err dispatch and the token
    /// check in the progress closure; fails_when=either is missing — the stale
    /// runner's "用户暂停下载" lands on the resumed job and its tick overwrites
    /// the row; why_new=no test reaches the Err path of a runner a resume
    /// superseded; seam=none
    // The gate guard held across the pause/resume awaits is the point: it keeps
    // the runner parked in its synchronous stretch until the test releases it.
    #[allow(clippy::await_holding_lock)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_superseded_runner_error_leaves_the_resumed_job_alone() {
        let dir = tempfile::tempdir().unwrap();
        let work_root = dir.path().join("work");
        let gate: Arc<Mutex<()>> = Arc::new(Mutex::new(()));
        let calls = Arc::new(AtomicUsize::new(0));

        /// Fails the way a killed yt-dlp does, but only on its first call and
        /// only once the test lets it out of the blocking stretch.
        struct StaleErrorMock {
            gate: Arc<Mutex<()>>,
            calls: Arc<AtomicUsize>,
            work_root: PathBuf,
            scratch: tempfile::TempDir,
        }
        #[async_trait]
        impl Downloader for StaleErrorMock {
            async fn run(
                &self,
                job: &DownloadJob,
                _token: u64,
                on_progress: Box<dyn Fn(ProgressUpdate) + Send>,
            ) -> Result<PathBuf, String> {
                let first = self.calls.fetch_add(1, Ordering::SeqCst) == 0;
                if first {
                    let work = fsutil::work_dir_for(&self.work_root, &job.id);
                    std::fs::create_dir_all(&work).map_err(|e| e.to_string())?;
                    std::fs::write(work.join("demo.f30064.mp4.part"), b"half")
                        .map_err(|e| e.to_string())?;
                    let _gate = self.gate.lock().unwrap();
                    on_progress(ProgressUpdate {
                        percent: 99.0,
                        ..Default::default()
                    });
                    return Err(stop_message(StopKind::Pause).into());
                }
                let path = self.scratch.path().join(format!("{}.mp4", job.id));
                std::fs::write(&path, b"mock").map_err(|e| e.to_string())?;
                Ok(path)
            }
        }

        // Built by hand rather than with manager_for: the progress events are
        // part of what this test asserts, so their receiver has to stay alive.
        let db = Db::open_with_outcome(&dir.path().join("jobs.db"))
            .unwrap()
            .0;
        let (emitter, mut rx) = ChannelProgressEmitter::new();
        let manager = DownloadManager::new_with_stop_flags(
            db,
            test_settings(dir.path()),
            Arc::new(StaleErrorMock {
                gate: Arc::clone(&gate),
                calls: Arc::clone(&calls),
                work_root: work_root.clone(),
                scratch: tempfile::tempdir().unwrap(),
            }) as Arc<dyn Downloader>,
            Arc::new(emitter),
            Arc::new(ChildRegistry::new()),
            work_root.clone(),
            Arc::new(Mutex::new(HashMap::new())),
        )
        .unwrap();

        let mut job = sample_job("job-stale-err");
        job.video_id = "BV1stale".into();
        manager.db.lock().unwrap().insert_job(&job).unwrap();

        // Let the runner get all the way into the transfer, then hold it there.
        let gate_guard = gate.lock().unwrap();
        manager.spawn_runner("job-stale-err".to_string());
        let part = fsutil::work_dir_for(&work_root, "job-stale-err").join("demo.f30064.mp4.part");
        for _ in 0..400 {
            if part.exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            part.exists(),
            "the first runner must reach the blocking stretch"
        );
        // Read the row without awaiting: the gate must stay in this thread's
        // hands until the pause/resume below has landed.
        assert_eq!(
            manager
                .db
                .lock()
                .unwrap()
                .get_job("job-stale-err")
                .unwrap()
                .status,
            JobStatus::Running,
            "the parked runner claimed the job before the transfer"
        );

        // The user pauses and resumes while it is parked: the marker is cleared,
        // the row goes back to Pending, and the resumed runner queues behind the
        // permit the parked one still holds.
        assert_eq!(
            manager.pause("job-stale-err").await.unwrap().status,
            JobStatus::Paused
        );
        assert_eq!(
            manager.resume("job-stale-err").await.unwrap().status,
            JobStatus::Pending
        );

        drop(gate_guard);
        wait_for_status(&manager, "job-stale-err", JobStatus::Done).await;

        let jobs = manager.list().unwrap();
        let done = jobs.iter().find(|j| j.id == "job-stale-err").unwrap();
        assert_eq!(
            done.status,
            JobStatus::Done,
            "the superseded runner's error must not fail the resumed job"
        );
        assert!(done.error.is_none());
        assert_eq!(
            calls.load(Ordering::SeqCst),
            2,
            "the parked runner plus the resumed one"
        );
        let events: Vec<_> = std::iter::from_fn(|| rx.try_recv().ok()).collect();
        assert!(
            !events
                .iter()
                .any(|e| (e.progress - 0.99).abs() < f64::EPSILON),
            "a superseded runner's progress tick must not reach the row or the UI"
        );
    }

    /// The compare-and-retire contract: a terminal write retires its own
    /// runner's token and leaves a newer runner's alone.
    ///
    /// Value: protects=retire_own_runner_token's compare-and-retire;
    /// fails_when=it removes by job id alone — any stale cleanup revokes the
    /// token of the runner that owns the job now, and that runner stands down
    /// silently; why_new=no test pinned the helper's contract (fail_job's own
    /// use of it sits in a window between its write and the retire that no
    /// deterministic test can hold open without breaking the documented lock
    /// order: parking on stop_flags and then reading the row is db → stop_flags
    /// reversed); seam=none
    #[test]
    fn retiring_a_token_only_removes_its_own() {
        let dir = tempfile::tempdir().unwrap();
        let manager = manager_for(
            dir.path(),
            Arc::new(CountingDownloader::new(0, true)),
            Arc::new(Mutex::new(HashMap::new())),
        );
        let stale = manager.mint_runner_token("job-retire");
        let owner = manager.mint_runner_token("job-retire");

        manager.retire_own_runner_token("job-retire", stale);
        assert!(
            owns_job(&manager.runner_tokens, "job-retire", owner),
            "a stale runner's cleanup must not revoke the current runner's token"
        );

        manager.retire_own_runner_token("job-retire", owner);
        assert!(
            !manager
                .runner_tokens
                .lock()
                .unwrap()
                .contains_key("job-retire"),
            "a runner retiring itself leaves no entry behind"
        );
    }

    /// A superseded runner finishing must not unregister the handle its
    /// successor registered: pause's immediate abort reads that handle.
    ///
    /// Value: protects=unregister_task's token guard (running_tasks holds
    /// (token, handle) pairs); fails_when=the removal keys on the job id alone —
    /// a stale runner drops the current runner's handle and the next pause
    /// loses its fast abort, falling back to the checkpoints; why_new=the map
    /// had no notion of which runner a handle belonged to; seam=none
    #[tokio::test]
    async fn a_superseded_runner_leaves_the_current_handle_registered() {
        let dir = tempfile::tempdir().unwrap();
        let manager = manager_for(
            dir.path(),
            Arc::new(CountingDownloader::new(0, true)),
            Arc::new(Mutex::new(HashMap::new())),
        );
        let stale = manager.mint_runner_token("job-handle");
        let owner = manager.mint_runner_token("job-handle");
        let handle = async_runtime::spawn(async {});
        manager
            .running_tasks
            .lock()
            .unwrap()
            .insert("job-handle".into(), (owner, handle));

        manager.unregister_task("job-handle", stale);
        assert!(
            manager
                .running_tasks
                .lock()
                .unwrap()
                .contains_key("job-handle"),
            "a superseded runner must not unregister the current runner's handle"
        );
        manager.unregister_task("job-handle", owner);
        assert!(manager.running_tasks.lock().unwrap().is_empty());
    }

    /// A real failure still takes the work dir with it: the fragments a failed
    /// attempt left behind are not a resumable product, and a retry starts the
    /// transfer over anyway. That rule used to sit in YtDlpDownloader's Err
    /// branch, where only a real yt-dlp process could exercise it; run_job
    /// applies it now, because the manager is what knows whether the error
    /// belongs to the job's current owner.
    ///
    /// Value: protects=the None arm of run_job's Err dispatch (work-dir removal
    /// plus Failed carrying the downloader's message); fails_when=the removal is
    /// dropped — a failed job keeps the fragments it will never resume from;
    /// why_new=the downloader-side rule had no behavioural test, only a unit
    /// test of the pure predicate that no longer decides anything; seam=none
    #[tokio::test]
    async fn a_real_error_removes_the_work_dir_and_fails_the_job() {
        let dir = tempfile::tempdir().unwrap();
        let work_root = dir.path().join("work");
        struct FailingMock {
            work_root: PathBuf,
        }
        #[async_trait]
        impl Downloader for FailingMock {
            async fn run(
                &self,
                job: &DownloadJob,
                _token: u64,
                _on_progress: Box<dyn Fn(ProgressUpdate) + Send>,
            ) -> Result<PathBuf, String> {
                let work = fsutil::work_dir_for(&self.work_root, &job.id);
                std::fs::create_dir_all(&work).map_err(|e| e.to_string())?;
                std::fs::write(work.join("demo.f30064.mp4.part"), b"half")
                    .map_err(|e| e.to_string())?;
                Err("mock boom".into())
            }
        }

        let (manager, _rx) = test_manager(
            dir.path(),
            &work_root,
            Arc::new(FailingMock {
                work_root: work_root.clone(),
            }) as Arc<dyn Downloader>,
        );
        let job = manager.enqueue(sample_job("job-err"), false).unwrap();
        wait_for_status(&manager, &job.id, JobStatus::Failed).await;

        let jobs = manager.list().unwrap();
        let failed = jobs.iter().find(|j| j.id == job.id).unwrap();
        assert_eq!(failed.error.as_deref(), Some("mock boom"));
        assert!(
            !fsutil::work_dir_for(&work_root, &job.id).exists(),
            "a real error must not leave the failed attempt's fragments behind"
        );
    }

    /// The reported pause/resume race. `abort()` can only reach a runner at its
    /// next await, so one parked in a synchronous stretch — here the settings
    /// lock `effective_save_dir()` takes on the way to the start section, the same class
    /// of stall as a slow `check_save_dir_writable` — survives the pause. By the
    /// time it wakes the user has resumed: the Pause marker is gone and the row
    /// is back to Pending. The stale runner must not read that as its cue to
    /// write Running and start a second transfer for a job it no longer owns.
    ///
    /// resume() itself is not called: the runner it spawns would finish the job
    /// and hide what the stale one does. The test applies resume's row state
    /// directly (the mirror of pause_error_path_never_marks_failed) so that the
    /// retired runner token — not the marker — is what stops the stale runner.
    ///
    /// Value: protects=the runner token minted by spawn_runner, retired by
    /// pause/resume/retry/cancel and checked in run_job's start section;
    /// fails_when=that check is missing — the stale runner writes Running and
    /// starts a second download; why_new=the existing pause-race tests park the
    /// *command* (a lock the test holds), never the runner itself; seam=none
    // The settings guard held across the pause await is the point: it keeps the
    // runner parked before its start section until the test releases it.
    #[allow(clippy::await_holding_lock)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_superseded_runner_never_restarts_a_resumed_job() {
        let dir = tempfile::tempdir().unwrap();
        let downloader = Arc::new(CountingDownloader::new(0, true));
        let flags: StopFlags = Arc::new(Mutex::new(HashMap::new()));
        let manager = manager_for(dir.path(), downloader.clone(), flags.clone());
        let mut job = sample_job("job-superseded");
        job.video_id = "BV1sup".into();
        manager.db.lock().unwrap().insert_job(&job).unwrap();

        // Park the runner before its start critical section, with a positive
        // signal that it is really parked there: it takes the only permit
        // before `effective_save_dir()` and never yields in between (tokio can only drop
        // an aborted task at a yield point), so a permit count of zero means
        // the pause below cannot "win" by dropping a task that never started.
        let settings_guard = manager.settings.lock().unwrap();
        manager.spawn_runner("job-superseded".to_string());
        for _ in 0..400 {
            if manager.semaphore.available_permits() == 0 {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(
            manager.semaphore.available_permits(),
            0,
            "the runner must have claimed the permit"
        );

        // The user pauses — marker raised, row Paused, runner token retired —
        // and then resumes.
        assert_eq!(
            manager.pause("job-superseded").await.unwrap().status,
            JobStatus::Paused
        );
        {
            let db = manager.db.lock().unwrap();
            let mut j = db.get_job("job-superseded").unwrap();
            j.status = JobStatus::Pending;
            db.update_job(&j).unwrap();
        }
        flags.lock().unwrap().remove("job-superseded");
        drop(settings_guard);

        // The permit coming back is the runner's own completion signal: the
        // task that took it has returned (standing down), so the outcome below
        // is settled rather than a guess at how long it needs.
        for _ in 0..400 {
            let finished = manager.semaphore.available_permits() == 1;
            if finished {
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(
            manager.semaphore.available_permits(),
            1,
            "the parked runner must have finished"
        );
        let jobs = manager.list().unwrap();
        let j = jobs.iter().find(|j| j.id == "job-superseded").unwrap();
        assert_eq!(
            j.status,
            JobStatus::Pending,
            "a runner a pause superseded must not write Running"
        );
        assert!(
            downloader.runs.lock().unwrap().is_empty(),
            "a runner a pause superseded must not start a download"
        );
    }

    /// Serializes the tests that swap the process-wide panic hook: the swap is
    /// global, so two of them must not interleave.
    static PANIC_HOOK_LOCK: Mutex<()> = Mutex::new(());

    /// Break the manager's db lock the way a panicking holder would. The panic
    /// is the point — a std mutex only reports failure that way — so it is
    /// silenced to keep the test output clean.
    fn poison_db(manager: &DownloadManager) {
        let _serialized = PANIC_HOOK_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let db = Arc::clone(&manager.db);
        let hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(|_| {}));
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            let _guard = db.lock().unwrap();
            panic!("poison the db lock for the failure-path test");
        }));
        std::panic::set_hook(hook);
        assert!(panicked.is_err());
        assert!(manager.db.lock().is_err(), "the db lock must be poisoned");
    }

    /// Same poison for the task map: plain ids and handles, sound data, so
    /// recovery (not skipping) is the right reaction there too.
    fn poison_running_tasks(manager: &DownloadManager) {
        let _serialized = PANIC_HOOK_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let tasks = Arc::clone(&manager.running_tasks);
        let hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(|_| {}));
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            let _guard = tasks.lock().unwrap();
            panic!("poison the task map for the failure-path test");
        }));
        std::panic::set_hook(hook);
        assert!(panicked.is_err());
        assert!(
            manager.running_tasks.lock().is_err(),
            "the task map lock must be poisoned"
        );
    }

    /// Capture tracing output emitted on this thread while `f` runs, so a test
    /// can pin the level of a swallowed write failure without sharing the
    /// process-wide capture buffer that parallel tests write into.
    fn capture_logs(f: impl FnOnce()) -> String {
        let capture = crate::test_tracing::ThreadLogCapture::new();
        f();
        capture.logs()
    }

    /// A pause that fails after raising its marker must retract it: the leaked
    /// marker parks the live runner at its next checkpoint (ReturnSilently)
    /// while the row stays Running with nothing to resume it — and the UI's
    /// 继续 then refuses with "只能继续已暂停的任务".
    ///
    /// Value: protects=the retract-on-any-failure wrapper around the work
    /// pause() does after raising its marker (row read and write included);
    /// fails_when=the marker outlives a failed command — the runner stops
    /// silently at its next checkpoint and nothing can restart it;
    /// why_new=the only covered failure was a vanished row, handled by hand at
    /// its one site; the lock and row-read failures were never pinned;
    /// seam=none
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_failed_pause_leaves_no_stop_marker() {
        let dir = tempfile::tempdir().unwrap();
        let flags: StopFlags = Arc::new(Mutex::new(HashMap::new()));
        let manager = manager_for(
            dir.path(),
            Arc::new(CountingDownloader::new(0, true)),
            flags.clone(),
        );
        let mut job = sample_job("job-pause-fail");
        job.video_id = "BV1pf".into();
        job.status = JobStatus::Running;
        manager.db.lock().unwrap().insert_job(&job).unwrap();

        let _hook = terminal_write_hook::arm("job-pause-fail");

        // Park pause() between its marker insert and the row write — the
        // children lock is what it takes next — then let the armed hook drop
        // the row so the write misses (poisoning can no longer fail it).
        let children_guard = manager.children.lock().unwrap();
        let pausing = manager.clone();
        let rt = tokio::runtime::Handle::current();
        let handle = std::thread::spawn(move || rt.block_on(pausing.pause("job-pause-fail")));
        for _ in 0..400 {
            if stop_kind_of(&flags, "job-pause-fail") == Some(StopKind::Pause) {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(
            stop_kind_of(&flags, "job-pause-fail"),
            Some(StopKind::Pause)
        );
        drop(children_guard);

        let err = handle.join().unwrap().unwrap_err().to_string();
        assert!(
            err.contains(crate::db::MISSING_JOB_MESSAGE),
            "unexpected: {err}"
        );
        assert!(
            stop_kind_of(&flags, "job-pause-fail").is_none(),
            "a failed pause must not leave its marker behind"
        );
    }

    /// Cancel raises its marker before the id is even validated, so the same
    /// rule holds: a cancel that cannot write the row must retract it, or the
    /// marker outlives the job as a poison pill for whatever runs next. The
    /// injected failure is the terminal write missing its row (the hook drops
    /// it between the read and the update): poisoning can no longer fail this
    /// write now that cancel recovers the guard via `lock_db`.
    ///
    /// Value: protects=cancel()'s retract-on-any-failure wrapper; fails_when=the
    /// marker survives a failed cancel; why_new=only the unknown-id and Done-row
    /// paths were covered, and both removed the marker by hand;
    /// seam=terminal_write_hook (drops the row so the terminal write misses)
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_failed_cancel_leaves_no_stop_marker() {
        let dir = tempfile::tempdir().unwrap();
        let flags: StopFlags = Arc::new(Mutex::new(HashMap::new()));
        let manager = manager_for(
            dir.path(),
            Arc::new(CountingDownloader::new(0, true)),
            flags.clone(),
        );
        let mut job = sample_job("job-cancel-fail");
        job.video_id = "BV1cf".into();
        job.status = JobStatus::Running;
        manager.db.lock().unwrap().insert_job(&job).unwrap();

        let _hook = terminal_write_hook::arm("job-cancel-fail");

        let children_guard = manager.children.lock().unwrap();
        let cancelling = manager.clone();
        let rt = tokio::runtime::Handle::current();
        let handle = std::thread::spawn(move || rt.block_on(cancelling.cancel("job-cancel-fail")));
        for _ in 0..400 {
            if stop_kind_of(&flags, "job-cancel-fail") == Some(StopKind::Cancel) {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(
            stop_kind_of(&flags, "job-cancel-fail"),
            Some(StopKind::Cancel)
        );
        drop(children_guard);

        let err = handle.join().unwrap().unwrap_err().to_string();
        assert!(
            err.contains(crate::db::MISSING_JOB_MESSAGE),
            "unexpected: {err}"
        );
        assert!(
            stop_kind_of(&flags, "job-cancel-fail").is_none(),
            "a failed cancel must not leave its marker behind"
        );
    }

    /// A panic while holding the db lock poisons it for good: every later
    /// `lock()` reports poisoned until restart. The terminal Failed write is
    /// the panic path's last stand against a row frozen at Running, so it must
    /// recover the guard instead of erroring out behind `map_err(lock_err)`.
    ///
    /// Value: protects=poison recovery (lock_db) on fail_job's terminal write;
    /// fails_when=a poisoned db lock also freezes the Failed row —
    /// try_fail_job's write cannot re-acquire the lock and the swallow hides
    /// it; why_new=the panic wrapper from the stderr-tail fix assumes the
    /// Failed write lands, but a panic under the db lock poisoned it and no
    /// recovery existed; seam=none
    #[test]
    fn a_poisoned_db_lock_still_lands_the_failed_row() {
        let dir = tempfile::tempdir().unwrap();
        let (manager, _rx) = test_manager(
            dir.path(),
            &dir.path().join("work"),
            Arc::new(MockDownloader::failure()),
        );
        let mut job = sample_job("job-poison-fail");
        job.status = JobStatus::Running;
        manager.db.lock().unwrap().insert_job(&job).unwrap();
        let token = manager.mint_runner_token("job-poison-fail");

        poison_db(&manager);
        manager.try_fail_job("job-poison-fail", token, "boom");

        let row = manager
            .db
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_job("job-poison-fail")
            .unwrap();
        assert_eq!(
            row.status,
            JobStatus::Failed,
            "the terminal write must land through the poisoned lock"
        );
        assert_eq!(row.error.as_deref(), Some("boom"));
    }

    /// The cancel arbitration extended to pause: a poisoned db lock must not
    /// freeze pause's row write either — the preliminary guard in `pause()`
    /// and the authoritative re-read in `pause_marked` both recover via
    /// `lock_db`, so the row still lands Paused (a live Paused row
    /// legitimately keeps its marker until resume).
    #[tokio::test]
    async fn a_poisoned_db_lock_still_lands_the_pause_row() {
        let dir = tempfile::tempdir().unwrap();
        let (manager, _rx) = test_manager(
            dir.path(),
            &dir.path().join("work"),
            Arc::new(MockDownloader::failure()),
        );
        let mut job = sample_job("job-poison-pause");
        job.status = JobStatus::Running;
        manager.db.lock().unwrap().insert_job(&job).unwrap();

        poison_db(&manager);
        let paused = manager.pause("job-poison-pause").await.unwrap();

        assert_eq!(paused.status, JobStatus::Paused);
        let row = manager
            .db
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_job("job-poison-pause")
            .unwrap();
        assert_eq!(
            row.status,
            JobStatus::Paused,
            "the pause write must land through the poisoned lock"
        );
        assert_eq!(row.error, None);
    }

    /// A panic under the db lock poisons it for the rest of the process. The
    /// user must still be able to list, enqueue, retry and resume — otherwise
    /// one internal error bricks the app until a restart.
    ///
    /// Value: protects=lock_db on list/enqueue/retry/resume (and the other
    /// user-facing db reads/writes); fails_when=any of them goes through
    /// `map_err(lock_err)` and reports "lock poisoned"; why_new=the post-0.4.2
    /// review found poison recovery limited to the terminal writes;
    /// seam=none
    #[tokio::test]
    async fn a_poisoned_db_lock_does_not_brick_user_actions() {
        let dir = tempfile::tempdir().unwrap();
        let (manager, _rx) = test_manager(
            dir.path(),
            &dir.path().join("work"),
            Arc::new(MockDownloader::failure()),
        );
        let mut failed = sample_job("job-poison-retry");
        failed.status = JobStatus::Failed;
        failed.video_id = "BV1retry".into();
        manager.db.lock().unwrap().insert_job(&failed).unwrap();
        let mut paused = sample_job("job-poison-resume");
        paused.status = JobStatus::Paused;
        paused.video_id = "BV1resume".into();
        manager.db.lock().unwrap().insert_job(&paused).unwrap();

        poison_db(&manager);

        let listed = manager
            .list()
            .expect("list must survive a poisoned db lock");
        assert_eq!(listed.len(), 2);

        let mut fresh = sample_job("job-poison-enqueue");
        fresh.video_id = "BV1fresh".into();
        manager
            .enqueue_classified(&mut fresh, false)
            .expect("enqueue must survive a poisoned db lock");

        let retried = manager.retry("job-poison-retry").expect("retry");
        assert_eq!(retried.status, JobStatus::Pending);

        let resumed = manager.resume("job-poison-resume").await.expect("resume");
        assert_eq!(resumed.status, JobStatus::Pending);

        // The skip-existing prediction and the conflict probe are the other
        // db reads on the enqueue path; they must recover as well.
        manager.settings.lock().unwrap().skip_existing = true;
        let mut skip = sample_job("job-poison-skip");
        skip.video_id = "BV1skip".into();
        manager
            .enqueue_classified(&mut skip, false)
            .expect("skip-existing enqueue");
        manager
            .check_conflict(
                "bilibili",
                "BV1fresh",
                &[1],
                "80",
                None,
                "clip",
                "",
                "%(title)s.%(ext)s",
            )
            .expect("conflict probe");

        // Delete and clear are user actions on the same poisoned lock.
        manager
            .delete("job-poison-enqueue", false)
            .await
            .expect("delete");
        manager.clear_finished().expect("clear finished");
    }

    /// Same rule for the terminal Done write in complete_relocation: its
    /// `if let Ok(db) = self.db.lock()` swallowed a poisoned lock silently and
    /// returned Ok, delivering the file while the row stayed Running forever.
    ///
    /// Value: protects=poison recovery (lock_db) on complete_relocation's Done
    /// write; fails_when=a poisoned db lock strands the row at Running after
    /// the product already moved; why_new=the write was guarded by `if let
    /// Ok`, so poison looked like success; seam=none
    #[test]
    fn a_poisoned_db_lock_still_lands_the_done_row() {
        let dir = tempfile::tempdir().unwrap();
        let work_root = dir.path().join("work");
        let save_dir = dir.path().join("videos");
        std::fs::create_dir_all(&save_dir).unwrap();
        let (manager, _rx) = test_manager(
            &save_dir,
            &work_root,
            Arc::new(MockDownloader::success(0.0)),
        );
        let mut job = sample_job("job-poison-done");
        job.status = JobStatus::Running;
        manager.db.lock().unwrap().insert_job(&job).unwrap();
        let token = manager.mint_runner_token("job-poison-done");
        let work = fsutil::work_dir_for(&work_root, "job-poison-done");
        std::fs::create_dir_all(&work).unwrap();
        let product = work.join("demo.mp4");
        std::fs::write(&product, b"video").unwrap();

        poison_db(&manager);
        manager
            .complete_relocation("job-poison-done", token, &job, &product, &save_dir, None)
            .unwrap();

        let row = manager
            .db
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_job("job-poison-done")
            .unwrap();
        assert_eq!(
            row.status,
            JobStatus::Done,
            "the Done write must land through the poisoned lock"
        );
        assert!(save_dir.join("demo.mp4").is_file());
    }

    /// Same rule for cancel's terminal write: cancel_marked acquired the db
    /// with `map_err(lock_err)`, so a poisoned lock failed the very write that
    /// was supposed to retire the row after a panic — the cancel errored out
    /// and the row stayed active.
    ///
    /// Value: protects=poison recovery (lock_db) on cancel_marked's terminal
    /// write; fails_when=a poisoned db lock freezes the cancel write too — the
    /// command fails with "lock poisoned" and the row never leaves its active
    /// status; why_new=fail_job and complete_relocation recovered the guard,
    /// but cancel's Failed write stayed on `map_err(lock_err)` behind the
    /// poisoned-lock fault injection of the marker test; seam=none
    #[tokio::test]
    async fn a_poisoned_db_lock_still_lands_the_cancel_row() {
        let dir = tempfile::tempdir().unwrap();
        let (manager, _rx) = test_manager(
            dir.path(),
            &dir.path().join("work"),
            Arc::new(MockDownloader::failure()),
        );
        let mut job = sample_job("job-poison-cancel");
        job.status = JobStatus::Running;
        manager.db.lock().unwrap().insert_job(&job).unwrap();

        poison_db(&manager);
        let cancelled = manager.cancel("job-poison-cancel").await.unwrap();

        assert_eq!(cancelled.status, JobStatus::Failed);
        let row = manager
            .db
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_job("job-poison-cancel")
            .unwrap();
        assert_eq!(
            row.status,
            JobStatus::Failed,
            "the cancel write must land through the poisoned lock"
        );
        assert_eq!(row.error.as_deref(), Some(stop_message(StopKind::Cancel)));
    }

    /// The try_* wrappers swallow a failed status write to keep the caller
    /// alive, but that swallow is exactly what hid the frozen-row failures: a
    /// write that cannot land must be visible at error level, not debug.
    ///
    /// Value: protects=error-level visibility of swallowed terminal-write
    /// failures (try_fail_job and siblings); fails_when=the trace is demoted
    /// to debug (invisible in release logs) or dropped; why_new=the swallow
    /// existed with only a debug trace, so the failure that freezes rows never
    /// surfaced; seam=none
    #[test]
    fn terminal_write_failures_log_at_error_level() {
        let dir = tempfile::tempdir().unwrap();
        let (manager, _rx) = test_manager(
            dir.path(),
            &dir.path().join("work"),
            Arc::new(MockDownloader::failure()),
        );
        // Each try_* path needs a real owned job whose row then vanishes:
        // fail_job's ownership check stands down for unknown jobs without
        // erroring, and only a missing row makes the write path fail.
        // (try_cancel → cancel() has no ownership check; a missing row is
        // enough to make its write fail.)
        let mut tokens = Vec::new();
        for id in ["job-log-fail", "job-log-fail-dl", "job-log-cancel"] {
            let mut job = sample_job(id);
            job.status = JobStatus::Running;
            manager.db.lock().unwrap().insert_job(&job).unwrap();
            if id != "job-log-cancel" {
                tokens.push(manager.mint_runner_token(id));
            }
            manager.db.lock().unwrap().delete_job(id).unwrap();
        }

        let text = capture_logs(|| {
            manager.try_fail_job("job-log-fail", tokens[0], "boom");
            manager.try_fail_download("job-log-fail-dl", tokens[1], "boom");
            // try_cancel is async (the kill path awaits); drive it on a
            // throwaway current-thread runtime — this test stays sync.
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(manager.try_cancel("job-log-cancel"));
        });

        let lines: Vec<&str> = text.lines().collect();
        for id in ["job-log-fail", "job-log-fail-dl", "job-log-cancel"] {
            assert!(
                lines.iter().any(|l| l.starts_with("ERROR")
                    && l.contains("状态写入失败")
                    && l.contains(id)),
                "missing error-level trace for {id}:\n{text}"
            );
            assert!(
                !lines.iter().any(|l| l.starts_with("DEBUG")
                    && l.contains("状态写入失败")
                    && l.contains(id)),
                "swallowed write failure must not log at debug:\n{text}"
            );
        }
    }

    /// Value: protects=the startup keep-list wiring — paused (and failed) rows
    /// keep their work dirs, done rows do not; fails_when=the keep predicate
    /// drops Paused (its `.part` files would be deleted on next launch);
    /// why_new=build_app_state needs an AppHandle, so the pure keep predicate
    /// had no test; seam=none
    #[test]
    fn work_dir_keep_ids_covers_every_non_terminal_status() {
        let mut jobs = Vec::new();
        for (id, status) in [
            ("j-pending", JobStatus::Pending),
            ("j-running", JobStatus::Running),
            ("j-paused", JobStatus::Paused),
            ("j-failed", JobStatus::Failed),
            ("j-done", JobStatus::Done),
        ] {
            let mut job = sample_job(id);
            job.status = status;
            jobs.push(job);
        }
        let kept = work_dir_keep_ids(&jobs);
        for id in ["j-pending", "j-running", "j-paused", "j-failed"] {
            assert!(
                kept.contains(&id.to_string()),
                "{id} must keep its work dir"
            );
        }
        assert!(!kept.contains(&"j-done".to_string()));
    }

    /// The offline package rides the product's relocation: artifacts move
    /// beside the final file, follow the `" (n)"` copy suffix, and the
    /// per-artifact manifest persists on the Done row.
    #[tokio::test]
    async fn complete_relocation_moves_the_offline_package_and_keeps_the_suffix() {
        use crate::models::{PackageArtifact, PackageArtifactKind};
        let dir = tempfile::tempdir().unwrap();
        let save_dir = dir.path().join("save");
        let work_root = dir.path().join("work");
        std::fs::create_dir_all(&save_dir).unwrap();
        std::fs::write(save_dir.join("demo.mp4"), b"existing").unwrap();
        let (manager, _rx) = test_manager(
            &save_dir,
            &work_root,
            Arc::new(MockDownloader::failure()) as Arc<dyn Downloader>,
        );
        let mut job = sample_job("job-pkg-reloc");
        job.video_id = "BV1A".into();
        job.output_template = "%(title)s.%(ext)s".into();
        job.status = JobStatus::Running;
        manager.db.lock().unwrap().insert_job(&job).unwrap();
        let token = manager.mint_runner_token("job-pkg-reloc");
        let work = fsutil::work_dir_for(&work_root, "job-pkg-reloc");
        std::fs::create_dir_all(&work).unwrap();
        let product = work.join("demo.mp4");
        std::fs::write(&product, b"video B").unwrap();
        std::fs::write(work.join("demo.zh-Hans.srt"), b"srt").unwrap();
        std::fs::write(work.join("demo.danmaku.ass"), b"Title: demo\nDialogue: x").unwrap();
        std::fs::write(work.join("demo-poster.jpg"), b"jpg").unwrap();
        std::fs::write(work.join("demo.nfo"), b"<thumb>demo-poster.jpg</thumb>").unwrap();
        let package = Some(OfflinePackage {
            artifacts: vec![
                PackageArtifact {
                    kind: PackageArtifactKind::Subtitle,
                    status: PackageArtifactStatus::Done,
                    files: vec!["demo.zh-Hans.srt".into()],
                    message: None,
                },
                PackageArtifact {
                    kind: PackageArtifactKind::Danmaku,
                    status: PackageArtifactStatus::Done,
                    files: vec!["demo.danmaku.ass".into()],
                    message: None,
                },
                PackageArtifact {
                    kind: PackageArtifactKind::Cover,
                    status: PackageArtifactStatus::Done,
                    files: vec!["demo-poster.jpg".into()],
                    message: None,
                },
                PackageArtifact {
                    kind: PackageArtifactKind::Nfo,
                    status: PackageArtifactStatus::Done,
                    files: vec!["demo.nfo".into()],
                    message: None,
                },
            ],
            generated_at: Some("2026-12-30 00:00:00".into()),
        });

        manager
            .complete_relocation("job-pkg-reloc", token, &job, &product, &save_dir, package)
            .unwrap();

        assert_eq!(
            std::fs::read(save_dir.join("demo (1).mp4")).unwrap(),
            b"video B"
        );
        assert_eq!(
            std::fs::read(save_dir.join("demo (1).zh-Hans.srt")).unwrap(),
            b"srt"
        );
        assert_eq!(
            std::fs::read_to_string(save_dir.join("demo (1).danmaku.ass")).unwrap(),
            "Title: demo (1)\nDialogue: x"
        );
        assert_eq!(
            std::fs::read_to_string(save_dir.join("demo (1).nfo")).unwrap(),
            "<thumb>demo (1)-poster.jpg</thumb>",
            "the NFO's thumb must follow the renamed cover"
        );
        assert_eq!(
            std::fs::read(save_dir.join("demo (1)-poster.jpg")).unwrap(),
            b"jpg"
        );
        assert!(!work.join("demo.zh-Hans.srt").exists());
        let row = manager.db.lock().unwrap().get_job("job-pkg-reloc").unwrap();
        assert_eq!(row.status, JobStatus::Done);
        let stored = row.package.expect("manifest persisted on the done row");
        assert_eq!(
            stored.artifacts[0].files,
            vec!["demo (1).zh-Hans.srt".to_string()]
        );
        assert_eq!(
            stored.artifacts[1].files,
            vec!["demo (1).danmaku.ass".to_string()]
        );
        assert_eq!(
            stored.artifacts[2].files,
            vec!["demo (1)-poster.jpg".to_string()]
        );
        assert_eq!(stored.artifacts[3].files, vec!["demo (1).nfo".to_string()]);
        assert_eq!(stored.generated_at.as_deref(), Some("2026-12-30 00:00:00"));
    }

    /// Deleting a done job's file also removes the package files its
    /// manifest lists — and never anything the manifest does not name, nor
    /// a manifest name that is not a bare file name.
    #[tokio::test]
    async fn delete_with_file_removes_manifest_sidecars_only() {
        use crate::models::{PackageArtifact, PackageArtifactKind};
        let dir = tempfile::tempdir().unwrap();
        let save_dir = dir.path().join("save");
        std::fs::create_dir_all(&save_dir).unwrap();
        let (manager, _rx) = test_manager(
            &save_dir,
            &dir.path().join("work"),
            Arc::new(MockDownloader::failure()) as Arc<dyn Downloader>,
        );
        let video = save_dir.join("demo.mp4");
        std::fs::write(&video, b"video").unwrap();
        std::fs::write(save_dir.join("demo.zh-Hans.srt"), b"srt").unwrap();
        std::fs::write(save_dir.join("demo.nfo"), b"nfo").unwrap();
        std::fs::write(save_dir.join("keep.txt"), b"keep").unwrap();
        // Something one directory up that a `../escape` manifest entry
        // would hit if the bare-name guard were missing.
        let outside = dir.path().join("escape.txt");
        std::fs::write(&outside, b"keep").unwrap();
        let mut job = sample_job("job-pkg-delete");
        job.status = JobStatus::Done;
        job.progress = 1.0;
        job.output_path = Some(video.to_string_lossy().into());
        job.package = Some(OfflinePackage {
            artifacts: vec![
                PackageArtifact {
                    kind: PackageArtifactKind::Subtitle,
                    status: PackageArtifactStatus::Done,
                    files: vec!["demo.zh-Hans.srt".into()],
                    message: None,
                },
                PackageArtifact {
                    kind: PackageArtifactKind::Nfo,
                    status: PackageArtifactStatus::Done,
                    files: vec!["demo.nfo".into()],
                    message: None,
                },
                PackageArtifact {
                    kind: PackageArtifactKind::Cover,
                    status: PackageArtifactStatus::Done,
                    files: vec!["../escape.txt".into()],
                    message: None,
                },
            ],
            generated_at: None,
        });
        manager.db.lock().unwrap().insert_job(&job).unwrap();

        manager.delete("job-pkg-delete", true).await.unwrap();

        assert!(!video.exists());
        assert!(!save_dir.join("demo.zh-Hans.srt").exists());
        assert!(!save_dir.join("demo.nfo").exists());
        assert!(save_dir.join("keep.txt").exists(), "unlisted files stay");
        assert!(
            outside.exists(),
            "manifest names outside the video dir are ignored"
        );
    }

    /// Generation is gated: no deps (tests' default), setting off, audio-only
    /// and non-Bilibili jobs never reach the network.
    #[tokio::test]
    async fn offline_package_gates_on_deps_setting_and_platform() {
        let dir = tempfile::tempdir().unwrap();
        let save_dir = dir.path().join("save");
        std::fs::create_dir_all(&save_dir).unwrap();
        let (mut manager, _rx) = test_manager(
            &save_dir,
            &dir.path().join("work"),
            Arc::new(MockDownloader::failure()) as Arc<dyn Downloader>,
        );
        let work = dir.path().join("work").join("gate");
        std::fs::create_dir_all(&work).unwrap();
        let path = work.join("demo.mp4");
        std::fs::write(&path, b"v").unwrap();
        let job = sample_job("gate");
        assert!(
            manager.build_offline_package(&job, &path).await.is_none(),
            "no deps → generation off"
        );

        manager.enable_offline_package(OfflinePackageDeps {
            client: crate::test_http_client(),
            auth: Arc::new(AuthManager::new(dir.path().join("cache"))),
        });
        assert!(
            manager.build_offline_package(&job, &path).await.is_none(),
            "setting off → generation off"
        );

        let mut settings = test_settings(&save_dir);
        settings.offline_package_enabled = true;
        manager.update_settings(settings).unwrap();
        let mut audio = sample_job("gate-audio");
        audio.audio_format = Some("m4a".into());
        assert!(manager.build_offline_package(&audio, &path).await.is_none());
        let mut youtube = sample_job("gate-yt");
        youtube.platform = "youtube".into();
        assert!(
            manager
                .build_offline_package(&youtube, &path)
                .await
                .is_none()
        );
    }

    /// Nested templates put the product under a subdirectory of the save
    /// dir; the package artifacts must land beside it there, not at the root.
    #[tokio::test]
    async fn complete_relocation_keeps_the_package_beside_a_nested_product() {
        use crate::models::{PackageArtifact, PackageArtifactKind};
        let dir = tempfile::tempdir().unwrap();
        let save_dir = dir.path().join("save");
        let work_root = dir.path().join("work");
        std::fs::create_dir_all(&save_dir).unwrap();
        let (manager, _rx) = test_manager(
            &save_dir,
            &work_root,
            Arc::new(MockDownloader::failure()) as Arc<dyn Downloader>,
        );
        let mut job = sample_job("job-pkg-nested");
        job.video_id = "BV1N".into();
        job.output_template = "%(uploader)s/%(title)s [%(id)s].%(ext)s".into();
        job.status = JobStatus::Running;
        manager.db.lock().unwrap().insert_job(&job).unwrap();
        let token = manager.mint_runner_token("job-pkg-nested");
        let work = fsutil::work_dir_for(&work_root, "job-pkg-nested");
        let nested = work.join("UP");
        std::fs::create_dir_all(&nested).unwrap();
        let product = nested.join("demo [BV1N].mp4");
        std::fs::write(&product, b"video").unwrap();
        std::fs::write(nested.join("demo [BV1N].nfo"), b"nfo").unwrap();
        let package = Some(OfflinePackage {
            artifacts: vec![PackageArtifact {
                kind: PackageArtifactKind::Nfo,
                status: PackageArtifactStatus::Done,
                files: vec!["demo [BV1N].nfo".into()],
                message: None,
            }],
            generated_at: None,
        });

        manager
            .complete_relocation("job-pkg-nested", token, &job, &product, &save_dir, package)
            .unwrap();

        let dest_dir = save_dir.join("UP");
        assert!(dest_dir.join("demo [BV1N].mp4").is_file());
        assert_eq!(
            std::fs::read(dest_dir.join("demo [BV1N].nfo")).unwrap(),
            b"nfo"
        );
        assert!(
            !save_dir.join("demo [BV1N].nfo").exists(),
            "the artifact must not land at the save-dir root"
        );
    }
}
