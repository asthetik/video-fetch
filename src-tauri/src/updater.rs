//! In-app update check, background download and confirmed install.
//!
//! One service owns the only copy of the update state. Checks and downloads
//! run in the background; the verified package stays in memory until the user
//! confirms the restart, so the frontend only renders snapshots and events
//! and a recreated window never loses a ready update.

use std::any::Any;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_updater::{Update, UpdaterExt};

use crate::error::{AppError, AppResult};
use crate::models::{AppSettings, DownloadJob, JobStatus};

/// Emitted on every visible state change and on whole-percent progress
/// updates; payload is the same [`UpdateStatus`] snapshot the commands return.
pub const UPDATE_STATUS_EVENT: &str = "update://status";

/// Wait before the first background check so launch work is not competing
/// with the update request.
pub const FIRST_CHECK_DELAY: Duration = Duration::from_secs(30);
/// Background check cadence while the app keeps running.
pub const CHECK_INTERVAL: Duration = Duration::from_secs(6 * 60 * 60);

const MSG_UNSUPPORTED: &str = "当前安装方式不支持应用内自动更新";
const MSG_NOTHING_TO_INSTALL: &str = "当前没有已下载的更新";
const MSG_NOTHING_TO_DOWNLOAD: &str = "当前没有可下载的更新";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdatePhase {
    #[default]
    Idle,
    Checking,
    UpToDate,
    Available,
    Downloading,
    Ready,
    Error,
    Installing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdateErrorKind {
    Check,
    Download,
    Install,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateStatus {
    pub phase: UpdatePhase,
    pub error_kind: Option<UpdateErrorKind>,
    pub current_version: String,
    pub available_version: Option<String>,
    pub notes: Option<String>,
    /// 0-100 while downloading with a known Content-Length; `None` otherwise.
    pub progress: Option<u8>,
    pub auto_update_enabled: bool,
    pub supported: bool,
    /// Running + pending download jobs; the install confirmation relies on it.
    pub active_jobs: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum InstallOutcome {
    Started,
    Blocked { active_jobs: u32 },
}

/// Whether this install can apply updates in place. Debug builds share no
/// release identity and must never pull a release package; Linux only
/// self-updates when running as an AppImage, which carries the executable
/// path the updater replaces (deb installs go through the package manager).
pub fn update_supported(is_debug: bool, target_linux: bool, appimage_env: bool) -> bool {
    !is_debug && (!target_linux || appimage_env)
}

/// Active download jobs: running or queued. Paused rows are not counted —
/// they survive a restart as paused and remain resumable either way.
pub fn active_job_count(jobs: &[DownloadJob]) -> u32 {
    jobs.iter()
        .filter(|job| matches!(job.status, JobStatus::Running | JobStatus::Pending))
        .count() as u32
}

/// The Windows installer is launched only after `on_before_exit`; macOS and
/// Linux restart through `request_restart`, which runs `RunEvent::Exit`.
pub trait UpdateHost: Send + Sync {
    fn emit(&self, status: &UpdateStatus);
    fn restart(&self);
    /// Running + pending download jobs. An unreadable job store is an error
    /// so the install gate blocks instead of failing open with zero.
    fn active_jobs(&self) -> Result<u32, String>;
}

pub struct TauriHost {
    app: AppHandle,
}

impl TauriHost {
    pub fn new(app: AppHandle) -> Self {
        Self { app }
    }
}

impl UpdateHost for TauriHost {
    fn emit(&self, status: &UpdateStatus) {
        let _ = self.app.emit(UPDATE_STATUS_EVENT, status);
    }

    fn restart(&self) {
        // `request_restart` routes through the event loop so RunEvent::Exit
        // runs the app cleanup. Run the same (idempotent) cleanup up front
        // too, so the download tree and log flush are settled before the
        // restart is requested regardless of how the exit is delivered.
        if let Some(state) = self.app.try_state::<crate::commands::AppState>() {
            state.downloads.shutdown_for_exit();
            state.activity_log.flush();
        }
        self.app.request_restart();
    }

    fn active_jobs(&self) -> Result<u32, String> {
        let state = self
            .app
            .try_state::<crate::commands::AppState>()
            .ok_or_else(|| "下载任务状态不可用".to_string())?;
        let jobs = state.downloads.list().map_err(|err| err.to_string())?;
        Ok(active_job_count(&jobs))
    }
}

/// Release metadata plus the backend's opaque update handle (the plugin
/// `Update` for the real backend, so `download` and `install` act on the
/// exact release the manifest announced).
#[derive(Clone)]
pub struct UpdateCandidate {
    pub version: String,
    pub notes: Option<String>,
    pub handle: Arc<dyn Any + Send + Sync>,
}

struct PendingUpdate {
    candidate: UpdateCandidate,
    bytes: Vec<u8>,
}

#[async_trait::async_trait]
pub trait UpdateBackend: Send + Sync {
    async fn check(&self, timeout: Duration) -> Result<Option<UpdateCandidate>, String>;
    /// Must return only package bytes that passed signature verification:
    /// `install` trusts whatever it receives. The plugin verifies minisign
    /// inside `download`, before this returns.
    async fn download(
        &self,
        candidate: &UpdateCandidate,
        on_chunk: Box<dyn FnMut(usize, Option<u64>) + Send>,
        timeout: Duration,
    ) -> Result<Vec<u8>, String>;
    fn install(&self, candidate: &UpdateCandidate, bytes: &[u8]) -> Result<(), String>;
}

pub struct PluginBackend {
    app: AppHandle,
}

impl PluginBackend {
    pub fn new(app: AppHandle) -> Self {
        Self { app }
    }

    fn plugin_update(candidate: &UpdateCandidate) -> Result<Update, String> {
        candidate
            .handle
            .downcast_ref::<Update>()
            .cloned()
            .ok_or_else(|| "更新句柄类型不匹配".to_string())
    }
}

#[async_trait::async_trait]
impl UpdateBackend for PluginBackend {
    async fn check(&self, timeout: Duration) -> Result<Option<UpdateCandidate>, String> {
        // Windows `install()` launches the installer and exits the process
        // with `std::process::exit(0)`, bypassing `RunEvent::Exit`; the hook
        // runs the app's exit cleanup before the installer starts. The
        // plugin's own `cleanup_before_exit` is chained after ours.
        let app = self.app.clone();
        let builder = self
            .app
            .updater_builder()
            .timeout(timeout)
            .on_before_exit(move || {
                if let Some(state) = app.try_state::<crate::commands::AppState>() {
                    state.downloads.shutdown_for_exit();
                    state.activity_log.flush();
                }
                app.cleanup_before_exit();
            });
        // MSI's /passive mode may force a reboot when files are locked unless
        // the REBOOT property is suppressed. Only the MSI binary gets the
        // flag: on NSIS, extra installer args are forwarded to the relaunched
        // app's argv instead.
        #[cfg(target_os = "windows")]
        let builder = if matches!(
            tauri::utils::platform::bundle_type(),
            Some(tauri::utils::config::BundleType::Msi)
        ) {
            builder.installer_arg("REBOOT=ReallySuppress")
        } else {
            builder
        };
        let updater = builder.build().map_err(|err| err.to_string())?;
        let update = updater.check().await.map_err(|err| err.to_string())?;
        Ok(update.map(|update| UpdateCandidate {
            version: update.version.clone(),
            notes: update.body.clone(),
            handle: Arc::new(update),
        }))
    }

    async fn download(
        &self,
        candidate: &UpdateCandidate,
        on_chunk: Box<dyn FnMut(usize, Option<u64>) + Send>,
        timeout: Duration,
    ) -> Result<Vec<u8>, String> {
        let mut update = Self::plugin_update(candidate)?;
        update.timeout = Some(timeout);
        update
            .download(on_chunk, || {})
            .await
            .map_err(|err| err.to_string())
    }

    fn install(&self, candidate: &UpdateCandidate, bytes: &[u8]) -> Result<(), String> {
        Self::plugin_update(candidate)?
            .install(bytes)
            .map_err(|err| err.to_string())
    }
}

#[derive(Debug, Clone, Copy)]
pub struct UpdateTimeouts {
    pub check: Duration,
    /// Abort the download when no chunk arrives for this long.
    pub download_stall: Duration,
    /// Hard cap for the whole download and the HTTP client timeout.
    pub download_total: Duration,
    pub stall_poll: Duration,
}

impl Default for UpdateTimeouts {
    fn default() -> Self {
        Self {
            check: Duration::from_secs(20),
            download_stall: Duration::from_secs(60),
            download_total: Duration::from_secs(30 * 60),
            stall_poll: Duration::from_secs(5),
        }
    }
}

#[derive(Default)]
struct ServiceState {
    phase: UpdatePhase,
    error_kind: Option<UpdateErrorKind>,
    candidate: Option<UpdateCandidate>,
    pending: Option<PendingUpdate>,
    progress: Option<u8>,
    /// Cancels the in-flight download task when auto-update is switched off.
    download_cancel: Option<tokio::sync::oneshot::Sender<()>>,
}

type DownloadToken = (u64, UpdateCandidate, tokio::sync::oneshot::Receiver<()>);

pub struct UpdaterService {
    current_version: String,
    supported: bool,
    settings: Arc<Mutex<AppSettings>>,
    host: Arc<dyn UpdateHost>,
    backend: Arc<dyn UpdateBackend>,
    timeouts: UpdateTimeouts,
    state: Mutex<ServiceState>,
    /// Serializes checks; a manual check that arrives while a background
    /// check is in flight waits for that check to finish.
    checking: tokio::sync::Mutex<()>,
    /// Bumped whenever a download starts or is discarded; a completing
    /// download whose generation no longer matches drops its result.
    download_gen: AtomicU64,
}

impl UpdaterService {
    pub fn new(
        current_version: String,
        supported: bool,
        settings: Arc<Mutex<AppSettings>>,
        host: Arc<dyn UpdateHost>,
        backend: Arc<dyn UpdateBackend>,
        timeouts: UpdateTimeouts,
    ) -> Self {
        Self {
            current_version,
            supported,
            settings,
            host,
            backend,
            timeouts,
            state: Mutex::new(ServiceState::default()),
            checking: tokio::sync::Mutex::new(()),
            download_gen: AtomicU64::new(0),
        }
    }

    fn lock_state(&self) -> MutexGuard<'_, ServiceState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn auto_enabled(&self) -> bool {
        self.settings
            .lock()
            .map(|settings| settings.auto_update_enabled)
            .unwrap_or(false)
    }

    fn emit(&self) {
        self.host.emit(&self.snapshot());
    }

    /// Current state for IPC and events; settings and active jobs are read
    /// fresh on every snapshot.
    pub fn snapshot(&self) -> UpdateStatus {
        let (phase, error_kind, version, notes, progress) = {
            let state = self.lock_state();
            let candidate = state
                .candidate
                .as_ref()
                .map(|candidate| (candidate.version.clone(), candidate.notes.clone()));
            (
                state.phase,
                state.error_kind,
                candidate.as_ref().map(|(version, _)| version.clone()),
                candidate.and_then(|(_, notes)| notes),
                state.progress,
            )
        };
        UpdateStatus {
            phase,
            error_kind,
            current_version: self.current_version.clone(),
            available_version: version,
            notes,
            progress,
            auto_update_enabled: self.auto_enabled(),
            supported: self.supported,
            active_jobs: self.host.active_jobs().unwrap_or(0),
        }
    }

    /// Run a check. Manual checks surface failures as `Error{check}` plus an
    /// `Err`; background failures stay silent and emit nothing. Finding an
    /// update while auto-update is enabled starts the download immediately.
    pub async fn check(self: &Arc<Self>, manual: bool) -> AppResult<UpdateStatus> {
        if !self.supported {
            return Err(AppError::Message(MSG_UNSUPPORTED.into()));
        }
        let busy = {
            let state = self.lock_state();
            matches!(
                state.phase,
                UpdatePhase::Checking
                    | UpdatePhase::Downloading
                    | UpdatePhase::Ready
                    | UpdatePhase::Installing
            )
        };
        if busy {
            return Ok(self.snapshot());
        }
        let _checking = match self.checking.try_lock() {
            Ok(guard) => guard,
            Err(_) if !manual => return Ok(self.snapshot()),
            Err(_) => {
                // A background check is already in flight: show the checking
                // state while waiting, then run this manual check once the
                // lock is free so the manual caller always gets its own
                // result (a silent background failure never leaves the UI
                // spinning).
                {
                    let mut state = self.lock_state();
                    if state.phase != UpdatePhase::Checking {
                        state.phase = UpdatePhase::Checking;
                        state.error_kind = None;
                        state.progress = None;
                        drop(state);
                        self.emit();
                    }
                }
                loop {
                    let joined = self.checking.lock().await;
                    drop(joined);
                    match self.checking.try_lock() {
                        Ok(guard) => break guard,
                        Err(_) => continue,
                    }
                }
            }
        };
        if manual {
            let marked = {
                let mut state = self.lock_state();
                if state.phase == UpdatePhase::Checking {
                    false
                } else {
                    state.phase = UpdatePhase::Checking;
                    state.error_kind = None;
                    state.progress = None;
                    true
                }
            };
            if marked {
                self.emit();
            }
        }
        match self.backend.check(self.timeouts.check).await {
            Ok(Some(candidate)) => {
                let applied = {
                    let mut state = self.lock_state();
                    // A concurrent toggle/download flow may have moved past
                    // the check while the background task was waiting.
                    if matches!(
                        state.phase,
                        UpdatePhase::Downloading | UpdatePhase::Ready | UpdatePhase::Installing
                    ) {
                        false
                    } else {
                        state.candidate = Some(candidate);
                        // A pending package can only survive from a failed
                        // install of the previous candidate; a fresh check
                        // result supersedes it.
                        state.pending = None;
                        state.phase = UpdatePhase::Available;
                        state.error_kind = None;
                        state.progress = None;
                        true
                    }
                };
                if !applied {
                    return Ok(self.snapshot());
                }
                self.emit();
                let _ = self.start_download_inner(true);
                Ok(self.snapshot())
            }
            Ok(None) => {
                let applied = {
                    let mut state = self.lock_state();
                    if matches!(
                        state.phase,
                        UpdatePhase::Downloading | UpdatePhase::Ready | UpdatePhase::Installing
                    ) {
                        false
                    } else {
                        state.candidate = None;
                        state.pending = None;
                        state.phase = UpdatePhase::UpToDate;
                        state.error_kind = None;
                        state.progress = None;
                        true
                    }
                };
                if !applied {
                    return Ok(self.snapshot());
                }
                self.emit();
                Ok(self.snapshot())
            }
            Err(err) => {
                if manual {
                    {
                        let mut state = self.lock_state();
                        state.phase = UpdatePhase::Error;
                        state.error_kind = Some(UpdateErrorKind::Check);
                    }
                    self.emit();
                    Err(AppError::Message(format!("检查更新失败：{err}")))
                } else {
                    Ok(self.snapshot())
                }
            }
        }
    }

    /// Start downloading the known update; idempotent while a download is
    /// already running. Returns once the download task is spawned.
    pub fn start_download(self: &Arc<Self>) -> AppResult<UpdateStatus> {
        self.start_download_inner(false)
    }

    /// `require_auto` is the auto-update trigger after a check: the switch is
    /// read inside the state lock so turning it off between the check result
    /// and the spawn cannot start a download the user already declined.
    fn start_download_inner(self: &Arc<Self>, require_auto: bool) -> AppResult<UpdateStatus> {
        if !self.supported {
            return Err(AppError::Message(MSG_UNSUPPORTED.into()));
        }
        enum Plan {
            AlreadyDownloading,
            Nothing,
            Skipped,
            Start(DownloadToken),
        }
        let plan = {
            let mut state = self.lock_state();
            if require_auto && !self.auto_enabled() {
                Plan::Skipped
            } else if state.phase == UpdatePhase::Downloading {
                Plan::AlreadyDownloading
            } else {
                let candidate = match (state.phase, state.error_kind) {
                    (UpdatePhase::Available, _) => state.candidate.clone(),
                    (UpdatePhase::Error, Some(UpdateErrorKind::Download)) => {
                        state.candidate.clone()
                    }
                    _ => None,
                };
                match candidate {
                    None => Plan::Nothing,
                    Some(candidate) => {
                        let generation = self.download_gen.fetch_add(1, Ordering::SeqCst) + 1;
                        let (cancel_tx, cancel_rx) = tokio::sync::oneshot::channel();
                        state.download_cancel = Some(cancel_tx);
                        state.phase = UpdatePhase::Downloading;
                        state.error_kind = None;
                        // Unknown until the first chunk reports Content-Length.
                        state.progress = None;
                        Plan::Start((generation, candidate, cancel_rx))
                    }
                }
            }
        };
        match plan {
            Plan::Skipped | Plan::AlreadyDownloading => Ok(self.snapshot()),
            Plan::Nothing => Err(AppError::Message(MSG_NOTHING_TO_DOWNLOAD.into())),
            Plan::Start(token) => {
                self.emit();
                let service = Arc::clone(self);
                tauri::async_runtime::spawn(async move {
                    let _ = service.finish_download(token).await;
                });
                Ok(self.snapshot())
            }
        }
    }

    /// Discard a download in flight or a ready package when the user turns
    /// auto-update off (explicitly not wanting the update).
    pub fn apply_auto_disabled(&self) {
        let changed = {
            let mut state = self.lock_state();
            match state.phase {
                UpdatePhase::Downloading => {
                    // Invalidate the in-flight task: its late completion is
                    // compared against this generation before any write.
                    // Dropping the cancel sender also aborts its HTTP stream
                    // instead of letting it keep pulling the package.
                    self.download_gen.fetch_add(1, Ordering::SeqCst);
                    state.download_cancel.take();
                    state.phase = UpdatePhase::Available;
                    state.error_kind = None;
                    state.progress = None;
                    true
                }
                UpdatePhase::Ready => {
                    state.pending = None;
                    state.phase = UpdatePhase::Available;
                    true
                }
                UpdatePhase::Error if state.error_kind == Some(UpdateErrorKind::Download) => {
                    state.error_kind = None;
                    state.phase = UpdatePhase::Available;
                    true
                }
                UpdatePhase::Error if state.error_kind == Some(UpdateErrorKind::Install) => {
                    // Turning auto-update off after a failed install also
                    // discards the package that failed to install.
                    state.pending = None;
                    state.error_kind = None;
                    state.phase = UpdatePhase::Available;
                    true
                }
                _ => false,
            }
        };
        if changed {
            self.emit();
        }
    }

    async fn finish_download(self: Arc<Self>, token: DownloadToken) {
        let (generation, candidate, mut cancel_rx) = token;
        let last_chunk = Arc::new(Mutex::new(Instant::now()));
        let downloaded = Arc::new(AtomicU64::new(0));
        let last_percent = Arc::new(AtomicU64::new(u64::MAX));
        let on_chunk: Box<dyn FnMut(usize, Option<u64>) + Send> = {
            let service = Arc::clone(&self);
            let last_chunk = Arc::clone(&last_chunk);
            Box::new(move |chunk_len, content_length| {
                *last_chunk
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner()) = Instant::now();
                let total_downloaded =
                    downloaded.fetch_add(chunk_len as u64, Ordering::Relaxed) + chunk_len as u64;
                let Some(total) = content_length.filter(|total| *total > 0) else {
                    return;
                };
                let percent = ((total_downloaded.min(total) * 100) / total) as u8;
                let previous = last_percent.swap(u64::from(percent), Ordering::Relaxed);
                if previous != u64::from(percent) {
                    service.set_progress(generation, percent);
                }
            })
        };
        let download = self
            .backend
            .download(&candidate, on_chunk, self.timeouts.download_total);
        let outcome: Result<Vec<u8>, String> = {
            tokio::pin!(download);
            let started = Instant::now();
            loop {
                tokio::select! {
                    result = &mut download => break result,
                    // The sender is dropped when auto-update is turned off;
                    // dropping the download future closes the HTTP stream.
                    _ = &mut cancel_rx => break Err("下载已取消".into()),
                    () = tokio::time::sleep(self.timeouts.stall_poll) => {
                        let idle = last_chunk
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner())
                            .elapsed();
                        if idle >= self.timeouts.download_stall {
                            break Err(format!("下载超时（{} 秒没有收到数据）", idle.as_secs()));
                        }
                        if started.elapsed() >= self.timeouts.download_total {
                            break Err("下载超时".into());
                        }
                    }
                }
            }
        };
        match outcome {
            Ok(bytes) => {
                let accepted = {
                    let mut state = self.lock_state();
                    if self.download_gen.load(Ordering::SeqCst) != generation {
                        false
                    } else {
                        state.pending = Some(PendingUpdate { candidate, bytes });
                        state.phase = UpdatePhase::Ready;
                        state.error_kind = None;
                        state.progress = None;
                        state.download_cancel = None;
                        true
                    }
                };
                if accepted {
                    self.emit();
                }
            }
            Err(err) => {
                let accepted = {
                    let mut state = self.lock_state();
                    if self.download_gen.load(Ordering::SeqCst) != generation {
                        false
                    } else {
                        state.phase = UpdatePhase::Error;
                        state.error_kind = Some(UpdateErrorKind::Download);
                        state.progress = None;
                        state.download_cancel = None;
                        true
                    }
                };
                if accepted {
                    tracing::warn!(
                        target: "core",
                        "update: 下载失败: {}",
                        crate::activity_log::clean_log_message(&err)
                    );
                    self.emit();
                }
            }
        }
    }

    fn set_progress(&self, generation: u64, percent: u8) {
        let changed = {
            let mut state = self.lock_state();
            if self.download_gen.load(Ordering::SeqCst) != generation
                || state.phase != UpdatePhase::Downloading
                || state.progress == Some(percent)
            {
                false
            } else {
                state.progress = Some(percent);
                true
            }
        };
        if changed {
            self.emit();
        }
    }

    /// Install the ready package. `Blocked` is returned without touching any
    /// state when downloads are still active and `force` is false; the caller
    /// confirms with the user and retries with `force`.
    pub fn request_install(self: &Arc<Self>, force: bool) -> AppResult<InstallOutcome> {
        if !self.supported {
            return Err(AppError::Message(MSG_UNSUPPORTED.into()));
        }
        {
            let mut state = self.lock_state();
            match state.phase {
                UpdatePhase::Installing => return Ok(InstallOutcome::Started),
                UpdatePhase::Ready => {}
                UpdatePhase::Error
                    if state.error_kind == Some(UpdateErrorKind::Install)
                        && state.pending.is_some() => {}
                _ => return Err(AppError::Message(MSG_NOTHING_TO_INSTALL.into())),
            }
            if state.pending.is_none() {
                return Err(AppError::Message(MSG_NOTHING_TO_INSTALL.into()));
            }
            if !force {
                // Read under the state lock so the count cannot go stale
                // before the Installing transition; an unreadable job store
                // blocks instead of failing open.
                let active_jobs = self
                    .host
                    .active_jobs()
                    .map_err(|err| AppError::Message(format!("无法确认下载任务状态：{err}")))?;
                if active_jobs > 0 {
                    return Ok(InstallOutcome::Blocked { active_jobs });
                }
            }
            state.phase = UpdatePhase::Installing;
            state.error_kind = None;
            state.progress = None;
        }
        self.emit();
        let service = Arc::clone(self);
        tauri::async_runtime::spawn(async move {
            service.run_install().await;
        });
        Ok(InstallOutcome::Started)
    }

    async fn run_install(self: Arc<Self>) {
        let pending = {
            let mut state = self.lock_state();
            state.pending.take()
        };
        let Some(PendingUpdate { candidate, bytes }) = pending else {
            self.abandon_install();
            return;
        };
        let backend = Arc::clone(&self.backend);
        let task_candidate = candidate.clone();
        let joined =
            tokio::task::spawn_blocking(move || match backend.install(&task_candidate, &bytes) {
                Ok(()) => Ok(()),
                Err(err) => Err((
                    err,
                    PendingUpdate {
                        candidate: task_candidate,
                        bytes,
                    },
                )),
            })
            .await;
        match joined {
            Ok(Ok(())) => {
                // macOS/Linux: the new bundle is in place and the plugin does
                // not restart. request_restart triggers RunEvent::Exit, which
                // runs the app's own cleanup before relaunching.
                // Windows never returns from install: the plugin exits with
                // the installer launched and `on_before_exit` already ran the
                // same cleanup.
                self.host.restart();
            }
            Ok(Err((err, pending))) => {
                // The reason stays in the log only; the UI shows its
                // localized install-failure copy.
                tracing::warn!(
                    target: "core",
                    "update: 安装失败: {}",
                    crate::activity_log::clean_log_message(&err)
                );
                self.fail_install(Some(pending));
            }
            Err(_join_error) => {
                // The blocking install task panicked; its bytes are gone, so
                // return to Available and let the user download again.
                self.abandon_install();
            }
        }
    }

    fn fail_install(&self, pending: Option<PendingUpdate>) {
        {
            let mut state = self.lock_state();
            state.pending = pending;
            state.phase = UpdatePhase::Error;
            state.error_kind = Some(UpdateErrorKind::Install);
            state.progress = None;
        }
        self.emit();
    }

    /// Install failed without keeping the package reachable (panicked task):
    /// fall back to Available so the user can download the update again
    /// instead of hitting a retry that can never succeed.
    fn abandon_install(&self) {
        {
            let mut state = self.lock_state();
            state.pending = None;
            state.phase = UpdatePhase::Available;
            state.error_kind = None;
            state.progress = None;
        }
        self.emit();
    }

    /// First check after [`FIRST_CHECK_DELAY`], then every [`CHECK_INTERVAL`].
    /// No-op on unsupported installs (debug builds, non-AppImage Linux).
    pub fn spawn_scheduler(self: &Arc<Self>) {
        if !self.supported {
            return;
        }
        let service = Arc::clone(self);
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(FIRST_CHECK_DELAY).await;
            loop {
                let _ = service.check(false).await;
                tokio::time::sleep(CHECK_INTERVAL).await;
            }
        });
    }
}

