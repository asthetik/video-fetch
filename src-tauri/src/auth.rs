use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use md5::{Digest, Md5};

use crate::cookies::{self, Cookie};
use crate::error::{AppError, AppResult};
use crate::fsutil::{
    restrict_private_file_perms, staging_suffix, sync_parent_dir, warn_unrestricted,
};
use crate::models::AuthStatus;

const COOKIES_FILENAME: &str = "cookies.txt";
const AUTH_JSON_FILENAME: &str = "auth_cookies.json";
const EXPIRED_MARKER_FILENAME: &str = "auth_possibly_expired.marker";

fn cookies_fingerprint(cookies: &[Cookie]) -> String {
    let payload = serde_json::to_string(cookies).unwrap_or_default();
    let digest = Md5::digest(payload.as_bytes());
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

pub trait AuthStore: Send + Sync {
    fn get(&self) -> AppResult<Option<String>>;
    fn set(&self, value: &str) -> AppResult<()>;
    /// Forget the stored value together with anything an interrupted write
    /// left beside it, so logout leaves no session bytes at rest.
    fn delete(&self) -> AppResult<()>;
}

/// File-only storage for the auth cookies JSON.
///
/// The app deliberately does not use the OS keychain: unsigned macOS builds
/// trigger a login-keychain password prompt on every read/write, and the same
/// secret is already mirrored to `auth_cookies.json` plus the yt-dlp
/// `cookies.txt`. Treat `auth_cookies.json` as a secret; it gets owner-only
/// permissions on Unix.
pub struct FileStore {
    file_path: PathBuf,
    write_lock: Mutex<()>,
}

impl FileStore {
    pub fn new(cache_dir: &Path) -> Self {
        Self {
            file_path: cache_dir.join(AUTH_JSON_FILENAME),
            write_lock: Mutex::new(()),
        }
    }

    /// A fresh sibling of the cookie file for this write. Unique per attempt,
    /// so two writers, a stale temp, or a planted symlink can never collide
    /// with, adopt, or be written through by this one.
    fn temp_path(&self) -> AppResult<PathBuf> {
        let Some(name) = self.file_path.file_name() else {
            return Err(AppError::Message("auth store path has no file name".into()));
        };
        let mut tmp_name = name.to_os_string();
        tmp_name.push(format!(".{}.tmp", staging_suffix()));
        Ok(self.file_path.with_file_name(tmp_name))
    }

    /// Remove the staging siblings a kill between `write_all` and `rename`
    /// in `set` left behind: only a returned error removes its own staging
    /// file, and a stranded one holds the full session cookie JSON. Only
    /// `auth_cookies.json.<suffix>.tmp` names match, so nothing else in the
    /// directory is touched; a failed removal is ignored, as for the jar's
    /// stranded sweep, so a surprise in the cache directory cannot fail
    /// logout. Callers hold `write_lock`: no other `set` on this store is
    /// mid-write, so every staging sibling on disk is a leftover.
    fn remove_stranded(&self) {
        let Some(dir) = self.file_path.parent() else {
            return;
        };
        let mut prefix = std::ffi::OsString::from(AUTH_JSON_FILENAME);
        prefix.push(".");
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let bytes = name.as_encoded_bytes();
            if bytes.starts_with(prefix.as_encoded_bytes()) && bytes.ends_with(b".tmp") {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
}

impl AuthStore for FileStore {
    fn get(&self) -> AppResult<Option<String>> {
        if self.file_path.exists() {
            let text = fs::read_to_string(&self.file_path)?;
            if text.trim().is_empty() {
                return Ok(None);
            }
            return Ok(Some(text));
        }
        Ok(None)
    }

    fn set(&self, value: &str) -> AppResult<()> {
        // Serialize writes and replace the file atomically (temp + rename) so a
        // crash mid-write can never leave a truncated `auth_cookies.json`, which
        // would otherwise hard-fail resolve/download on the next launch.
        let _guard = self
            .write_lock
            .lock()
            .map_err(|_| AppError::Message("auth store lock poisoned".into()))?;
        if let Some(parent) = self.file_path.parent() {
            fs::create_dir_all(parent)?;
        }
        let tmp = self.temp_path()?;
        let write = (|| -> AppResult<()> {
            let mut opts = fs::OpenOptions::new();
            // create_new, not create+truncate: a file already at the staging
            // name — a stale temp of ours or a symlink someone planted — is
            // an error, never adopted and never followed. A fixed name let a
            // planted symlink route the cookie jar into another file.
            opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            let mut file = opts.open(&tmp)?;
            // Tightened before the first byte (B11): a crash mid-write then
            // strands a sibling that is empty or already owner-only, never
            // one holding the session cookies under the inherited
            // profile-directory ACL (Windows). Propagated, not warned: a
            // store that cannot be made private should not be published.
            restrict_private_file_perms(&tmp)?;
            file.write_all(value.as_bytes())?;
            file.sync_all()?;
            fs::rename(&tmp, &self.file_path)?;
            Ok(())
        })();
        if let Err(e) = write {
            let _ = fs::remove_file(&tmp);
            return Err(e);
        }
        // This write's staging file was renamed into place; under the lock
        // every staging sibling still on disk is a leftover of an
        // interrupted write.
        self.remove_stranded();
        // Persist the rename itself: without the directory flush a power loss
        // can undo the publish and leave neither the previous jar nor the new
        // one on disk.
        sync_parent_dir(&self.file_path);
        Ok(())
    }

    fn delete(&self) -> AppResult<()> {
        let _guard = self
            .write_lock
            .lock()
            .map_err(|_| AppError::Message("auth store lock poisoned".into()))?;
        if self.file_path.exists() {
            fs::remove_file(&self.file_path)?;
        }
        self.remove_stranded();
        Ok(())
    }
}

#[cfg(test)]
#[derive(Default)]
pub struct MemoryStore {
    inner: Mutex<Option<String>>,
}

#[cfg(test)]
impl MemoryStore {
    pub fn new() -> Self {
        Self::default()
    }
}

#[cfg(test)]
impl AuthStore for MemoryStore {
    fn get(&self) -> AppResult<Option<String>> {
        Ok(self.inner.lock().unwrap().clone())
    }

    fn set(&self, value: &str) -> AppResult<()> {
        *self.inner.lock().unwrap() = Some(value.to_string());
        Ok(())
    }

    fn delete(&self) -> AppResult<()> {
        *self.inner.lock().unwrap() = None;
        Ok(())
    }
}

pub struct AuthManager<S: AuthStore = FileStore> {
    store: S,
    cache_dir: PathBuf,
    revision: AtomicU64,
    state_lock: Mutex<()>,
}

impl AuthManager<FileStore> {
    pub fn new(cache_dir: PathBuf) -> Self {
        let store = FileStore::new(&cache_dir);
        Self {
            store,
            cache_dir,
            revision: AtomicU64::new(0),
            state_lock: Mutex::new(()),
        }
    }
}

impl<S: AuthStore> AuthManager<S> {
    #[cfg(test)]
    pub fn with_store(store: S, cache_dir: PathBuf) -> Self {
        Self {
            store,
            cache_dir,
            revision: AtomicU64::new(0),
            state_lock: Mutex::new(()),
        }
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, ()> {
        self.state_lock.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn expired_marker_path(&self) -> PathBuf {
        self.cache_dir.join(EXPIRED_MARKER_FILENAME)
    }

    /// Unique sibling for the marker write. Creating it with `create_new` and
    /// renaming it over the fixed marker name means a pre-planted symlink at
    /// either name is replaced, never followed.
    fn expired_marker_temp_path(&self) -> PathBuf {
        let mut name = std::ffi::OsString::from(EXPIRED_MARKER_FILENAME);
        name.push(format!(".{}.tmp", staging_suffix()));
        self.cache_dir.join(name)
    }

    fn clear_expired_marker(&self) -> AppResult<()> {
        match fs::remove_file(self.expired_marker_path()) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e.into()),
        }
    }

    fn clear_expired_marker_best_effort(&self) {
        if let Err(e) = self.clear_expired_marker() {
            tracing::warn!(target: "core", "auth: 清理过期标记失败: {e}");
        }
    }

    fn marker_matches(&self, cookies: &[Cookie]) -> bool {
        fs::read_to_string(self.expired_marker_path())
            .map(|content| content.trim() == cookies_fingerprint(cookies))
            .unwrap_or(false)
    }

    /// Monotonic session revision; callers capture it before a network read
    /// and pass it to [`Self::mark_possibly_expired`] so a stale -101 cannot
    /// overwrite a newer login/logout.
    pub fn session_revision(&self) -> u64 {
        self.revision.load(Ordering::SeqCst)
    }

    /// Persist a server-side -101 rejection for the session revision the
    /// request started under. Returns false when the session changed in the
    /// meantime or there is no stored session to mark.
    pub fn mark_possibly_expired(&self, expected_revision: u64) -> bool {
        let _guard = self.lock_state();
        if self.revision.load(Ordering::SeqCst) != expected_revision {
            return false;
        }
        let cookies = match self.load_cookies() {
            Ok(Some(cookies))
                if !cookies.is_empty()
                    && evaluate_auth_status(Some(&cookies)) != AuthStatus::LoggedOut =>
            {
                cookies
            }
            _ => return false,
        };
        let fingerprint = cookies_fingerprint(&cookies);
        let path = self.expired_marker_path();
        if fs::read_to_string(&path)
            .map(|content| content.trim() == fingerprint)
            .unwrap_or(false)
        {
            return true;
        }
        if fs::create_dir_all(&self.cache_dir).is_err() {
            return false;
        }
        let tmp = self.expired_marker_temp_path();
        let write = (|| -> std::io::Result<()> {
            let mut opts = fs::OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            let mut file = opts.open(&tmp)?;
            restrict_private_file_perms(&tmp)?;
            file.write_all(fingerprint.as_bytes())?;
            file.sync_all()?;
            fs::rename(&tmp, &path)?;
            sync_parent_dir(&path);
            Ok(())
        })();
        if write.is_err() {
            let _ = fs::remove_file(&tmp);
            return false;
        }
        true
    }

    pub fn import_cookies_text(&self, text: &str) -> AppResult<AuthStatus> {
        let cookies = cookies::parse_netscape_cookies(text)?;
        self.save_cookies(&cookies)
    }

    pub fn import_cookies_file(&self, path: &Path) -> AppResult<AuthStatus> {
        let text = fs::read_to_string(path)?;
        self.import_cookies_text(&text)
    }

    pub fn auth_status(&self) -> AuthStatus {
        let _guard = self.lock_state();
        match self.load_cookies() {
            Ok(Some(cookies)) if !cookies.is_empty() => {
                if self.marker_matches(&cookies) {
                    AuthStatus::PossiblyExpired
                } else {
                    evaluate_auth_status(Some(&cookies))
                }
            }
            Ok(_) => AuthStatus::LoggedOut,
            Err(_) => AuthStatus::LoggedOut,
        }
    }

    /// A consistent snapshot for callers that build outbound requests: cookies
    /// only when the session is confirmed logged in and not marked expired.
    pub fn usable_cookies(&self) -> AppResult<Option<Vec<Cookie>>> {
        let _guard = self.lock_state();
        let cookies = self.load_cookies()?;
        match cookies {
            Some(cookies)
                if !cookies.is_empty()
                    && !self.marker_matches(&cookies)
                    && evaluate_auth_status(Some(&cookies)) == AuthStatus::LoggedIn =>
            {
                Ok(Some(cookies))
            }
            _ => Ok(None),
        }
    }

    pub fn clear_auth(&self) -> AppResult<()> {
        let _guard = self.lock_state();
        self.store.delete()?;
        // The store (in `delete`) and the jar both stage a sibling and rename
        // it into place: a kill in between strands a file with SESSDATA
        // inside, and logout must not leave it behind. Serialized with the
        // writers so a concurrent materialize is not half deleted.
        cookies::remove_jar_and_stranded(&self.cookies_file_path())?;
        self.clear_expired_marker_best_effort();
        self.revision.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    pub fn materialize_cookies_file(&self) -> AppResult<Option<PathBuf>> {
        let _guard = self.lock_state();
        self.materialize_cookies_locked()
    }

    /// Materialize the jar and derive the Bilibili request Cookie header from
    /// the same store read under one state lock, so a concurrent logout or
    /// login cannot pair a stale header with the jar the request will read.
    pub fn materialize_cookies_with_header(&self) -> AppResult<(Option<PathBuf>, Option<String>)> {
        let _guard = self.lock_state();
        let (jar, cookies) = self.materialize_cookies_state_locked()?;
        let header = cookies
            .as_deref()
            .map(cookies::cookie_header_for_bilibili)
            .filter(|header| !header.is_empty());
        Ok((jar, header))
    }

    fn materialize_cookies_locked(&self) -> AppResult<Option<PathBuf>> {
        Ok(self.materialize_cookies_state_locked()?.0)
    }

    /// Read the store once under `state_lock`, publish the jar when the
    /// session is logged in, and return the same cookies the jar was written
    /// from so jar and request header cannot straddle revisions.
    fn materialize_cookies_state_locked(
        &self,
    ) -> AppResult<(Option<PathBuf>, Option<Vec<Cookie>>)> {
        let cookies = self.load_cookies()?;
        match cookies {
            Some(cookies)
                if evaluate_auth_status(Some(&cookies)) == AuthStatus::LoggedIn
                    && !self.marker_matches(&cookies) =>
            {
                fs::create_dir_all(&self.cache_dir)?;
                let path = self.cookies_file_path();
                cookies::write_netscape_file(&path, &cookies)?;
                // A fixup for a jar left by an earlier version: a fresh file
                // already arrives at 0600 from its creation mode, but create
                // on an existing path keeps whatever mode was there.
                if let Err(e) = restrict_private_file_perms(&path) {
                    warn_unrestricted(&path, &e);
                }
                Ok((Some(path), Some(cookies)))
            }
            _ => {
                self.remove_materialized_cookies_locked()?;
                Ok((None, None))
            }
        }
    }

    /// Keep resolve/download cookie usage aligned: non-LoggedIn must not leave
    /// a stale Netscape file for yt-dlp to pick up — nor a stranded staging
    /// sibling holding SESSDATA. Serialized with the writers, same as logout.
    fn remove_materialized_cookies_locked(&self) -> AppResult<Option<PathBuf>> {
        cookies::remove_jar_and_stranded(&self.cookies_file_path())?;
        Ok(None)
    }

    pub fn save_cookies_from_webview(&self, cookies: Vec<Cookie>) -> AppResult<AuthStatus> {
        self.save_cookies(&cookies)
    }

    fn save_cookies(&self, cookies: &[Cookie]) -> AppResult<AuthStatus> {
        let cookies = cookies::normalize_bilibili_cookies(cookies);
        if !cookies::has_bilibili_sessdata(&cookies) {
            return Err(AppError::Message(
                "未找到有效的 B 站 SESSDATA，请确认已在登录窗口完成登录".into(),
            ));
        }

        let json = serde_json::to_string(&cookies).map_err(|e| AppError::Message(e.to_string()))?;
        let _guard = self.lock_state();
        self.store.set(&json)?;
        self.clear_expired_marker_best_effort();
        self.revision.fetch_add(1, Ordering::SeqCst);
        Ok(evaluate_auth_status(Some(&cookies)))
    }

    fn load_cookies(&self) -> AppResult<Option<Vec<Cookie>>> {
        let Some(json) = self.store.get()? else {
            return Ok(None);
        };
        match serde_json::from_str::<Vec<Cookie>>(&json) {
            Ok(cookies) => Ok(Some(cookies::normalize_bilibili_cookies(&cookies))),
            Err(e) => {
                // A torn/corrupted file must not hard-fail resolve or download:
                // degrade to "logged out" so the user can simply re-login instead
                // of hitting an error on every resolve attempt.
                tracing::warn!(target: "core", "auth: cookies 文件解析失败，按未登录处理: {e}");
                Ok(None)
            }
        }
    }

    fn cookies_file_path(&self) -> PathBuf {
        self.cache_dir.join(COOKIES_FILENAME)
    }
}

pub fn evaluate_auth_status(cookies: Option<&[Cookie]>) -> AuthStatus {
    let Some(cookies) = cookies else {
        return AuthStatus::LoggedOut;
    };
    if cookies.is_empty() {
        return AuthStatus::LoggedOut;
    }

    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);

    match cookies
        .iter()
        .find(|c| c.name == "SESSDATA" && !c.value.is_empty())
    {
        None => AuthStatus::PossiblyExpired,
        Some(cookie) if cookie.expiration != 0 && cookie.expiration < now => {
            AuthStatus::PossiblyExpired
        }
        Some(_) => AuthStatus::LoggedIn,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"# Netscape HTTP Cookie File
.bilibili.com	TRUE	/	FALSE	0	SESSDATA	abc123
.bilibili.com	TRUE	/	FALSE	0	bili_jct	tok
"#;

    fn test_manager() -> AuthManager<MemoryStore> {
        let dir = tempfile::tempdir().unwrap();
        AuthManager::with_store(MemoryStore::new(), dir.keep())
    }

    #[test]
    fn import_cookies_text_with_sessdata() {
        let mgr = test_manager();
        let status = mgr.import_cookies_text(SAMPLE).unwrap();
        assert_eq!(status, AuthStatus::LoggedIn);
        assert_eq!(mgr.auth_status(), AuthStatus::LoggedIn);
    }

    #[test]
    fn import_cookies_file_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cookies.txt");
        fs::write(&path, SAMPLE).unwrap();
        let mgr = AuthManager::with_store(MemoryStore::new(), dir.path().to_path_buf());
        let status = mgr.import_cookies_file(&path).unwrap();
        assert_eq!(status, AuthStatus::LoggedIn);
    }

    /// A staging name a killed writer could have left behind.
    fn stranded_staging_path(jar: &std::path::Path) -> std::path::PathBuf {
        let mut name = cookies::staging_prefix(jar);
        name.push("999");
        name.push(".tmp");
        jar.with_file_name(name)
    }

    #[test]
    fn clear_auth_removes_a_stranded_staging_file() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = AuthManager::with_store(MemoryStore::new(), dir.path().to_path_buf());
        mgr.import_cookies_text(SAMPLE).unwrap();
        let jar = dir.path().join("cookies.txt");
        let tmp = stranded_staging_path(&jar);
        fs::write(&tmp, SAMPLE).unwrap();

        mgr.clear_auth().unwrap();

        assert!(!jar.exists());
        assert!(
            !tmp.exists(),
            "a staging file stranded by a kill must not survive logout: it holds SESSDATA"
        );
    }

    #[test]
    fn logged_out_materialize_removes_a_stranded_staging_file() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = AuthManager::with_store(MemoryStore::new(), dir.path().to_path_buf());
        let jar = dir.path().join("cookies.txt");
        let tmp = stranded_staging_path(&jar);
        fs::write(&tmp, SAMPLE).unwrap();

        assert!(mgr.materialize_cookies_file().unwrap().is_none());
        assert!(
            !tmp.exists(),
            "logged-out materialize must clean the stranded staging file too"
        );
    }

    /// The sibling `FileStore::set` stages: the cookie file's name with the
    /// per-attempt suffix, left behind by a kill before the rename.
    #[cfg(unix)]
    fn stranded_auth_temp_path(dir: &Path) -> PathBuf {
        let mut name = std::ffi::OsString::from(AUTH_JSON_FILENAME);
        name.push(".");
        name.push(staging_suffix());
        name.push(".tmp");
        dir.join(name)
    }

    /// A login publishes a new session, which retires the stranded staging
    /// file of an earlier interrupted write: it holds the full cookie JSON.
    #[cfg(unix)]
    #[test]
    fn import_removes_a_stranded_auth_store_temp_file() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = AuthManager::new(dir.path().to_path_buf());
        let stranded = stranded_auth_temp_path(dir.path());
        fs::write(&stranded, r#"[{"name":"SESSDATA","value":"abc123"}]"#).unwrap();

        assert_eq!(
            mgr.import_cookies_text(SAMPLE).unwrap(),
            AuthStatus::LoggedIn
        );

        assert!(dir.path().join(AUTH_JSON_FILENAME).is_file());
        assert!(
            !stranded.exists(),
            "a temp stranded by a kill holds the session cookies and must not outlive the next login"
        );
    }

    #[cfg(unix)]
    #[test]
    fn clear_auth_removes_a_stranded_auth_store_temp_file() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = AuthManager::new(dir.path().to_path_buf());
        mgr.import_cookies_text(SAMPLE).unwrap();
        let stranded = stranded_auth_temp_path(dir.path());
        fs::write(&stranded, r#"[{"name":"SESSDATA","value":"abc123"}]"#).unwrap();
        // Shares the prefix but is not a staging name: logout never touches it.
        let keeper = dir.path().join("auth_cookies.json.bak");
        fs::write(&keeper, "user note").unwrap();

        mgr.clear_auth().unwrap();

        assert!(!dir.path().join(AUTH_JSON_FILENAME).exists());
        assert!(
            !stranded.exists(),
            "a temp stranded by a kill holds the session cookies and must not survive logout"
        );
        assert!(
            keeper.exists(),
            "only the store's own staging names are removed"
        );
    }

    #[test]
    fn import_rejects_missing_sessdata() {
        let mgr = test_manager();
        let err = mgr
            .import_cookies_text("# Netscape\n.example.com\tTRUE\t/\tFALSE\t0\tfoo\tbar\n")
            .unwrap_err();
        assert!(err.to_string().contains("SESSDATA"));
    }

    #[test]
    fn auth_status_logged_out_when_empty() {
        let mgr = test_manager();
        assert_eq!(mgr.auth_status(), AuthStatus::LoggedOut);
        assert!(!mgr.mark_possibly_expired(mgr.session_revision()));
    }

    #[test]
    fn mark_possibly_expired_persists_until_login_or_logout() {
        let mgr = test_manager();
        mgr.import_cookies_text(SAMPLE).unwrap();
        let revision = mgr.session_revision();
        assert_eq!(mgr.auth_status(), AuthStatus::LoggedIn);
        assert!(mgr.usable_cookies().unwrap().is_some());
        assert!(mgr.mark_possibly_expired(revision));
        assert_eq!(mgr.auth_status(), AuthStatus::PossiblyExpired);
        assert!(mgr.usable_cookies().unwrap().is_none());
        assert!(
            mgr.materialize_cookies_file().unwrap().is_none(),
            "a possibly_expired session must not materialize cookies.txt"
        );

        mgr.import_cookies_text(SAMPLE).unwrap();
        assert_eq!(mgr.auth_status(), AuthStatus::LoggedIn);
        assert!(mgr.usable_cookies().unwrap().is_some());
        assert!(mgr.materialize_cookies_file().unwrap().is_some());

        let revision = mgr.session_revision();
        assert!(mgr.mark_possibly_expired(revision));
        mgr.clear_auth().unwrap();
        assert_eq!(mgr.auth_status(), AuthStatus::LoggedOut);

        mgr.import_cookies_text(SAMPLE).unwrap();
        let stale = mgr.session_revision();
        mgr.import_cookies_text(SAMPLE).unwrap();
        assert!(!mgr.mark_possibly_expired(stale));
        assert_eq!(mgr.auth_status(), AuthStatus::LoggedIn);
    }

    #[test]
    fn possibly_expired_marker_survives_restart_until_relogin() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = AuthManager::new(dir.path().to_path_buf());
        mgr.import_cookies_text(SAMPLE).unwrap();
        assert!(mgr.mark_possibly_expired(mgr.session_revision()));
        assert_eq!(mgr.auth_status(), AuthStatus::PossiblyExpired);
        drop(mgr);

        let mgr = AuthManager::new(dir.path().to_path_buf());
        assert_eq!(mgr.auth_status(), AuthStatus::PossiblyExpired);
        mgr.import_cookies_text(SAMPLE).unwrap();
        assert_eq!(mgr.auth_status(), AuthStatus::LoggedIn);
    }

    #[test]
    fn stale_or_unremovable_marker_does_not_block_new_session() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = AuthManager::new(dir.path().to_path_buf());
        mgr.import_cookies_text(SAMPLE).unwrap();
        fs::write(
            dir.path().join(EXPIRED_MARKER_FILENAME),
            "stale-fingerprint",
        )
        .unwrap();
        assert_eq!(mgr.auth_status(), AuthStatus::LoggedIn);
        assert!(mgr.usable_cookies().unwrap().is_some());
        assert!(mgr.materialize_cookies_file().unwrap().is_some());

        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join(EXPIRED_MARKER_FILENAME);
        fs::create_dir_all(&marker).unwrap();
        let mgr = AuthManager::new(dir.path().to_path_buf());
        assert_eq!(
            mgr.import_cookies_text(SAMPLE).unwrap(),
            AuthStatus::LoggedIn
        );
        assert_eq!(mgr.auth_status(), AuthStatus::LoggedIn);
        assert!(mgr.usable_cookies().unwrap().is_some());
        assert!(mgr.materialize_cookies_file().unwrap().is_some());
        mgr.clear_auth().unwrap();
        assert_eq!(mgr.auth_status(), AuthStatus::LoggedOut);
        assert!(marker.is_dir(), "unremovable marker stays harmless");
    }

    #[test]
    fn clear_auth_removes_stored_cookies() {
        let mgr = test_manager();
        mgr.import_cookies_text(SAMPLE).unwrap();
        mgr.clear_auth().unwrap();
        assert_eq!(mgr.auth_status(), AuthStatus::LoggedOut);
    }

    #[test]
    fn materialize_writes_netscape_file() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = AuthManager::with_store(MemoryStore::new(), dir.path().to_path_buf());
        mgr.import_cookies_text(SAMPLE).unwrap();
        let path = mgr.materialize_cookies_file().unwrap().unwrap();
        assert!(path.exists());
        let text = fs::read_to_string(path).unwrap();
        assert!(text.contains("SESSDATA"));
    }

    #[test]
    fn materialize_returns_none_when_logged_out() {
        let mgr = test_manager();
        assert!(mgr.materialize_cookies_file().unwrap().is_none());
    }

    #[test]
    fn materialize_removes_stale_netscape_when_not_logged_in() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = AuthManager::with_store(MemoryStore::new(), dir.path().to_path_buf());
        mgr.import_cookies_text(SAMPLE).unwrap();
        let path = mgr.materialize_cookies_file().unwrap().unwrap();
        assert!(path.exists());
        mgr.clear_auth().unwrap();
        // Simulate leftover file after status flip without clear (e.g. expired).
        fs::write(&path, "stale").unwrap();
        assert!(mgr.materialize_cookies_file().unwrap().is_none());
        assert!(!path.exists());
    }

    /// RR-3/DR-4: the with-header materialization must take the state lock
    /// before its single read/write helper, or clear_auth could delete the jar
    /// between the read and the write.
    #[test]
    fn materialize_with_header_holds_the_state_lock_across_the_read_and_write() {
        let src = include_str!("auth.rs").replace("\r\n", "\n");
        let body = src
            .split("pub fn materialize_cookies_with_header(")
            .nth(1)
            .expect("materialize_cookies_with_header present")
            .split("\n    }\n")
            .next()
            .expect("materialize_cookies_with_header body");
        let lock_pos = body
            .find("let _guard = self.lock_state();")
            .expect("the state lock must be taken");
        let helper_pos = body
            .find("self.materialize_cookies_state_locked()")
            .expect("the single read/write helper must run under the lock");
        assert!(lock_pos < helper_pos);
        assert_eq!(
            body.matches("materialize_cookies_state_locked()").count(),
            1,
            "one helper call = one store read for both jar and header"
        );
        assert_eq!(
            body.matches("load_cookies()").count(),
            0,
            "the header must reuse the helper's cookies, not reload the store"
        );
    }

    /// The jar and the request Cookie header come from one store read under
    /// the state lock: logout deletes the jar and returns no header, the
    /// possibly-expired marker suppresses both, and a later login's cookies
    /// (not any earlier snapshot) own both.
    #[test]
    fn materialize_with_header_uses_the_authoritative_session_only() {
        struct CountingStore {
            inner: Mutex<Option<String>>,
            gets: std::sync::Arc<std::sync::atomic::AtomicUsize>,
        }
        impl AuthStore for CountingStore {
            fn get(&self) -> AppResult<Option<String>> {
                self.gets.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok(self.inner.lock().unwrap().clone())
            }
            fn set(&self, value: &str) -> AppResult<()> {
                *self.inner.lock().unwrap() = Some(value.to_string());
                Ok(())
            }
            fn delete(&self) -> AppResult<()> {
                *self.inner.lock().unwrap() = None;
                Ok(())
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let gets = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mgr = AuthManager::with_store(
            CountingStore {
                inner: Mutex::new(None),
                gets: std::sync::Arc::clone(&gets),
            },
            dir.path().to_path_buf(),
        );
        mgr.import_cookies_text(SAMPLE).unwrap();
        let jar = dir.path().join("cookies.txt");
        gets.store(0, std::sync::atomic::Ordering::SeqCst);
        let (path, header) = mgr.materialize_cookies_with_header().unwrap();
        assert_eq!(
            gets.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "jar and header must come from one store read"
        );
        assert_eq!(path.as_deref(), Some(jar.as_path()));
        assert!(header.as_deref().is_some_and(|h| h.contains("abc123")));
        assert!(jar.is_file());

        // The possibly-expired marker suppresses both outputs and removes the
        // jar, matching what a fresh page load would do.
        let revision = mgr.session_revision();
        assert!(mgr.mark_possibly_expired(revision));
        assert_eq!(mgr.materialize_cookies_with_header().unwrap(), (None, None));
        assert!(
            !jar.exists(),
            "a possibly-expired session must drop its jar"
        );

        // Logout: even a leftover jar file is removed and no header is handed
        // out for the cleared session.
        mgr.clear_auth().unwrap();
        fs::write(&jar, "stale").unwrap();
        assert_eq!(mgr.materialize_cookies_with_header().unwrap(), (None, None));
        assert!(!jar.exists(), "a logged-out session must not keep a jar");

        // A fresh login after logout: the new cookies own both the jar and the
        // header; the earlier session's values cannot resurface.
        let newer = SAMPLE.replace("abc123", "newer456");
        mgr.import_cookies_text(&newer).unwrap();
        let (path, header) = mgr.materialize_cookies_with_header().unwrap();
        let path = path.expect("the current session materializes");
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("newer456"), "jar must hold the new login");
        assert!(!text.contains("abc123"), "old cookies must not win");
        let header = header.expect("logged-in session yields a header");
        assert!(header.contains("newer456"));
        assert!(!header.contains("abc123"));
    }

    /// The marker write must not follow a symlink planted at its fixed name:
    /// create_new on a unique sibling plus rename replaces the link instead of
    /// truncating its target.
    #[cfg(unix)]
    #[test]
    fn expired_marker_write_does_not_follow_a_planted_symlink() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let victim = dir.path().join("victim.txt");
        fs::write(&victim, b"victim content").unwrap();
        let mgr = AuthManager::new(dir.path().to_path_buf());
        mgr.import_cookies_text(SAMPLE).unwrap();
        let revision = mgr.session_revision();
        let marker = dir.path().join(EXPIRED_MARKER_FILENAME);
        std::os::unix::fs::symlink(&victim, &marker).unwrap();

        assert!(mgr.mark_possibly_expired(revision));
        assert_eq!(
            fs::read(&victim).unwrap(),
            b"victim content",
            "the planted link's target must never be written"
        );
        let meta = fs::symlink_metadata(&marker).unwrap();
        assert!(
            meta.file_type().is_file(),
            "the marker path must become a regular file, replacing the link"
        );
        assert_eq!(meta.permissions().mode() & 0o777, 0o600);
        assert_eq!(mgr.auth_status(), AuthStatus::PossiblyExpired);
    }

    #[test]
    fn materialize_removes_netscape_when_possibly_expired() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = AuthManager::with_store(MemoryStore::new(), dir.path().to_path_buf());
        mgr.import_cookies_text(SAMPLE).unwrap();
        let path = mgr.materialize_cookies_file().unwrap().unwrap();
        // Overwrite store with expired SESSDATA (expiration = 1).
        mgr.store
            .set(
                r#"[{"domain":".bilibili.com","include_subdomains":true,"path":"/","secure":true,"expiration":1,"name":"SESSDATA","value":"old"}]"#,
            )
            .unwrap();
        assert_eq!(mgr.auth_status(), AuthStatus::PossiblyExpired);
        assert!(mgr.materialize_cookies_file().unwrap().is_none());
        assert!(!path.exists());
    }

    #[test]
    fn save_cookies_from_webview() {
        let mgr = test_manager();
        let status = mgr
            .save_cookies_from_webview(vec![Cookie {
                domain: ".bilibili.com".into(),
                include_subdomains: true,
                path: "/".into(),
                secure: true,
                expiration: 0,
                name: "SESSDATA".into(),
                value: "token".into(),
            }])
            .unwrap();
        assert_eq!(status, AuthStatus::LoggedIn);
    }

    #[test]
    fn possibly_expired_when_sessdata_missing() {
        let cookies = vec![Cookie {
            domain: ".bilibili.com".into(),
            include_subdomains: true,
            path: "/".into(),
            secure: false,
            expiration: 0,
            name: "bili_jct".into(),
            value: "x".into(),
        }];
        assert_eq!(
            evaluate_auth_status(Some(&cookies)),
            AuthStatus::PossiblyExpired
        );
    }

    #[test]
    fn possibly_expired_when_sessdata_past_expiration() {
        let cookies = vec![Cookie {
            domain: ".bilibili.com".into(),
            include_subdomains: true,
            path: "/".into(),
            secure: true,
            expiration: 1,
            name: "SESSDATA".into(),
            value: "old".into(),
        }];
        assert_eq!(
            evaluate_auth_status(Some(&cookies)),
            AuthStatus::PossiblyExpired
        );
    }

    #[test]
    fn file_store_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let store = FileStore::new(dir.path());
        let payload = r#"[{"domain":".bilibili.com","include_subdomains":true,"path":"/","secure":true,"expiration":0,"name":"SESSDATA","value":"abc"}]"#;
        store.set(payload).unwrap();

        let path = dir.path().join("auth_cookies.json");
        assert!(path.is_file(), "FileStore must persist auth_cookies.json");
        let on_disk = std::fs::read_to_string(&path).unwrap();
        assert!(on_disk.contains("SESSDATA"));

        let got = store.get().unwrap().unwrap();
        assert!(got.contains("SESSDATA"));

        store.delete().unwrap();
        assert!(!path.exists());
        assert!(store.get().unwrap().is_none());
    }

    /// A fixed temp name let anything planted at `auth_cookies.json.tmp` be
    /// followed and truncated on open, writing the session cookies into an
    /// attacker-chosen file. The write must only touch a file it created.
    #[cfg(unix)]
    #[test]
    fn file_store_does_not_write_through_a_planted_temp_symlink() {
        let dir = tempfile::tempdir().unwrap();
        let victim = dir.path().join("victim.txt");
        std::fs::write(&victim, b"victim content").unwrap();
        std::os::unix::fs::symlink(&victim, dir.path().join("auth_cookies.json.tmp")).unwrap();

        let store = FileStore::new(dir.path());
        store.set("cookie-jar").unwrap();

        assert_eq!(std::fs::read(&victim).unwrap(), b"victim content");
        assert_eq!(store.get().unwrap().as_deref(), Some("cookie-jar"));
    }

    /// The rename that publishes the cookie file must be made durable: a
    /// power loss after it can otherwise revert the directory entry and leave
    /// neither the old jar nor the new one on disk.
    #[cfg(unix)]
    #[test]
    fn file_store_flushes_the_directory_after_publish() {
        let dir = tempfile::tempdir().unwrap();
        let store = FileStore::new(dir.path());
        store.set("cookie-jar").unwrap();
        assert!(crate::fsutil::sync_probe::synced(dir.path()));
    }

    #[test]
    fn corrupt_file_is_treated_as_logged_out() {
        let dir = tempfile::tempdir().unwrap();
        let store = FileStore::new(dir.path());
        store.set("not json").unwrap();
        let mgr = AuthManager::with_store(store, dir.path().to_path_buf());
        assert_eq!(mgr.load_cookies().unwrap(), None);
    }
}
