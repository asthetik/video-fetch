//! In-app update check, background download and confirmed install.
//!
//! One service owns the only copy of the update state. Checks and downloads
//! run in the background; the verified package stays in memory until the user
//! confirms the restart, so the frontend only renders snapshots and events
//! and a recreated window never loses a ready update.

use std::any::Any;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_updater::{Update, UpdaterExt};

use crate::error::{AppError, AppResult};
use crate::models::AppSettings;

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
    /// Monotonic snapshot revision assigned under the state lock; clients
    /// drop any snapshot older than the last applied one, so events and IPC
    /// responses delivered out of order cannot roll the UI back.
    pub revision: u64,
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
/// path the updater replaces (deb installs go through the package manager);
/// macOS only from an `.app` bundle (a bare executable would have its parent
/// directory swapped by the plugin's bundle replacement).
pub fn update_supported(
    is_debug: bool,
    target_linux: bool,
    target_macos: bool,
    appimage_env: bool,
    current_exe: Option<&Path>,
) -> bool {
    if is_debug || (target_linux && !appimage_env) {
        return false;
    }
    if target_macos {
        return current_exe.is_some_and(is_macos_app_bundle);
    }
    true
}

/// The `.app` bundle root when `exe` sits at `.../Foo.app/Contents/MacOS/<binary>`
/// outside an App Translocation copy.
fn macos_bundle_root(exe: &Path) -> Option<&Path> {
    if exe
        .components()
        .any(|component| component.as_os_str() == "AppTranslocation")
    {
        return None;
    }
    let macos_dir = exe.parent()?;
    let contents = macos_dir.parent()?;
    let bundle = contents.parent()?;
    (macos_dir.file_name().is_some_and(|name| name == "MacOS")
        && contents.file_name().is_some_and(|name| name == "Contents")
        && bundle
            .file_name()
            .is_some_and(|name| name.to_string_lossy().ends_with(".app")))
    .then_some(bundle)
}

fn macos_bundle_supported(exe: &Path, read_only_volume: impl FnOnce(&Path) -> bool) -> bool {
    let Some(bundle) = macos_bundle_root(exe) else {
        return false;
    };
    !read_only_volume(bundle)
}

/// True when `exe` sits at a `.../Foo.app/Contents/MacOS/<binary>` bundle on
/// a writable volume and no component of its path is a symlink. A mounted
/// DMG or read-only volume cannot host the plugin's staged swap, and App
/// Translocation runs from a randomized read-only copy, so those are not
/// offered an in-app install that can only fail after the full download.
/// The plugin resolves the executable through tauri-utils' `current_exe()`,
/// which on macOS refuses any path with a symlink ancestor, so a bundle
/// reached through a symlink (a link in `/Applications` to a bundle on
/// another volume) is unsupported here too instead of failing every check
/// with a raw io error.
pub fn is_macos_app_bundle(exe: &Path) -> bool {
    macos_bundle_supported(exe, volume_is_read_only) && !has_symlink_ancestor(exe)
}

/// tauri-utils' `StartingBinary::has_symlink` rule: the path itself or any
/// ancestor whose `symlink_metadata` is a symlink. Unconditional: the bundle
/// check only runs on macOS in production, and a platform-independent rule
/// lets the Linux CI lane pin it.
fn has_symlink_ancestor(path: &Path) -> bool {
    path.ancestors().any(|ancestor| {
        ancestor
            .symlink_metadata()
            .is_ok_and(|meta| meta.file_type().is_symlink())
    })
}

#[cfg(target_os = "macos")]
fn volume_is_read_only(path: &Path) -> bool {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    // Probe the bundle and then its nearest existing ancestor: statfs reports
    // the mount flags (MNT_RDONLY covers read-only DMG and sealed volumes).
    let mut probe = path;
    loop {
        if let Ok(c_path) = CString::new(probe.as_os_str().as_bytes()) {
            let mut stats: libc::statfs = unsafe { std::mem::zeroed() };
            // SAFETY: c_path is NUL-terminated and stats is a writable
            // statfs buffer owned by this call.
            if unsafe { libc::statfs(c_path.as_ptr(), &mut stats) } == 0 {
                return stats.f_flags & libc::MNT_RDONLY as u32 != 0;
            }
        }
        match probe.parent() {
            Some(parent) if parent != probe => probe = parent,
            _ => return false,
        }
    }
}

#[cfg(not(target_os = "macos"))]
fn volume_is_read_only(_path: &Path) -> bool {
    false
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
        // Read on every emit (whole-percent steps, the status poll, each IPC
        // response): a SQL COUNT, never a decode of the whole job history.
        state
            .downloads
            .active_job_count()
            .map_err(|err| err.to_string())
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

/// How a failed installer run leaves the process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallFailure {
    /// Nothing was torn down: report the failure and keep the package for a
    /// retry.
    Retry(String),
    /// The pre-install teardown already ran (Windows installer launch failed
    /// after `on_before_exit`): the process must restart to recover.
    Restarting(String),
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
    fn install(&self, candidate: &UpdateCandidate, bytes: &[u8]) -> Result<(), InstallFailure>;
}

pub struct PluginBackend {
    app: AppHandle,
    /// Set when the plugin runs our `on_before_exit` hook (Windows installer
    /// launch) so a failed launch can be told apart from pre-hook errors.
    hook_ran: Arc<AtomicBool>,
}