#[cfg(test)]
impl UpdaterService {
    /// Inert service for AppState fixtures in other modules' unit tests.
    pub fn inert_test(settings: Arc<Mutex<AppSettings>>) -> Arc<Self> {
        struct Noop;

        impl UpdateHost for Noop {
            fn emit(&self, _status: &UpdateStatus) {}
            fn restart(&self) {}
            fn active_jobs(&self) -> Result<u32, String> {
                Ok(0)
            }
        }

        #[async_trait::async_trait]
        impl UpdateBackend for Noop {
            async fn check(&self, _timeout: Duration) -> Result<Option<UpdateCandidate>, String> {
                Ok(None)
            }

            async fn download(
                &self,
                _candidate: &UpdateCandidate,
                _on_chunk: Box<dyn FnMut(usize, Option<u64>) + Send>,
                _timeout: Duration,
            ) -> Result<Vec<u8>, String> {
                Err("unsupported".into())
            }

            fn install(&self, _candidate: &UpdateCandidate, _bytes: &[u8]) -> Result<(), String> {
                Err("unsupported".into())
            }
        }

        Arc::new(Self::new(
            "0.4.10".into(),
            false,
            settings,
            Arc::new(Noop),
            Arc::new(Noop),
            UpdateTimeouts::default(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    #[derive(Default)]
    struct FakeHost {
        emitted: Mutex<Vec<UpdateStatus>>,
        restarts: AtomicU64,
        active_jobs: AtomicU64,
        active_jobs_error: std::sync::atomic::AtomicBool,
    }

    impl FakeHost {
        fn phases(&self) -> Vec<(UpdatePhase, Option<UpdateErrorKind>)> {
            self.emitted
                .lock()
                .unwrap()
                .iter()
                .map(|status| (status.phase, status.error_kind))
                .collect()
        }

        fn set_active_jobs(&self, count: u32) {
            self.active_jobs.store(u64::from(count), Ordering::SeqCst);
        }

        fn fail_active_jobs(&self, fail: bool) {
            self.active_jobs_error.store(fail, Ordering::SeqCst);
        }
    }

    impl UpdateHost for FakeHost {
        fn emit(&self, status: &UpdateStatus) {
            self.emitted.lock().unwrap().push(status.clone());
        }

        fn restart(&self) {
            self.restarts.fetch_add(1, Ordering::SeqCst);
        }

        fn active_jobs(&self) -> Result<u32, String> {
            if self.active_jobs_error.load(Ordering::SeqCst) {
                Err("jobs.db unreadable".into())
            } else {
                Ok(self.active_jobs.load(Ordering::SeqCst) as u32)
            }
        }
    }

    enum CheckReply {
        Found {
            version: &'static str,
            notes: Option<&'static str>,
        },
        UpToDate,
        Fail(&'static str),
    }

    enum DownloadReply {
        Bytes(Vec<u8>),
        Fail(&'static str),
        /// Reports one chunk, then never resolves (stall watchdog test).
        Stall,
        /// Never resolves and reports no chunk (total-timeout test).
        Hang,
        /// Waits for the gate before resolving (late-completion race tests).
        GatedBytes {
            bytes: Vec<u8>,
            gate: tokio::sync::oneshot::Receiver<()>,
        },
        /// Reports a chunk without Content-Length, then waits for the gate.
        GatedUnknownTotal {
            gate: tokio::sync::oneshot::Receiver<()>,
        },
    }

    enum InstallReply {
        Ok,
        Fail(&'static str),
        Panic,
    }

    #[derive(Default)]
    struct FakeBackend {
        checks: Mutex<VecDeque<CheckReply>>,
        check_hold: Mutex<Option<tokio::sync::oneshot::Receiver<()>>>,
        downloads: Mutex<VecDeque<DownloadReply>>,
        installs: Mutex<VecDeque<InstallReply>>,
        check_calls: AtomicU64,
        download_calls: AtomicU64,
        install_calls: AtomicU64,
    }

    #[async_trait::async_trait]
    impl UpdateBackend for FakeBackend {
        async fn check(&self, _timeout: Duration) -> Result<Option<UpdateCandidate>, String> {
            self.check_calls.fetch_add(1, Ordering::SeqCst);
            let hold = self.check_hold.lock().unwrap().take();
            if let Some(gate) = hold {
                let _ = gate.await;
            }
            let reply = self
                .checks
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or(CheckReply::UpToDate);
            match reply {
                CheckReply::Found { version, notes } => Ok(Some(UpdateCandidate {
                    version: version.to_string(),
                    notes: notes.map(str::to_string),
                    handle: Arc::new(()),
                })),
                CheckReply::UpToDate => Ok(None),
                CheckReply::Fail(message) => Err(message.to_string()),
            }
        }

        async fn download(
            &self,
            _candidate: &UpdateCandidate,
            mut on_chunk: Box<dyn FnMut(usize, Option<u64>) + Send>,
            _timeout: Duration,
        ) -> Result<Vec<u8>, String> {
            self.download_calls.fetch_add(1, Ordering::SeqCst);
            let reply = self
                .downloads
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or(DownloadReply::Bytes(Vec::new()));
            match reply {
                DownloadReply::Bytes(bytes) => {
                    let len = bytes.len();
                    if len > 0 {
                        on_chunk(len / 2, Some(len as u64));
                        on_chunk(len - len / 2, Some(len as u64));
                    }
                    Ok(bytes)
                }
                DownloadReply::Fail(message) => Err(message.to_string()),
                DownloadReply::Stall => {
                    on_chunk(4, Some(8));
                    std::future::pending::<Result<Vec<u8>, String>>().await
                }
                DownloadReply::Hang => std::future::pending::<Result<Vec<u8>, String>>().await,
                DownloadReply::GatedBytes { bytes, gate } => {
                    let _ = gate.await;
                    Ok(bytes)
                }
                DownloadReply::GatedUnknownTotal { gate } => {
                    on_chunk(4, None);
                    let _ = gate.await;
                    Ok(vec![1, 2, 3, 4])
                }
            }
        }

        fn install(&self, _candidate: &UpdateCandidate, _bytes: &[u8]) -> Result<(), String> {
            self.install_calls.fetch_add(1, Ordering::SeqCst);
            match self
                .installs
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or(InstallReply::Ok)
            {
                InstallReply::Ok => Ok(()),
                InstallReply::Fail(message) => Err(message.to_string()),
                InstallReply::Panic => panic!("install task panicked"),
            }
        }
    }

    fn settings_with_auto(enabled: bool) -> Arc<Mutex<AppSettings>> {
        Arc::new(Mutex::new(AppSettings {
            auto_update_enabled: enabled,
            ..AppSettings::default()
        }))
    }

    struct TestRig {
        host: Arc<FakeHost>,
        backend: Arc<FakeBackend>,
        settings: Arc<Mutex<AppSettings>>,
        service: Arc<UpdaterService>,
    }

    fn rig(auto: bool, timeouts: UpdateTimeouts) -> TestRig {
        let host = Arc::new(FakeHost::default());
        let backend = Arc::new(FakeBackend::default());
        let settings = settings_with_auto(auto);
        let service = Arc::new(UpdaterService::new(
            "0.4.10".into(),
            true,
            Arc::clone(&settings),
            Arc::clone(&host) as Arc<dyn UpdateHost>,
            Arc::clone(&backend) as Arc<dyn UpdateBackend>,
            timeouts,
        ));
        TestRig {
            host,
            backend,
            settings,
            service,
        }
    }

    impl TestRig {
        fn queue_check_found(&self, version: &'static str) {
            self.backend
                .checks
                .lock()
                .unwrap()
                .push_back(CheckReply::Found {
                    version,
                    notes: Some("更新说明"),
                });
        }

        fn queue_download(&self, reply: DownloadReply) {
            self.backend.downloads.lock().unwrap().push_back(reply);
        }

        fn set_auto(&self, enabled: bool) {
            self.settings.lock().unwrap().auto_update_enabled = enabled;
        }
    }

    async fn wait_for_phase(service: &Arc<UpdaterService>, phase: UpdatePhase) {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let status = service.snapshot();
            if status.phase == phase {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for phase {phase:?}; saw {:?}",
                status.phase
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    fn fast_timeouts() -> UpdateTimeouts {
        UpdateTimeouts {
            check: Duration::from_secs(1),
            download_stall: Duration::from_millis(40),
            download_total: Duration::from_secs(5),
            stall_poll: Duration::from_millis(5),
        }
    }

    #[test]
    fn update_supported_rejects_debug_builds_and_non_appimage_linux() {
        assert!(!update_supported(true, false, false));
        assert!(!update_supported(true, true, true));
        assert!(!update_supported(false, true, false));
        assert!(update_supported(false, true, true));
        assert!(update_supported(false, false, false));
    }

    #[test]
    fn active_job_count_counts_running_and_pending_only() {
        let job = |id: &str, status: JobStatus| DownloadJob {
            id: id.into(),
            url: "https://www.bilibili.com/video/BV1xx411c7mD".into(),
            video_id: "BV1xx411c7mD".into(),
            page_index: 1,
            format_id: "80".into(),
            audio_format: None,
            title: "示例视频标题".into(),
            uploader: "示例UP主".into(),
            output_template: "%(title)s.%(ext)s".into(),
            status,
            progress: 0.0,
            error: None,
            output_path: None,
            thumbnail_url: None,
            duration_secs: None,
            file_size: None,
            created_at: None,
            updated_at: None,
            batch_id: None,
            platform: "bilibili".into(),
        };
        let jobs = vec![
            job("run", JobStatus::Running),
            job("pending", JobStatus::Pending),
            job("paused", JobStatus::Paused),
            job("done", JobStatus::Done),
            job("failed", JobStatus::Failed),
        ];
        assert_eq!(active_job_count(&jobs), 2);
    }

    #[test]
    fn status_serializes_camel_case_and_outcomes_are_tagged() {
        let status = UpdateStatus {
            phase: UpdatePhase::Available,
            error_kind: None,
            current_version: "0.4.10".into(),
            available_version: Some("0.4.11".into()),
            notes: Some("notes".into()),
            progress: None,
            auto_update_enabled: true,
            supported: true,
            active_jobs: 1,
        };
        let json = serde_json::to_value(&status).unwrap();
        assert_eq!(json["phase"], "available");
        assert_eq!(json["currentVersion"], "0.4.10");
        assert_eq!(json["availableVersion"], "0.4.11");
        assert_eq!(json["autoUpdateEnabled"], true);
        assert_eq!(json["activeJobs"], 1);
        assert_eq!(
            serde_json::to_value(InstallOutcome::Started).unwrap(),
            serde_json::json!({ "kind": "started" })
        );
        assert_eq!(
            serde_json::to_value(InstallOutcome::Blocked { active_jobs: 3 }).unwrap(),
            serde_json::json!({ "kind": "blocked", "activeJobs": 3 })
        );
    }

    #[test]
    fn tauri_conf_updater_section_deserializes_as_plugin_config() {
        // The plugin registers `PluginBuilder::<R, Config>::new("updater")`,
        // so Tauri deserializes this exact section at startup; a key typo
        // here would fail the app before any window appears.
        let conf: serde_json::Value =
            serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
        let config: tauri_plugin_updater::Config =
            serde_json::from_value(conf["plugins"]["updater"].clone())
                .expect("plugins.updater must match the plugin Config schema");
        assert_eq!(config.endpoints.len(), 1);
        assert_eq!(config.endpoints[0].host_str(), Some("github.com"));
        assert_eq!(
            config.endpoints[0].path(),
            "/asthetik/video-fetch/releases/latest/download/latest.json"
        );
        assert!(!config.pubkey.is_empty());
        assert!(
            config.require_signed_version,
            "the manifest must not pair a new version with an older signed artifact"
        );
        let windows = config
            .windows
            .expect("windows.installMode stays configured");
        assert_eq!(format!("{:?}", windows.install_mode), "Passive");
        let bundle = conf["bundle"].clone();
        assert_eq!(
            bundle["createUpdaterArtifacts"],
            serde_json::Value::Bool(true)
        );
    }

    #[tokio::test]
    async fn background_check_failure_leaves_state_untouched() {
        let rig = rig(false, fast_timeouts());
        rig.backend
            .checks
            .lock()
            .unwrap()
            .push_back(CheckReply::Fail("offline"));
        let status = rig.service.check(false).await.unwrap();
        assert_eq!(status.phase, UpdatePhase::Idle);
        assert_eq!(status.error_kind, None);
        assert!(
            rig.host.phases().is_empty(),
            "a silent background failure must not emit status changes"
        );
    }

    #[tokio::test]
    async fn manual_check_failure_sets_error_check_and_returns_err() {
        let rig = rig(false, fast_timeouts());
        rig.backend
            .checks
            .lock()
            .unwrap()
            .push_back(CheckReply::Fail("offline"));
        let err = rig.service.check(true).await.unwrap_err();
        assert!(err.to_string().contains("offline"));
        let status = rig.service.snapshot();
        assert_eq!(status.phase, UpdatePhase::Error);
        assert_eq!(status.error_kind, Some(UpdateErrorKind::Check));
        assert_eq!(
            rig.host.phases(),
            vec![
                (UpdatePhase::Checking, None),
                (UpdatePhase::Error, Some(UpdateErrorKind::Check)),
            ]
        );
    }

    #[tokio::test]
    async fn manual_check_up_to_date_emits_checking_then_up_to_date() {
        let rig = rig(false, fast_timeouts());
        let status = rig.service.check(true).await.unwrap();
        assert_eq!(status.phase, UpdatePhase::UpToDate);
        assert_eq!(
            rig.host.phases(),
            vec![(UpdatePhase::Checking, None), (UpdatePhase::UpToDate, None)]
        );
    }

    #[tokio::test]
    async fn auto_enabled_check_finds_update_and_starts_downloading() {
        let rig = rig(true, fast_timeouts());
        rig.queue_check_found("0.4.11");
        rig.queue_download(DownloadReply::Bytes(vec![1, 2, 3, 4]));

        let status = rig.service.check(true).await.unwrap();
        // The spawned download task runs on the Tauri runtime and may already
        // have finished by the time the snapshot is taken.
        assert!(
            matches!(status.phase, UpdatePhase::Downloading | UpdatePhase::Ready),
            "auto-enabled check must start the download, saw {:?}",
            status.phase
        );
        assert_eq!(status.available_version.as_deref(), Some("0.4.11"));
        assert_eq!(status.notes.as_deref(), Some("更新说明"));

        wait_for_phase(&rig.service, UpdatePhase::Ready).await;
        let status = rig.service.snapshot();
        assert_eq!(status.error_kind, None);
        assert_eq!(status.progress, None);
        let phases: Vec<UpdatePhase> = rig.host.phases().into_iter().map(|(p, _)| p).collect();
        assert!(phases.contains(&UpdatePhase::Checking));
        assert!(phases.contains(&UpdatePhase::Downloading));
        assert!(phases.contains(&UpdatePhase::Ready));
        assert_eq!(rig.backend.download_calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn auto_disabled_check_finds_update_stays_available() {
        let rig = rig(false, fast_timeouts());
        rig.queue_check_found("0.4.11");
        let status = rig.service.check(true).await.unwrap();
        assert_eq!(status.phase, UpdatePhase::Available);
        assert_eq!(rig.backend.download_calls.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn toggle_auto_off_mid_download_discards_and_late_completion_is_ignored() {
        // Watchdogs far beyond the test horizon so only the cancellation
        // channel can end the in-flight download task.
        let rig = rig(
            false,
            UpdateTimeouts {
                check: Duration::from_secs(1),
                download_stall: Duration::from_secs(60),
                download_total: Duration::from_secs(60),
                stall_poll: Duration::from_millis(5),
            },
        );
        rig.queue_check_found("0.4.11");
        rig.service.check(true).await.unwrap();
        let (gate_tx, gate_rx) = tokio::sync::oneshot::channel();
        rig.queue_download(DownloadReply::GatedBytes {
            bytes: vec![9, 9, 9],
            gate: gate_rx,
        });
        rig.service.start_download().unwrap();
        wait_for_phase(&rig.service, UpdatePhase::Downloading).await;
        // Let the spawned task enter the fake backend's gated download before
        // cancelling, so the receiver under test is the awaited one.
        let start_deadline = Instant::now() + Duration::from_secs(5);
        while rig.backend.download_calls.load(Ordering::SeqCst) == 0 {
            assert!(
                Instant::now() < start_deadline,
                "download task never started"
            );
            tokio::time::sleep(Duration::from_millis(2)).await;
        }

        rig.set_auto(false);
        rig.service.apply_auto_disabled();
        let status = rig.service.snapshot();
        assert_eq!(status.phase, UpdatePhase::Available);
        assert_eq!(status.progress, None);

        // The in-flight task must be cancelled, not merely ignored: dropping
        // it drops the fake backend's gate receiver without signalling it.
        let deadline = Instant::now() + Duration::from_secs(5);
        while !gate_tx.is_closed() {
            assert!(Instant::now() < deadline, "cancelled download kept running");
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        assert!(
            gate_tx.send(()).is_err(),
            "the cancelled download's receiver must already be gone"
        );
        // Its return path must not flip the state back either.
        let status = rig.service.snapshot();
        assert_eq!(
            status.phase,
            UpdatePhase::Available,
            "a discarded download must not flip back to ready"
        );
        assert!(rig.service.request_install(true).is_err());
        assert_eq!(rig.host.restarts.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn toggle_auto_off_when_ready_discards_pending() {
        let rig = rig(false, fast_timeouts());
        rig.queue_check_found("0.4.11");
        rig.queue_download(DownloadReply::Bytes(vec![1, 2]));
        rig.service.check(true).await.unwrap();
        rig.service.start_download().unwrap();
        wait_for_phase(&rig.service, UpdatePhase::Ready).await;

        rig.service.apply_auto_disabled();
        let status = rig.service.snapshot();
        assert_eq!(status.phase, UpdatePhase::Available);
        assert!(rig.service.request_install(true).is_err());
    }

    #[tokio::test]
    async fn download_failure_sets_error_download_and_retry_recovers() {
        let rig = rig(false, fast_timeouts());
        rig.queue_check_found("0.4.11");
        rig.queue_download(DownloadReply::Fail("connection reset"));
        rig.queue_download(DownloadReply::Bytes(vec![7]));
        rig.service.check(true).await.unwrap();

        rig.service.start_download().unwrap();
        wait_for_phase(&rig.service, UpdatePhase::Error).await;
        let status = rig.service.snapshot();
        assert_eq!(status.error_kind, Some(UpdateErrorKind::Download));
        assert_eq!(status.progress, None);

        rig.service.start_download().unwrap();
        wait_for_phase(&rig.service, UpdatePhase::Ready).await;
        assert_eq!(rig.backend.download_calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn stalled_download_times_out_and_retry_recovers() {
        let rig = rig(false, fast_timeouts());
        rig.queue_check_found("0.4.11");
        rig.queue_download(DownloadReply::Stall);
        rig.queue_download(DownloadReply::Bytes(vec![1]));
        rig.service.check(true).await.unwrap();

        rig.service.start_download().unwrap();
        wait_for_phase(&rig.service, UpdatePhase::Error).await;
        assert_eq!(
            rig.service.snapshot().error_kind,
            Some(UpdateErrorKind::Download)
        );

        rig.service.start_download().unwrap();
        wait_for_phase(&rig.service, UpdatePhase::Ready).await;
    }

    #[tokio::test]
    async fn double_check_and_double_download_are_single_flight() {
        let rig = rig(false, fast_timeouts());
        let (hold_tx, hold_rx) = tokio::sync::oneshot::channel();
        *rig.backend.check_hold.lock().unwrap() = Some(hold_rx);
        let service = Arc::clone(&rig.service);
        let first = tokio::spawn(async move { service.check(true).await });

        let deadline = Instant::now() + Duration::from_secs(5);
        while rig.service.snapshot().phase != UpdatePhase::Checking {
            assert!(
                Instant::now() < deadline,
                "first check never entered checking"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        // A second manual check while the first is in flight is a no-op.
        let joined = rig.service.check(true).await.unwrap();
        assert_eq!(joined.phase, UpdatePhase::Checking);
        assert_eq!(rig.backend.check_calls.load(Ordering::SeqCst), 1);

        hold_tx.send(()).unwrap();
        first.await.unwrap().unwrap();
        assert_eq!(rig.service.snapshot().phase, UpdatePhase::UpToDate);

        // Download single-flight: a second start while downloading is a no-op.
        rig.queue_check_found("0.4.11");
        rig.service.check(true).await.unwrap();
        let (gate_tx, gate_rx) = tokio::sync::oneshot::channel();
        rig.queue_download(DownloadReply::GatedBytes {
            bytes: vec![1],
            gate: gate_rx,
        });
        rig.service.start_download().unwrap();
        let second = rig.service.start_download().unwrap();
        assert_eq!(
            second.phase,
            UpdatePhase::Downloading,
            "a second start while downloading reports the in-flight state"
        );
        wait_for_phase(&rig.service, UpdatePhase::Downloading).await;
        gate_tx.send(()).unwrap();
        wait_for_phase(&rig.service, UpdatePhase::Ready).await;
        // Give a hypothetical duplicate task time to reach the backend, then
        // confirm the second start never spawned one.
        tokio::time::sleep(Duration::from_millis(40)).await;
        assert_eq!(rig.backend.download_calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn install_is_blocked_by_active_jobs_until_forced() {
        let rig = rig(false, fast_timeouts());
        rig.queue_check_found("0.4.11");
        rig.queue_download(DownloadReply::Bytes(vec![5]));
        rig.service.check(true).await.unwrap();
        rig.service.start_download().unwrap();
        wait_for_phase(&rig.service, UpdatePhase::Ready).await;

        rig.host.set_active_jobs(2);
        let blocked = rig.service.request_install(false).unwrap();
        assert_eq!(blocked, InstallOutcome::Blocked { active_jobs: 2 });
        assert_eq!(rig.backend.install_calls.load(Ordering::SeqCst), 0);
        assert_eq!(rig.service.snapshot().phase, UpdatePhase::Ready);

        let started = rig.service.request_install(true).unwrap();
        assert_eq!(started, InstallOutcome::Started);
        let deadline = Instant::now() + Duration::from_secs(5);
        while rig.host.restarts.load(Ordering::SeqCst) == 0 {
            assert!(Instant::now() < deadline, "restart was never requested");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(rig.backend.install_calls.load(Ordering::SeqCst), 1);
        assert_eq!(rig.service.snapshot().phase, UpdatePhase::Installing);
        // Installing is idempotent while the restart is in flight.
        assert_eq!(
            rig.service.request_install(true).unwrap(),
            InstallOutcome::Started
        );
    }

    #[tokio::test]
    async fn install_failure_restores_pending_and_allows_retry() {
        let rig = rig(false, fast_timeouts());
        rig.queue_check_found("0.4.11");
        rig.queue_download(DownloadReply::Bytes(vec![5]));
        rig.service.check(true).await.unwrap();
        rig.service.start_download().unwrap();
        wait_for_phase(&rig.service, UpdatePhase::Ready).await;

        rig.backend
            .installs
            .lock()
            .unwrap()
            .push_back(InstallReply::Fail("permission denied"));
        rig.service.request_install(true).unwrap();
        wait_for_phase(&rig.service, UpdatePhase::Error).await;
        let status = rig.service.snapshot();
        assert_eq!(status.error_kind, Some(UpdateErrorKind::Install));
        assert_eq!(rig.host.restarts.load(Ordering::SeqCst), 0);

        rig.service.request_install(true).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while rig.host.restarts.load(Ordering::SeqCst) == 0 {
            assert!(Instant::now() < deadline, "retry never reached restart");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(rig.backend.install_calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn failed_install_pending_is_discarded_by_recheck_or_auto_off() {
        let first = rig(false, fast_timeouts());
        first.queue_check_found("0.4.11");
        first.queue_download(DownloadReply::Bytes(vec![5]));
        first.service.check(true).await.unwrap();
        first.service.start_download().unwrap();
        wait_for_phase(&first.service, UpdatePhase::Ready).await;
        first
            .backend
            .installs
            .lock()
            .unwrap()
            .push_back(InstallReply::Fail("denied"));
        first.service.request_install(true).unwrap();
        wait_for_phase(&first.service, UpdatePhase::Error).await;
        assert_eq!(
            first.service.snapshot().error_kind,
            Some(UpdateErrorKind::Install)
        );

        // A fresh check result supersedes the package left by the failure.
        first.queue_check_found("0.4.11");
        first.service.check(true).await.unwrap();
        assert_eq!(first.service.snapshot().phase, UpdatePhase::Available);
        assert!(
            first.service.request_install(true).is_err(),
            "the stale pending package must be gone after a re-check"
        );

        // Turning auto-update off after the same failure discards it too.
        let second = rig(false, fast_timeouts());
        second.queue_check_found("0.4.11");
        second.queue_download(DownloadReply::Bytes(vec![5]));
        second.service.check(true).await.unwrap();
        second.service.start_download().unwrap();
        wait_for_phase(&second.service, UpdatePhase::Ready).await;
        second
            .backend
            .installs
            .lock()
            .unwrap()
            .push_back(InstallReply::Fail("denied"));
        second.service.request_install(true).unwrap();
        wait_for_phase(&second.service, UpdatePhase::Error).await;
        second.service.apply_auto_disabled();
        let status = second.service.snapshot();
        assert_eq!(status.phase, UpdatePhase::Available);
        assert_eq!(status.error_kind, None);
        assert!(second.service.request_install(true).is_err());
    }

    #[tokio::test]
    async fn download_without_content_length_keeps_progress_unknown() {
        let rig = rig(false, fast_timeouts());
        rig.queue_check_found("0.4.11");
        rig.service.check(true).await.unwrap();
        let (gate_tx, gate_rx) = tokio::sync::oneshot::channel();
        rig.queue_download(DownloadReply::GatedUnknownTotal { gate: gate_rx });
        let started = rig.service.start_download().unwrap();
        assert_eq!(started.phase, UpdatePhase::Downloading);
        assert_eq!(
            started.progress, None,
            "no Content-Length yet: progress stays unknown instead of 0%"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(rig.service.snapshot().progress, None);
        gate_tx.send(()).unwrap();
        wait_for_phase(&rig.service, UpdatePhase::Ready).await;
        let downloading: Vec<Option<u8>> = rig
            .host
            .emitted
            .lock()
            .unwrap()
            .iter()
            .filter(|status| status.phase == UpdatePhase::Downloading)
            .map(|status| status.progress)
            .collect();
        assert!(
            downloading.iter().all(Option::is_none),
            "downloading snapshots without a total must leave progress empty, saw {downloading:?}"
        );
    }

    #[tokio::test]
    async fn install_panic_returns_to_available_for_redownload() {
        let rig = rig(false, fast_timeouts());
        rig.queue_check_found("0.4.11");
        rig.queue_download(DownloadReply::Bytes(vec![5]));
        rig.service.check(true).await.unwrap();
        rig.service.start_download().unwrap();
        wait_for_phase(&rig.service, UpdatePhase::Ready).await;
        rig.backend
            .installs
            .lock()
            .unwrap()
            .push_back(InstallReply::Panic);
        rig.service.request_install(true).unwrap();
        wait_for_phase(&rig.service, UpdatePhase::Available).await;
        let status = rig.service.snapshot();
        assert_eq!(status.error_kind, None);
        assert_eq!(rig.host.restarts.load(Ordering::SeqCst), 0);
        assert!(rig.service.request_install(true).is_err());
    }

    #[tokio::test]
    async fn manual_check_waits_for_and_rechecks_after_background_check() {
        let rig = rig(false, fast_timeouts());
        let (hold_tx, hold_rx) = tokio::sync::oneshot::channel();
        *rig.backend.check_hold.lock().unwrap() = Some(hold_rx);
        let background = {
            let service = Arc::clone(&rig.service);
            tokio::spawn(async move { service.check(false).await })
        };
        let deadline = Instant::now() + Duration::from_secs(5);
        while rig.backend.check_calls.load(Ordering::SeqCst) == 0 {
            assert!(Instant::now() < deadline, "background check never started");
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        let manual = {
            let service = Arc::clone(&rig.service);
            tokio::spawn(async move { service.check(true).await })
        };
        while rig.service.snapshot().phase != UpdatePhase::Checking {
            assert!(
                Instant::now() < deadline,
                "manual check never entered the checking state"
            );
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        hold_tx.send(()).unwrap();
        background.await.unwrap().unwrap();
        let joined = manual.await.unwrap().unwrap();
        assert_eq!(joined.phase, UpdatePhase::UpToDate);
        assert_eq!(
            rig.backend.check_calls.load(Ordering::SeqCst),
            2,
            "the waiting manual check must issue its own request after the background one"
        );
    }

    #[tokio::test]
    async fn manual_check_after_background_failure_reports_the_failure() {
        let rig = rig(false, fast_timeouts());
        rig.backend
            .checks
            .lock()
            .unwrap()
            .push_back(CheckReply::Fail("offline"));
        rig.backend
            .checks
            .lock()
            .unwrap()
            .push_back(CheckReply::Fail("offline"));
        let (hold_tx, hold_rx) = tokio::sync::oneshot::channel();
        *rig.backend.check_hold.lock().unwrap() = Some(hold_rx);
        let background = {
            let service = Arc::clone(&rig.service);
            tokio::spawn(async move { service.check(false).await })
        };
        let deadline = Instant::now() + Duration::from_secs(5);
        while rig.backend.check_calls.load(Ordering::SeqCst) == 0 {
            assert!(Instant::now() < deadline, "background check never started");
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        let manual = {
            let service = Arc::clone(&rig.service);
            tokio::spawn(async move { service.check(true).await })
        };
        while rig.service.snapshot().phase != UpdatePhase::Checking {
            assert!(Instant::now() < deadline);
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        hold_tx.send(()).unwrap();
        background.await.unwrap().unwrap();
        let err = manual.await.unwrap().unwrap_err();
        assert!(err.to_string().contains("检查更新失败"));
        let status = rig.service.snapshot();
        assert_eq!(status.phase, UpdatePhase::Error);
        assert_eq!(status.error_kind, Some(UpdateErrorKind::Check));
    }

    #[tokio::test]
    async fn toggle_auto_off_from_download_error_returns_available() {
        let rig = rig(false, fast_timeouts());
        rig.queue_check_found("0.4.11");
        rig.queue_download(DownloadReply::Fail("connection reset"));
        rig.service.check(true).await.unwrap();
        rig.service.start_download().unwrap();
        wait_for_phase(&rig.service, UpdatePhase::Error).await;
        rig.service.apply_auto_disabled();
        let status = rig.service.snapshot();
        assert_eq!(status.phase, UpdatePhase::Available);
        assert_eq!(status.error_kind, None);
    }

    #[tokio::test]
    async fn download_total_timeout_sets_error_download() {
        let timeouts = UpdateTimeouts {
            check: Duration::from_secs(1),
            download_stall: Duration::from_secs(10),
            download_total: Duration::from_millis(40),
            stall_poll: Duration::from_millis(5),
        };
        let rig = rig(false, timeouts);
        rig.queue_check_found("0.4.11");
        rig.queue_download(DownloadReply::Hang);
        rig.queue_download(DownloadReply::Bytes(vec![1]));
        rig.service.check(true).await.unwrap();
        rig.service.start_download().unwrap();
        wait_for_phase(&rig.service, UpdatePhase::Error).await;
        assert_eq!(
            rig.service.snapshot().error_kind,
            Some(UpdateErrorKind::Download)
        );
        rig.service.start_download().unwrap();
        wait_for_phase(&rig.service, UpdatePhase::Ready).await;
    }

    #[tokio::test]
    async fn auto_trigger_skips_start_when_switch_is_off() {
        let rig = rig(false, fast_timeouts());
        rig.queue_check_found("0.4.11");
        rig.service.check(true).await.unwrap();
        let status = rig.service.start_download_inner(true).unwrap();
        assert_eq!(
            status.phase,
            UpdatePhase::Available,
            "the auto trigger must not start while the switch reads off"
        );
        assert_eq!(rig.backend.download_calls.load(Ordering::SeqCst), 0);

        rig.set_auto(true);
        rig.queue_download(DownloadReply::Bytes(vec![1]));
        rig.service.start_download_inner(true).unwrap();
        wait_for_phase(&rig.service, UpdatePhase::Ready).await;
        assert_eq!(rig.backend.download_calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn install_gate_blocks_when_active_jobs_are_unreadable() {
        let rig = rig(false, fast_timeouts());
        rig.queue_check_found("0.4.11");
        rig.queue_download(DownloadReply::Bytes(vec![5]));
        rig.service.check(true).await.unwrap();
        rig.service.start_download().unwrap();
        wait_for_phase(&rig.service, UpdatePhase::Ready).await;

        rig.host.fail_active_jobs(true);
        let err = rig.service.request_install(false).unwrap_err();
        assert!(err.to_string().contains("无法确认下载任务状态"));
        assert_eq!(
            rig.service.snapshot().phase,
            UpdatePhase::Ready,
            "a blocked gate must leave the ready package in place"
        );
        assert_eq!(rig.backend.install_calls.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn install_before_ready_is_rejected() {
        let rig = rig(false, fast_timeouts());
        assert!(rig.service.request_install(true).is_err());
        rig.queue_check_found("0.4.11");
        rig.service.check(true).await.unwrap();
        assert!(rig.service.request_install(true).is_err());
    }

    #[tokio::test]
    async fn unsupported_install_refuses_check_and_download() {
        let host = Arc::new(FakeHost::default());
        let backend = Arc::new(FakeBackend::default());
        let service = Arc::new(UpdaterService::new(
            "0.4.10".into(),
            false,
            settings_with_auto(true),
            Arc::clone(&host) as Arc<dyn UpdateHost>,
            Arc::clone(&backend) as Arc<dyn UpdateBackend>,
            fast_timeouts(),
        ));
        assert!(service.check(true).await.is_err());
        assert!(service.start_download().is_err());
        assert!(service.request_install(true).is_err());
        assert_eq!(backend.check_calls.load(Ordering::SeqCst), 0);
        assert_eq!(backend.download_calls.load(Ordering::SeqCst), 0);
    }
}