impl PluginBackend {
    pub fn new(app: AppHandle) -> Self {
        Self {
            app,
            hook_ran: Arc::new(AtomicBool::new(false)),
        }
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
        // runs the app's exit cleanup before the launch. It deliberately does
        // not call `cleanup_before_exit`: the plugin invokes this hook before
        // `ShellExecuteW`, and a failed launch returns into a process that
        // must still restart cleanly (see `InstallFailure::Restarting`). On
        // success the plugin exits immediately after launching.
        let app = self.app.clone();
        let hook_ran = Arc::clone(&self.hook_ran);
        let builder = self
            .app
            .updater_builder()
            .timeout(timeout)
            .on_before_exit(move || {
                hook_ran.store(true, Ordering::SeqCst);
                if let Some(state) = app.try_state::<crate::commands::AppState>() {
                    state.downloads.shutdown_for_exit();
                    state.activity_log.flush();
                }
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

    fn install(&self, candidate: &UpdateCandidate, bytes: &[u8]) -> Result<(), InstallFailure> {
        let update = Self::plugin_update(candidate).map_err(InstallFailure::Retry)?;
        match update.install(bytes) {
            Ok(()) => Ok(()),
            Err(err) => Err(install_failure(
                self.hook_ran.swap(false, Ordering::SeqCst),
                err.to_string(),
            )),
        }
    }
}

/// Classify a plugin install error: if the pre-exit hook already ran (Windows
/// launch failure after teardown), the process must restart to recover.
fn install_failure(hook_ran: bool, err: String) -> InstallFailure {
    if hook_ran {
        InstallFailure::Restarting(err)
    } else {
        InstallFailure::Retry(err)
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
    /// Monotonic snapshot revision; bumped by every `snapshot()` under the
    /// state lock so revisions order snapshots the same way the lock orders
    /// the state changes they observed.
    revision: u64,
    phase: UpdatePhase,
    error_kind: Option<UpdateErrorKind>,
    candidate: Option<UpdateCandidate>,
    pending: Option<PendingUpdate>,
    progress: Option<u8>,
    /// Cancels the in-flight download task when auto-update is switched off.
    download_cancel: Option<tokio::sync::oneshot::Sender<()>>,
    /// Live manual check futures queued behind or owning the Checking phase;
    /// the last one ending restores `manual_previous` if Checking is still
    /// only the pre-check marker.
    manual_checkers: u32,
    /// State saved when the first live manual checker replaced it with
    /// Checking.
    manual_previous: Option<(UpdatePhase, Option<UpdateErrorKind>, Option<u8>)>,
}

impl ServiceState {
    /// Register a live manual check. Shows Checking and saves the previous
    /// state unless a download, ready package or install owns the phase.
    fn mark_manual_checking(&mut self) -> bool {
        self.manual_checkers += 1;
        self.mask_with_checking()
    }

    /// Start a waiting manual check's own request after the in-flight check
    /// released the lock: re-mask Checking unless the background result
    /// already left the phase again or another flow owns it.
    fn remark_manual_checking(&mut self) -> bool {
        self.mask_with_checking()
    }

    fn mask_with_checking(&mut self) -> bool {
        if matches!(
            self.phase,
            UpdatePhase::Checking
                | UpdatePhase::Downloading
                | UpdatePhase::Ready
                | UpdatePhase::Installing
        ) {
            return false;
        }
        self.manual_previous = Some((self.phase, self.error_kind, self.progress));
        self.phase = UpdatePhase::Checking;
        self.error_kind = None;
        self.progress = None;
        true
    }

    /// Unregister a live manual check. Only the last one to end restores the
    /// state saved before Checking, and only while the phase is still that
    /// bare marker (a result or another flow may have advanced it).
    fn end_manual_check(&mut self) -> bool {
        self.manual_checkers = self.manual_checkers.saturating_sub(1);
        if self.manual_checkers == 0 {
            if self.phase == UpdatePhase::Checking
                && self.error_kind.is_none()
                && let Some((phase, error_kind, progress)) = self.manual_previous.take()
            {
                self.phase = phase;
                self.error_kind = error_kind;
                self.progress = progress;
                return true;
            }
            self.manual_previous = None;
        }
        false
    }
}

type DownloadToken = (u64, UpdateCandidate, tokio::sync::oneshot::Receiver<()>);

/// Restores the pre-check phase when a manual check future is dropped while
/// it is queued or awaiting the backend (e.g. the IPC caller went away or a
/// panic): the last live manual checker returns the state instead of leaving
/// a permanent Checking marker.
struct ManualCheckGuard<'a> {
    service: &'a UpdaterService,
    armed: bool,
}

impl Drop for ManualCheckGuard<'_> {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let restored = self.service.lock_state().end_manual_check();
        if restored {
            self.service.emit();
        }
    }
}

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
        let (revision, phase, error_kind, version, notes, progress) = {
            let mut state = self.lock_state();
            state.revision = state.revision.wrapping_add(1);
            let candidate = state
                .candidate
                .as_ref()
                .map(|candidate| (candidate.version.clone(), candidate.notes.clone()));
            (
                state.revision,
                state.phase,
                state.error_kind,
                candidate.as_ref().map(|(version, _)| version.clone()),
                candidate.and_then(|(_, notes)| notes),
                state.progress,
            )
        };
        UpdateStatus {
            revision,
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
        let mut manual_guard = ManualCheckGuard {
            service: self,
            armed: false,
        };
        // A background check holds this lock while in flight. A manual check
        // waits for it and then runs its own request while holding the same
        // guard (dropping and re-locking would hand the permit around and can
        // livelock with concurrent waiters).
        let _checking = match self.checking.try_lock() {
            Ok(guard) => guard,
            Err(_) if !manual => return Ok(self.snapshot()),
            Err(_) => {
                // A background check holds the lock: show the checking state
                // (unless an update is already in progress) so later clicks
                // hit the busy guard instead of queueing more waiters, then
                // wait and run this manual check while holding the lock. The
                // guard counts this live checker through both the wait and
                // the request, so a cancellation only restores the saved
                // state after the last queued manual check is gone.
                let marked = {
                    let mut state = self.lock_state();
                    let marked = state.mark_manual_checking();
                    manual_guard.armed = true;
                    marked
                };
                if marked {
                    self.emit();
                }
                self.checking.lock().await
            }
        };
        let mark_started = {
            let mut state = self.lock_state();
            // The in-flight check may have advanced to a download or a ready
            // package while this manual caller waited: never overwrite it.
            if matches!(
                state.phase,
                UpdatePhase::Downloading | UpdatePhase::Ready | UpdatePhase::Installing
            ) {
                drop(state);
                return Ok(self.snapshot());
            }
            if !manual {
                false
            } else if manual_guard.armed {
                // Acquired the lock after waiting: the background result may
                // have moved off Checking, so start our own checking cycle.
                state.remark_manual_checking()
            } else {
                manual_guard.armed = true;
                state.mark_manual_checking()
            }
        };
        if mark_started {
            self.emit();
        }
        match self.backend.check(self.timeouts.check).await {
            Ok(Some(candidate)) => {
                enum CheckApplied {
                    /// Another flow (download/install/retry) owns the state.
                    Untouched,
                    /// Same version as a failed install's verified package:
                    /// keep the package; `true` when Checking was masking the
                    /// install-failure state and must be restored.
                    RetryKept(bool),
                    /// A new candidate supersedes the previous state.
                    Available,
                }
                let applied = {
                    let mut state = self.lock_state();
                    // A failed install keeps its verified package for retry;
                    // a check that sees the same version must not discard it
                    // nor auto-redownload it.
                    let retry_kept = state
                        .pending
                        .as_ref()
                        .is_some_and(|pending| pending.candidate.version == candidate.version)
                        && (state.phase == UpdatePhase::Checking
                            || (state.phase == UpdatePhase::Error
                                && state.error_kind == Some(UpdateErrorKind::Install)));
                    // A concurrent toggle/download flow may have moved past
                    // the check while the background task was waiting.
                    if retry_kept {
                        state.candidate = Some(candidate);
                        if state.phase == UpdatePhase::Checking {
                            state.phase = UpdatePhase::Error;
                            state.error_kind = Some(UpdateErrorKind::Install);
                            state.progress = None;
                            CheckApplied::RetryKept(true)
                        } else {
                            CheckApplied::RetryKept(false)
                        }
                    } else if matches!(
                        state.phase,
                        UpdatePhase::Downloading | UpdatePhase::Ready | UpdatePhase::Installing
                    ) {
                        CheckApplied::Untouched
                    } else {
                        state.candidate = Some(candidate);
                        // A pending package belongs to a different version
                        // (or the install retry state above); a new version
                        // supersedes it.
                        state.pending = None;
                        state.phase = UpdatePhase::Available;
                        state.error_kind = None;
                        state.progress = None;
                        CheckApplied::Available
                    }
                };
                match applied {
                    CheckApplied::Untouched | CheckApplied::RetryKept(false) => Ok(self.snapshot()),
                    CheckApplied::RetryKept(true) => {
                        self.emit();
                        Ok(self.snapshot())
                    }
                    CheckApplied::Available => {
                        self.emit();
                        let _ = self.start_download_inner(true);
                        Ok(self.snapshot())
                    }
                }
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
                if !manual {
                    // Background failures stay silent and leave the state as
                    // it was; the next scheduled check retries.
                    return Ok(self.snapshot());
                }
                enum CheckError {
                    Untouched,
                    /// The verified package kept from a failed install stays
                    /// retryable; `true` when a restored error state must be
                    /// emitted.
                    RetryKept(bool),
                    Recorded,
                }
                let recorded = {
                    let mut state = self.lock_state();
                    let retry_kept = state.pending.is_some()
                        && (state.phase == UpdatePhase::Checking
                            || (state.phase == UpdatePhase::Error
                                && state.error_kind == Some(UpdateErrorKind::Install)));
                    if matches!(
                        state.phase,
                        UpdatePhase::Downloading | UpdatePhase::Ready | UpdatePhase::Installing
                    ) {
                        CheckError::Untouched
                    } else if retry_kept {
                        // A failed check cannot vouch for a new version, but
                        // the package kept from a failed install is still
                        // verified and retryable.
                        if state.phase == UpdatePhase::Checking {
                            state.phase = UpdatePhase::Error;
                            state.error_kind = Some(UpdateErrorKind::Install);
                            state.progress = None;
                            CheckError::RetryKept(true)
                        } else {
                            CheckError::RetryKept(false)
                        }
                    } else {
                        // A failed check cannot vouch for a previously known
                        // candidate either: clear it so the badge, notes and
                        // download trigger match the error state.
                        state.candidate = None;
                        state.pending = None;
                        state.phase = UpdatePhase::Error;
                        state.error_kind = Some(UpdateErrorKind::Check);
                        state.progress = None;
                        CheckError::Recorded
                    }
                };
                match recorded {
                    CheckError::Recorded | CheckError::RetryKept(true) => self.emit(),
                    CheckError::Untouched | CheckError::RetryKept(false) => {}
                }
                Err(AppError::Message(format!("检查更新失败：{err}")))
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

    /// Discard a download in flight or a ready package. This is the switch's
    /// on -> off transition path and the manual cancel/discard path when
    /// auto-update is off (explicitly not wanting the update).
    pub fn apply_auto_disabled(&self) {
        self.discard_pending();
    }

    /// Discard an in-flight download or a ready package directly (manual
    /// cancel/discard when auto-update is off). Emits a status update when
    /// the phase changed.
    pub fn discard_pending(&self) {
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
        enum BlockingOutcome {
            Installed,
            Retry(String, PendingUpdate),
            Restarting(String),
        }
        let backend = Arc::clone(&self.backend);
        let task_candidate = candidate.clone();
        let joined =
            tokio::task::spawn_blocking(move || match backend.install(&task_candidate, &bytes) {
                Ok(()) => BlockingOutcome::Installed,
                Err(InstallFailure::Retry(err)) => BlockingOutcome::Retry(
                    err,
                    PendingUpdate {
                        candidate: task_candidate,
                        bytes,
                    },
                ),
                Err(InstallFailure::Restarting(err)) => BlockingOutcome::Restarting(err),
            })
            .await;
        match joined {
            Ok(BlockingOutcome::Installed) => {
                // macOS/Linux: the new bundle is in place and the plugin does
                // not restart. request_restart triggers RunEvent::Exit, which
                // runs the app's own cleanup before relaunching.
                // Windows never returns from install: the plugin exits with
                // the installer launched and `on_before_exit` already ran the
                // same cleanup.
                self.host.restart();
            }
            Ok(BlockingOutcome::Restarting(err)) => {
                // The Windows installer launch failed after the pre-exit
                // teardown already ran; restart into a clean process instead
                // of leaving downloads disabled and the state half torn down.
                tracing::warn!(
                    target: "core",
                    "update: 安装启动失败，重启恢复: {}",
                    crate::activity_log::clean_log_message(&err)
                );
                self.host.restart();
            }
            Ok(BlockingOutcome::Retry(err, pending)) => {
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

            fn install(
                &self,
                _candidate: &UpdateCandidate,
                _bytes: &[u8],
            ) -> Result<(), InstallFailure> {
                Err(InstallFailure::Retry("unsupported".into()))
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
        /// Windows installer launch failed after on_before_exit ran.
        RestartAfterHook(&'static str),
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

        fn install(
            &self,
            _candidate: &UpdateCandidate,
            _bytes: &[u8],
        ) -> Result<(), InstallFailure> {
            self.install_calls.fetch_add(1, Ordering::SeqCst);
            match self
                .installs
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or(InstallReply::Ok)
            {
                InstallReply::Ok => Ok(()),
                InstallReply::Fail(message) => Err(InstallFailure::Retry(message.to_string())),
                InstallReply::RestartAfterHook(message) => {
                    Err(InstallFailure::Restarting(message.to_string()))
                }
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

    /// Watchdogs far beyond the `wait_for_phase` horizon. The gated fakes hold
    /// their download open across task hops (one test sleeps 20 ms before
    /// opening the gate), so a short stall here races the test thread on a
    /// loaded runner and can flip a gated download to `Error` before its gate
    /// opens. Only the stalled-download test needs a short stall, and it
    /// passes its own.
    fn fast_timeouts() -> UpdateTimeouts {
        UpdateTimeouts {
            check: Duration::from_secs(1),
            download_stall: Duration::from_secs(60),
            download_total: Duration::from_secs(60),
            stall_poll: Duration::from_millis(5),
        }
    }

    #[test]
    fn update_supported_rejects_debug_builds_and_non_appimage_linux() {
        assert!(!update_supported(true, false, false, true, None));
        assert!(!update_supported(true, true, false, true, None));
        assert!(!update_supported(false, true, false, false, None));
        assert!(update_supported(false, true, false, true, None));
        assert!(update_supported(false, false, false, false, None));
    }

    #[test]
    fn macos_support_requires_an_app_bundle_layout() {
        let bundled = Path::new("/Applications/Video Fetch.app/Contents/MacOS/video-fetch");
        assert!(is_macos_app_bundle(bundled));
        assert!(update_supported(false, false, true, false, Some(bundled)));
        // A bare release binary has no bundle to swap: the plugin would
        // replace its parent directory.
        let bare = Path::new("/Users/x/video-fetch/target/release/video-fetch");
        assert!(!is_macos_app_bundle(bare));
        assert!(!update_supported(false, false, true, false, Some(bare)));
        assert!(!update_supported(false, false, true, false, None));
        assert!(!is_macos_app_bundle(Path::new(
            "/Applications/Video Fetch.app/Contents/Resources/x"
        )));
        assert!(!is_macos_app_bundle(Path::new(
            "/Applications/NotAnApp/Contents/MacOS/x"
        )));
        // A mounted DMG or read-only volume cannot host the staged swap; a
        // writable external volume can. App Translocation always runs from a
        // randomized read-only copy.
        let mounted = Path::new("/Volumes/Video Fetch/Video Fetch.app/Contents/MacOS/video-fetch");
        assert!(macos_bundle_supported(mounted, |_| false));
        assert!(!macos_bundle_supported(mounted, |_| true));
        assert!(!macos_bundle_supported(bundled, |_| true));
        let translocated = Path::new(
            "/private/var/folders/x/T/AppTranslocation/ABC/d/Video Fetch.app/Contents/MacOS/video-fetch",
        );
        assert!(!is_macos_app_bundle(translocated));
        assert!(!macos_bundle_supported(translocated, |_| false));
        assert!(!update_supported(
            false,
            false,
            true,
            false,
            Some(translocated)
        ));
    }

    /// The plugin resolves the executable through tauri-utils' `current_exe()`,
    /// which on macOS rejects any path with a symlink ancestor (a link in
    /// `/Applications` to a bundle on another volume, or a symlinked parent
    /// directory) with a raw io error on every check. The support check
    /// applies the same rule so such a bundle is reported as unsupported.
    #[cfg(unix)]
    #[test]
    fn macos_support_rejects_a_bundle_behind_a_symlink() {
        let dir = tempfile::tempdir().unwrap();
        // `tempdir` lives under `/var`, itself a symlink on macOS; the real
        // bundle path has no symlink ancestor once canonicalized.
        let real = dir.path().canonicalize().unwrap();
        let bundle = real.join("Real.app");
        std::fs::create_dir_all(bundle.join("Contents/MacOS")).unwrap();
        let exe = bundle.join("Contents/MacOS/video-fetch");
        assert!(is_macos_app_bundle(&exe));

        let linked_bundle = real.join("Linked.app");
        std::os::unix::fs::symlink(&bundle, &linked_bundle).unwrap();
        let linked_exe = linked_bundle.join("Contents/MacOS/video-fetch");
        assert!(!is_macos_app_bundle(&linked_exe));
        assert!(!update_supported(
            false,
            false,
            true,
            false,
            Some(&linked_exe)
        ));

        let linked_dir = real.join("linked-dir");
        std::os::unix::fs::symlink(&real, &linked_dir).unwrap();
        let through_dir = linked_dir.join("Real.app/Contents/MacOS/video-fetch");
        assert!(!is_macos_app_bundle(&through_dir));
    }

    #[test]
    fn status_serializes_camel_case_and_outcomes_are_tagged() {
        let status = UpdateStatus {
            revision: 7,
            phase: UpdatePhase::Available,
            error_kind: None,
            current_version: "0.4.10".into(),
            available_version: Some("1.2.3".into()),
            notes: Some("notes".into()),
            progress: None,
            auto_update_enabled: true,
            supported: true,
            active_jobs: 1,
        };
        let json = serde_json::to_value(&status).unwrap();
        assert_eq!(json["revision"], 7);
        assert_eq!(json["phase"], "available");
        assert_eq!(json["currentVersion"], "0.4.10");
        assert_eq!(json["availableVersion"], "1.2.3");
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
    fn install_failure_after_hook_requests_restart_otherwise_retry() {
        assert_eq!(
            install_failure(true, "ShellExecute failed".into()),
            InstallFailure::Restarting("ShellExecute failed".into())
        );
        assert_eq!(
            install_failure(false, "denied".into()),
            InstallFailure::Retry("denied".into())
        );
    }

    #[tokio::test]
    async fn snapshots_carry_strictly_increasing_revisions() {
        let rig = rig(true, fast_timeouts());
        rig.queue_check_found("1.2.3");
        rig.queue_download(DownloadReply::Bytes(vec![1, 2, 3]));
        rig.service.check(true).await.unwrap();
        wait_for_phase(&rig.service, UpdatePhase::Ready).await;

        let first = rig.service.snapshot().revision;
        let second = rig.service.snapshot().revision;
        assert!(second > first, "snapshot revisions must increase");

        let (emitted_count, unique_revisions) = {
            let emitted = rig.host.emitted.lock().unwrap();
            let mut revisions: Vec<u64> = emitted.iter().map(|status| status.revision).collect();
            let count = revisions.len();
            revisions.sort_unstable();
            revisions.dedup();
            (count, revisions)
        };
        assert!(emitted_count > 0);
        assert_eq!(
            unique_revisions.len(),
            emitted_count,
            "every emitted snapshot carries its own revision"
        );

        // Concurrent snapshots draw strictly increasing revisions per caller:
        // revisions order snapshots the same way the state lock does, so a
        // late-delivered older event always carries a smaller revision.
        let mut handles = Vec::new();
        for _ in 0..8 {
            let service = Arc::clone(&rig.service);
            handles.push(tokio::spawn(async move {
                let mut last = 0;
                for _ in 0..25 {
                    let revision = service.snapshot().revision;
                    assert!(revision > last, "revision went backwards");
                    last = revision;
                }
            }));
        }
        for handle in handles {
            handle.await.unwrap();
        }
    }

    #[test]
    fn enum_and_outcome_wire_sets_match_the_golden_fixture() {
        let fixture: serde_json::Value =
            serde_json::from_str(include_str!("../../src/types.contract.json")).unwrap();
        let phases = serde_json::to_value([
            UpdatePhase::Idle,
            UpdatePhase::Checking,
            UpdatePhase::UpToDate,
            UpdatePhase::Available,
            UpdatePhase::Downloading,
            UpdatePhase::Ready,
            UpdatePhase::Error,
            UpdatePhase::Installing,
        ])
        .unwrap();
        assert_eq!(phases, fixture["UpdatePhase"]);
        let kinds = serde_json::to_value([
            UpdateErrorKind::Check,
            UpdateErrorKind::Download,
            UpdateErrorKind::Install,
        ])
        .unwrap();
        assert_eq!(kinds, fixture["UpdateErrorKind"]);
        let outcomes = serde_json::to_value([
            InstallOutcome::Started,
            InstallOutcome::Blocked { active_jobs: 3 },
        ])
        .unwrap();
        assert_eq!(outcomes, fixture["InstallOutcome"]);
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
        rig.queue_check_found("1.2.3");
        rig.queue_download(DownloadReply::Bytes(vec![1, 2, 3, 4]));

        let status = rig.service.check(true).await.unwrap();
        // The spawned download task runs on the Tauri runtime and may already
        // have finished by the time the snapshot is taken.
        assert!(
            matches!(status.phase, UpdatePhase::Downloading | UpdatePhase::Ready),
            "auto-enabled check must start the download, saw {:?}",
            status.phase
        );
        assert_eq!(status.available_version.as_deref(), Some("1.2.3"));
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
        rig.queue_check_found("1.2.3");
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
        rig.queue_check_found("1.2.3");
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
        rig.queue_check_found("1.2.3");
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
        rig.queue_check_found("1.2.3");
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
        let rig = rig(
            false,
            UpdateTimeouts {
                download_stall: Duration::from_millis(40),
                ..fast_timeouts()
            },
        );
        rig.queue_check_found("1.2.3");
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
        rig.queue_check_found("1.2.3");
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
        rig.queue_check_found("1.2.3");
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
        rig.queue_check_found("1.2.3");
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
    async fn failed_install_pending_is_replaced_by_new_version_or_discarded_by_auto_off() {
        let first = rig(false, fast_timeouts());
        first.queue_check_found("1.2.3");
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

        // A check that finds a newer version supersedes the failed package.
        first.queue_check_found("0.4.12");
        first.service.check(true).await.unwrap();
        let status = first.service.snapshot();
        assert_eq!(status.phase, UpdatePhase::Available);
        assert_eq!(status.available_version.as_deref(), Some("0.4.12"));
        assert_eq!(status.error_kind, None);
        assert!(
            first.service.request_install(true).is_err(),
            "the previous version's package must be gone after a newer check"
        );

        // Turning auto-update off after the same failure discards the package too.
        let second = rig(false, fast_timeouts());
        second.queue_check_found("1.2.3");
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
        rig.queue_check_found("1.2.3");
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
        rig.queue_check_found("1.2.3");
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
        // Let the manual task reach the in-flight lock and mark Checking
        // before the background check completes.
        while rig.service.snapshot().phase != UpdatePhase::Checking {
            assert!(
                Instant::now() < deadline,
                "the waiting manual check must show Checking"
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
            assert!(
                Instant::now() < deadline,
                "the waiting manual check must show Checking"
            );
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
        rig.queue_check_found("1.2.3");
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
        rig.queue_check_found("1.2.3");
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
        rig.queue_check_found("1.2.3");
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
    async fn manual_check_never_overwrites_an_advanced_background_result() {
        let rig = rig(true, fast_timeouts());
        rig.queue_check_found("1.2.3");
        let (gate_tx, gate_rx) = tokio::sync::oneshot::channel();
        rig.queue_download(DownloadReply::GatedBytes {
            bytes: vec![7, 7],
            gate: gate_rx,
        });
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
                "the waiting manual check must show Checking"
            );
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        hold_tx.send(()).unwrap();
        background.await.unwrap().unwrap();
        let joined = manual.await.unwrap().unwrap();
        assert_eq!(
            joined.phase,
            UpdatePhase::Downloading,
            "the manual caller must keep the auto-started download state"
        );
        assert_eq!(joined.available_version.as_deref(), Some("1.2.3"));
        assert_eq!(
            rig.backend.check_calls.load(Ordering::SeqCst),
            1,
            "the manual check must not issue a second request over a download in flight"
        );
        gate_tx.send(()).unwrap();
        wait_for_phase(&rig.service, UpdatePhase::Ready).await;
    }

    #[tokio::test]
    async fn failed_manual_recheck_clears_stale_candidate() {
        let rig = rig(false, fast_timeouts());
        rig.queue_check_found("1.2.3");
        rig.service.check(true).await.unwrap();
        assert_eq!(rig.service.snapshot().phase, UpdatePhase::Available);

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
        assert_eq!(status.available_version, None);
        assert_eq!(status.notes, None);
        assert!(rig.service.start_download().is_err());
    }

    #[tokio::test]
    async fn install_gate_blocks_when_active_jobs_are_unreadable() {
        let rig = rig(false, fast_timeouts());
        rig.queue_check_found("1.2.3");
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
    async fn waiting_manual_check_marks_checking_and_blocks_repeat_clicks() {
        let rig = rig(false, fast_timeouts());
        let (hold_tx, hold_rx) = tokio::sync::oneshot::channel();
        *rig.backend.check_hold.lock().unwrap() = Some(hold_rx);
        let background = {
            let service = Arc::clone(&rig.service);
            tokio::spawn(async move { service.check(false).await })
        };
        let deadline = Instant::now() + Duration::from_secs(5);
        while rig.backend.check_calls.load(Ordering::SeqCst) == 0 {
            assert!(Instant::now() < deadline);
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        let manual = {
            let service = Arc::clone(&rig.service);
            tokio::spawn(async move { service.check(true).await })
        };
        while rig.service.snapshot().phase != UpdatePhase::Checking {
            assert!(
                Instant::now() < deadline,
                "a waiting manual check must show the checking state"
            );
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        // A repeat click while Checking is a busy no-op, not another waiter.
        let repeat = rig.service.check(true).await.unwrap();
        assert_eq!(repeat.phase, UpdatePhase::Checking);
        hold_tx.send(()).unwrap();
        background.await.unwrap().unwrap();
        let joined = manual.await.unwrap().unwrap();
        assert_eq!(joined.phase, UpdatePhase::UpToDate);
        assert_eq!(
            rig.backend.check_calls.load(Ordering::SeqCst),
            2,
            "only the background check and the one manual re-check may run"
        );
    }

    #[tokio::test]
    async fn cancelled_waiting_manual_check_restores_the_previous_phase() {
        let rig = rig(false, fast_timeouts());
        let (hold_tx, hold_rx) = tokio::sync::oneshot::channel();
        *rig.backend.check_hold.lock().unwrap() = Some(hold_rx);
        let background = {
            let service = Arc::clone(&rig.service);
            tokio::spawn(async move { service.check(false).await })
        };
        let deadline = Instant::now() + Duration::from_secs(5);
        while rig.backend.check_calls.load(Ordering::SeqCst) == 0 {
            assert!(Instant::now() < deadline);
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
        manual.abort();
        assert!(manual.await.is_err(), "manual task was aborted");
        let restore_deadline = Instant::now() + Duration::from_secs(5);
        while rig.service.snapshot().phase != UpdatePhase::Idle {
            assert!(
                Instant::now() < restore_deadline,
                "an aborted waiter must restore the previous phase"
            );
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        hold_tx.send(()).unwrap();
        background.await.unwrap().unwrap();
        assert_eq!(rig.service.snapshot().phase, UpdatePhase::UpToDate);
        assert_eq!(rig.backend.check_calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn cancelled_manual_check_during_backend_request_restores_the_previous_phase() {
        let rig = rig(false, fast_timeouts());
        let (hold_tx, hold_rx) = tokio::sync::oneshot::channel();
        *rig.backend.check_hold.lock().unwrap() = Some(hold_rx);
        let manual = {
            let service = Arc::clone(&rig.service);
            tokio::spawn(async move { service.check(true).await })
        };
        let deadline = Instant::now() + Duration::from_secs(5);
        while rig.backend.check_calls.load(Ordering::SeqCst) == 0 {
            assert!(
                Instant::now() < deadline,
                "manual check never reached the backend"
            );
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        assert_eq!(rig.service.snapshot().phase, UpdatePhase::Checking);
        manual.abort();
        assert!(manual.await.is_err(), "manual task was aborted");
        let restore_deadline = Instant::now() + Duration::from_secs(5);
        while rig.service.snapshot().phase != UpdatePhase::Idle {
            assert!(
                Instant::now() < restore_deadline,
                "an aborted manual request must restore the previous phase"
            );
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        drop(hold_tx);
        // The check lock and state are reusable after the abort.
        let checked = rig.service.check(true).await.unwrap();
        assert_eq!(checked.phase, UpdatePhase::UpToDate);
        assert_eq!(rig.backend.check_calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn manual_checker_counts_restore_only_after_the_last_live_checker() {
        let mut state = ServiceState {
            phase: UpdatePhase::Available,
            candidate: Some(UpdateCandidate {
                version: "1.2.3".into(),
                notes: None,
                handle: Arc::new(()),
            }),
            ..ServiceState::default()
        };
        // Two manual checks queued behind the same background check.
        assert!(state.mark_manual_checking());
        assert_eq!(state.phase, UpdatePhase::Checking);
        assert_eq!(state.manual_checkers, 1);
        assert!(!state.mark_manual_checking());
        assert_eq!(state.manual_checkers, 2);
        // The first cancels: the second is still waiting, keep Checking.
        assert!(!state.end_manual_check());
        assert_eq!(state.phase, UpdatePhase::Checking);
        // The last cancels: restore the saved phase and candidate.
        assert!(state.end_manual_check());
        assert_eq!(state.phase, UpdatePhase::Available);
        assert!(state.candidate.is_some());

        // A waiter that acquires the lock after the background result moved
        // the phase re-masks Checking with the new previous state.
        state.phase = UpdatePhase::UpToDate;
        assert!(state.mark_manual_checking());
        state.phase = UpdatePhase::Available;
        assert!(state.remark_manual_checking());
        assert_eq!(state.phase, UpdatePhase::Checking);
        assert!(state.end_manual_check());
        assert_eq!(state.phase, UpdatePhase::Available);

        // A result that advances the phase before the guard drops is not
        // overwritten by the restore.
        state.phase = UpdatePhase::UpToDate;
        assert!(state.mark_manual_checking());
        state.phase = UpdatePhase::Downloading;
        assert!(!state.end_manual_check());
        assert_eq!(state.phase, UpdatePhase::Downloading);
    }

    #[tokio::test]
    async fn periodic_recheck_keeps_failed_install_pending_for_retry() {
        let rig = rig(false, fast_timeouts());
        rig.queue_check_found("1.2.3");
        rig.queue_download(DownloadReply::Bytes(vec![5]));
        rig.service.check(true).await.unwrap();
        rig.service.start_download().unwrap();
        wait_for_phase(&rig.service, UpdatePhase::Ready).await;
        rig.backend
            .installs
            .lock()
            .unwrap()
            .push_back(InstallReply::Fail("denied"));
        rig.service.request_install(true).unwrap();
        wait_for_phase(&rig.service, UpdatePhase::Error).await;
        assert_eq!(
            rig.service.snapshot().error_kind,
            Some(UpdateErrorKind::Install)
        );

        // The same version reported again must not drop the verified package.
        rig.queue_check_found("1.2.3");
        let checked = rig.service.check(false).await.unwrap();
        assert_eq!(checked.phase, UpdatePhase::Error);
        assert_eq!(checked.error_kind, Some(UpdateErrorKind::Install));
        assert_eq!(rig.backend.download_calls.load(Ordering::SeqCst), 1);

        // A manual re-check of the same version keeps it too and restores
        // the install-failure state instead of lingering in Checking.
        rig.queue_check_found("1.2.3");
        let checked = rig.service.check(true).await.unwrap();
        assert_eq!(checked.phase, UpdatePhase::Error);
        assert_eq!(checked.error_kind, Some(UpdateErrorKind::Install));
        assert_eq!(checked.available_version.as_deref(), Some("1.2.3"));
        assert_eq!(rig.service.snapshot().phase, UpdatePhase::Error);
        assert_eq!(rig.backend.download_calls.load(Ordering::SeqCst), 1);

        // The retained package still backs a retry.
        rig.backend
            .installs
            .lock()
            .unwrap()
            .push_back(InstallReply::Ok);
        rig.service.request_install(true).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while rig.host.restarts.load(Ordering::SeqCst) == 0 {
            assert!(Instant::now() < deadline, "retained retry never installed");
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    }

    #[tokio::test]
    async fn failed_manual_recheck_keeps_install_retry_pending() {
        let rig = rig(false, fast_timeouts());
        rig.queue_check_found("1.2.3");
        rig.queue_download(DownloadReply::Bytes(vec![5]));
        rig.service.check(true).await.unwrap();
        rig.service.start_download().unwrap();
        wait_for_phase(&rig.service, UpdatePhase::Ready).await;
        rig.backend
            .installs
            .lock()
            .unwrap()
            .push_back(InstallReply::Fail("denied"));
        rig.service.request_install(true).unwrap();
        wait_for_phase(&rig.service, UpdatePhase::Error).await;

        rig.backend
            .checks
            .lock()
            .unwrap()
            .push_back(CheckReply::Fail("offline"));
        let err = rig.service.check(true).await.unwrap_err();
        assert!(err.to_string().contains("offline"));
        let status = rig.service.snapshot();
        assert_eq!(status.phase, UpdatePhase::Error);
        assert_eq!(status.error_kind, Some(UpdateErrorKind::Install));
        assert_eq!(status.available_version.as_deref(), Some("1.2.3"));
        assert_eq!(rig.backend.download_calls.load(Ordering::SeqCst), 1);

        rig.backend
            .installs
            .lock()
            .unwrap()
            .push_back(InstallReply::Ok);
        rig.service.request_install(true).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while rig.host.restarts.load(Ordering::SeqCst) == 0 {
            assert!(Instant::now() < deadline, "retained retry never installed");
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    }

    #[tokio::test]
    async fn install_launch_failure_after_teardown_requests_restart() {
        let rig = rig(false, fast_timeouts());
        rig.queue_check_found("1.2.3");
        rig.queue_download(DownloadReply::Bytes(vec![5]));
        rig.service.check(true).await.unwrap();
        rig.service.start_download().unwrap();
        wait_for_phase(&rig.service, UpdatePhase::Ready).await;
        rig.backend
            .installs
            .lock()
            .unwrap()
            .push_back(InstallReply::RestartAfterHook("ShellExecute failed"));
        rig.service.request_install(true).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while rig.host.restarts.load(Ordering::SeqCst) == 0 {
            assert!(Instant::now() < deadline, "launch failure must restart");
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        let status = rig.service.snapshot();
        assert_eq!(status.phase, UpdatePhase::Installing);
        assert_eq!(status.error_kind, None);
    }

    #[tokio::test]
    async fn install_before_ready_is_rejected() {
        let rig = rig(false, fast_timeouts());
        assert!(rig.service.request_install(true).is_err());
        rig.queue_check_found("1.2.3");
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
