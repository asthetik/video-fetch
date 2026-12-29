/// Exposed for the degraded-install probe binary
/// (`src/bin/degraded-install-probe.rs`) that a unit test runs in a
/// subprocess; hidden from docs — not part of the library's real API.
#[doc(hidden)]
pub mod activity_log;
mod auth;
mod bilibili_favorites;
mod bilibili_view;
#[cfg(test)]
mod build_pins;
mod commands;
mod cookies;
mod danmaku;
mod db;
mod download;
mod error;
mod fsutil;
mod models;
mod naming;
mod offline_package;
mod platform;
mod playurl;
mod resolve_cache;
mod settings;
mod sidecar;
mod space;
#[cfg(test)]
pub(crate) mod test_tracing;
mod updater;
mod wbi;
mod youtube_list;
mod ytdlp;

use commands::{
    backfill_offline_package, bilibili_enqueue_batch, bilibili_favorite_videos,
    bilibili_favorites_folders, bilibili_watchlater, build_app_state, cancel_all_jobs, cancel_job,
    check_download_conflict, check_update, clear_auth, clear_finished_jobs, clear_logs, delete_job,
    detect_url, discard_update, enqueue_download, get_auth_status, get_cookie_notice,
    get_db_notice, get_engine_versions, get_save_dir_notice, get_settings, get_update_status,
    import_cookies_path, install_update, list_jobs, list_log_files, log_ui_events, next_resolve_id,
    open_path, pause_all_jobs, pause_job, pick_cookies_file, pick_save_dir, preview_name,
    read_log_tail, resolve_url, restore_deleted_job, resume_all_jobs, resume_job, retry_job,
    save_settings, set_window_theme, space_info, space_list_videos, start_bilibili_login,
    start_update_download, youtube_enqueue_batch, youtube_list_playlists, youtube_list_videos,
};
use tauri::Manager;

/// Test-only surface for the integration suite under `tests/`. The modules
/// themselves stay private; this list is the deliberate, minimal set of pub
/// items the harness drives. Grow it only when a test needs more.
#[cfg(feature = "test-utils")]
pub mod testing {
    pub use crate::db::Db;
    pub use crate::download::{
        DownloadManager, DownloadProgressEvent, EnqueueKind, ProgressEmitter,
        cleanup_orphan_work_dirs, work_dir_keep_ids,
    };
    pub use crate::error::{AppError, AppResult};
    pub use crate::fsutil::delivery_hooks::{ForceCopyGuard, force_copy_delivery};
    pub use crate::fsutil::work_dir_for;
    pub use crate::models::{AppSettings, DownloadJob, JobStatus, PauseAllResult, ResumeAllResult};
    pub use crate::ytdlp::YtDlpConfig;
}

/// HTTP client for tests that call loopback stand-in servers. Automatic
/// proxy detection would send those requests to the machine's proxy instead
/// of the stand-in, so the tests would fail only where a proxy is configured.
#[cfg(test)]
pub(crate) fn test_http_client() -> reqwest::Client {
    // Spelled `ClientBuilder::new`: the source guard in
    // commands::tests::resolve_reuses_the_shared_http_client counts
    // `Client::builder()` and expects only build_app_state's, and counts
    // this spelling as its single test-only exception.
    reqwest::ClientBuilder::new()
        .no_proxy()
        .build()
        .expect("the proxy-free test client builder")
}

// Log-shape invariant (product decision 2026-09-15): a healthy startup
// produces ZERO log lines. Routine lifecycle events (start/exit, engine
// versions, timing) carry no troubleshooting value in a single-user desktop
// app and were deliberately removed — do not add them back (a startup timing
// line crept back in via PR #133 and was dropped again in #138). The only
// allowed tracing sites on this path are the startup failure error line in setup
// below, the four anomaly-gated lines in build_app_state (orphans /
// interrupted rows left by a previous session, both `> 0` guarded, plus the
// cookie / save_dir fallback warns), and the three degradation warns in the
// sidecar resolution walk. `startup_silence_guard` fails if the call sites
// change without a deliberate decision — including bare `info!`-style macros
// that skip the `tracing::` prefix.
#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        // A second instance would fight over jobs.db and the log rotator;
        // focus the existing window instead.
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            if let Some(win) = app.get_webview_window("main") {
                let _ = win.set_focus();
            }
        }))
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_shell::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .setup(|app| {
            let state = build_app_state(app.handle()).inspect_err(|e| {
                tracing::error!(
                    target: "core",
                    "app: 启动失败: {}",
                    crate::activity_log::clean_log_message(&e.to_string())
                );
            })?;
            let updater = state.updater.clone();
            app.manage(state);
            updater.spawn_scheduler();

            // The main window starts hidden and the frontend reveals it once
            // the stored theme is applied (no cold-start titlebar flash). If
            // the frontend never gets that far, reveal it anyway so a broken
            // bundle cannot leave the app invisible.
            let handle = app.handle().clone();
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_secs(3));
                if let Some(window) = handle.get_webview_window("main")
                    // An erroring probe counts as not visible: this thread
                    // exists so the window cannot stay hidden, so it errs
                    // toward showing it.
                    && !window.is_visible().unwrap_or(false)
                {
                    let _ = window.show();
                }
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            detect_url,
            resolve_url,
            next_resolve_id,
            space_list_videos,
            youtube_list_videos,
            youtube_list_playlists,
            space_info,
            bilibili_favorites_folders,
            bilibili_favorite_videos,
            bilibili_watchlater,
            check_download_conflict,
            enqueue_download,
            bilibili_enqueue_batch,
            youtube_enqueue_batch,
            list_jobs,
            cancel_job,
            cancel_all_jobs,
            clear_finished_jobs,
            clear_logs,
            retry_job,
            pause_job,
            resume_job,
            pause_all_jobs,
            resume_all_jobs,
            delete_job,
            backfill_offline_package,
            restore_deleted_job,
            list_log_files,
            read_log_tail,
            log_ui_events,
            get_settings,
            get_save_dir_notice,
            get_cookie_notice,
            get_db_notice,
            get_engine_versions,
            save_settings,
            get_update_status,
            check_update,
            start_update_download,
            install_update,
            discard_update,
            get_auth_status,
            import_cookies_path,
            clear_auth,
            start_bilibili_login,
            preview_name,
            open_path,
            set_window_theme,
            pick_save_dir,
            pick_cookies_file,
        ])
        .build(tauri::generate_context!())
        .expect("error while building tauri application")
        .run(|app_handle, event| {
            if matches!(event, tauri::RunEvent::Exit)
                && let Some(state) = app_handle.try_state::<commands::AppState>()
            {
                // Quitting must not leave the download tree behind: the
                // drop-time kill only reaps the direct stage, so the
                // PyInstaller second stage (and ffmpeg) can keep writing. The
                // teardown also abandons the runners, or the permit that kill
                // frees starts one more download behind it.
                state.downloads.shutdown_for_exit();
                state.activity_log.flush();
            }
        });
}

/// Tripwire for the log-shape invariant on the healthy-startup path: a
/// healthy startup produces ZERO log lines (product decision 2026-09-15,
/// re-broken once by PR #133's startup timing line). A capture-based test
/// cannot pin this: `build_app_state` takes the Wry `AppHandle` that only the
/// real app constructs, so this asserts the tracing call sites in the guarded
/// function bodies instead. Sites are counted fully-qualified (`tracing::`)
/// and bare (level macros like `info!(`, which an import of the tracing
/// macros would enable — that import is banned in the guarded files so a
/// rename cannot smuggle an unqualified macro in either). New routine
/// lifecycle logging fails here deliberately — extend the allow-list only
/// for anomaly/error paths.
#[cfg(test)]
mod startup_silence_guard {
    /// Brace-counted body of the function declared at `signature` (a string
    /// that must appear exactly at a line start, leading `\n` included).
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

    /// Logging call sites in a guarded body: every `tracing::` use (macros
    /// and anything else on that path) plus bare level macros. The bare
    /// matcher skips a name preceded by `::` or an identifier character, so
    /// `tracing::info!` counts once (via `tracing::`) and `my_info!` is not
    /// a site at all.
    fn log_sites(body: &str) -> usize {
        let mut bare = 0usize;
        for name in ["info!", "warn!", "error!", "debug!", "trace!"] {
            for (idx, _) in body.match_indices(name) {
                let prev = body[..idx].chars().next_back();
                if !matches!(prev, Some(c) if c.is_alphanumeric() || c == '_' || c == ':') {
                    bare += 1;
                }
            }
        }
        body.matches("tracing::").count() + bare
    }

    /// Unqualified log macros can only appear in these files if the tracing
    /// macros were imported; ban that import so the bare-name counter cannot
    /// be sidestepped by a rename (import `tracing::info` as `xlog`, then
    /// call `xlog!(...)`). The needle is assembled from two literals so this
    /// source does not match itself.
    /// True when a `use` statement mentions the `tracing` crate as a path
    /// segment. Word-bounded, so `tracing_subscriber` does not match while
    /// the `::tracing` / `{tracing` spellings do (a leading `::` or brace
    /// around the path must not smuggle unqualified macros in).
    fn imports_tracing(source: &str) -> bool {
        fn ident_char(c: char) -> bool {
            c.is_ascii_alphanumeric() || c == '_'
        }
        source
            .split(';')
            .filter(|stmt| stmt.trim_start().starts_with("use "))
            .any(|stmt| {
                let mut rest = stmt;
                while let Some(at) = rest.find("tracing") {
                    let before_ok = rest[..at]
                        .chars()
                        .next_back()
                        .is_none_or(|c| !ident_char(c));
                    let after_ok = rest[at + "tracing".len()..]
                        .chars()
                        .next()
                        .is_none_or(|c| !ident_char(c));
                    if before_ok && after_ok {
                        return true;
                    }
                    rest = &rest[at + "tracing".len()..];
                }
                false
            })
    }

    fn assert_no_tracing_imports(file: &str, source: &str) {
        assert!(
            !imports_tracing(source),
            "{file} must call tracing fully qualified (product decision 2026-09-15): \
             an import of the tracing macros would let unqualified log calls reach the \
             startup path without a `tracing::` prefix. Extend this test deliberately \
             if such an import ever becomes necessary."
        );
    }

    #[test]
    fn tracing_import_ban_is_word_bounded() {
        // Every spelling that brings the `tracing` macros into scope must flag.
        for source in [
            "use tracing::info;",
            "use ::tracing::info as x;",
            "use {tracing::info as x};",
            "use tracing::{info, warn};",
        ] {
            assert!(imports_tracing(source), "must flag: {source}");
        }
        // Neighbours and non-imports must not.
        for source in [
            "use tracing_subscriber::fmt;",
            "use crate::tracing_support;",
            "let s = \"use tracing\";",
            "// use tracing would be banned",
        ] {
            assert!(!imports_tracing(source), "must not flag: {source}");
        }
    }

    #[test]
    fn healthy_startup_call_sites_stay_anomaly_only() {
        let lib = include_str!("lib.rs");
        let commands = include_str!("commands.rs");
        let download = include_str!("download.rs");
        let run_body = fn_body(lib, "\npub fn run()");
        let state_body = fn_body(commands, "\npub fn build_app_state");

        // run(): only the startup-failure error path may log.
        let run_sites = log_sites(run_body);
        assert_eq!(
            run_sites, 1,
            "healthy startup must produce zero log lines (product decision 2026-09-15; \
             a startup timing line already re-broke this via PR #133): `run` has \
             {run_sites} log call sites (fully-qualified or bare), only the 启动失败 \
             error path is allowed. Keep routine lifecycle logging (start/exit, engine \
             versions, timing) out; extend this test deliberately for new anomaly/error \
             paths."
        );
        assert!(run_body.contains("tracing::error!"));
        assert!(run_body.contains("app: 启动失败"));

        // B9 re-pin: the orphan sweep's info line moved off build_app_state
        // onto the background maintenance (off the startup path). It must
        // stay on spawn_startup_maintenance and anomaly-gated (> 0).
        let maintenance_body = fn_body(download, "\n    pub fn spawn_startup_maintenance");
        assert!(
            maintenance_body.contains("app: 清理孤儿工作目录"),
            "the orphan-cleanup info line must stay on spawn_startup_maintenance"
        );
        assert!(
            maintenance_body.contains("if removed > 0"),
            "the orphan-cleanup line must stay anomaly-gated (> 0)"
        );

        // build_app_state(): exactly the two anomaly-gated maintenance lines
        // plus the anomaly-gated save_dir fallback warn. The cookie
        // materialization failure warn moved into `startup_cookie_notice`
        // (pinned below) so the same path can record the UI notice.
        // B9 moved the orphan sweep off the startup path (disk-bound, before
        // the window): it now runs on a background thread from
        // DownloadManager::spawn_startup_maintenance, and its info line is
        // re-pinned there (see the download.rs assertion below).
        let state_sites = log_sites(state_body);
        assert_eq!(
            state_sites, 2,
            "healthy startup must produce zero log lines (product decision 2026-09-15): \
             `build_app_state` has {state_sites} log call sites (fully-qualified or \
             bare), only the anomaly-gated interrupted-rows line and the anomaly-gated \
             save_dir fallback warn are allowed; the orphan-cleanup info line moved to \
             DownloadManager::spawn_startup_maintenance and the cookie materialization \
             warn is pinned on `startup_cookie_notice`. Extend this test deliberately \
             for new anomaly/error paths."
        );
        assert!(state_body.contains("tracing::info!"));
        assert!(state_body.contains("tracing::warn!"));
        assert!(state_body.contains("app: 中断的下载已转为暂停"));
        assert!(state_body.contains("app: 保存目录不可用"));
        assert!(
            state_body.contains("if reconciled > 0"),
            "the interrupted-runs line must stay anomaly-gated (> 0)"
        );
        assert!(
            state_body.contains("if save_dir_plan.effective != Path::new(&settings.save_dir)"),
            "the save_dir warning must stay anomaly-gated (fallback active)"
        );
        // Last: no import may enable unqualified log macros in either file.
        assert_no_tracing_imports("lib.rs", lib);
        assert_no_tracing_imports("commands.rs", commands);

        // The cookie materialization failure must stay anomaly-gated in
        // `startup_cookie_notice`, and startup must feed its notice into
        // AppState (dropping the set or the wiring must fail here or in the
        // unit tests on the helper).
        let cookie_body = fn_body(commands, "\nfn startup_cookie_notice");
        assert!(
            cookie_body.contains("if let Err(e) = auth.materialize_cookies_file()"),
            "the cookie warning must stay anomaly-gated (materialize failure)"
        );
        assert!(
            cookie_body.contains("app: Cookie 文件准备失败"),
            "the cookie warn line must stay in startup_cookie_notice"
        );
        assert_eq!(
            cookie_body.matches("tracing::").count(),
            1,
            "the helper may carry exactly the one anomaly-gated warning; \
             routine logging inside it would slip past the state-body count"
        );
        assert!(
            state_body.contains("let cookie_notice = startup_cookie_notice(&auth)"),
            "startup must collect the cookie materialization notice into AppState"
        );
    }

    /// The sidecar resolution walk is the other code on the healthy-startup
    /// path: `build_app_state` calls `resolve_ytdlp_config` on every launch,
    /// which resolves all three engine sidecars through the candidates below
    /// (PR #133 reworked this walk and its probe). These are the exact functions
    /// reachable from `resolve_ytdlp_config` — do not blanket-add the rest of
    /// sidecar.rs if it grows non-startup helpers. A healthy startup finds
    /// its binaries without degrading and logs nothing here; `resolve_with`'s
    /// three allowed sites are the degradation paths only.
    #[test]
    fn sidecar_resolution_call_sites_stay_anomaly_only() {
        let sidecar = include_str!("sidecar.rs");

        // The resolution chain `resolve_ytdlp_config` drives, minus
        // `resolve_with` (asserted below with its own allow-list). A new
        // function joining this chain must be added here deliberately.
        let quiet_fns = [
            "\nfn sidecar_filename",
            "\npub(crate) fn sidecar_in_dir",
            "\nfn sidecar_next_to_current_exe",
            "\nfn bundled_sidecar_path",
            "\nfn dev_sidecar_path",
            "\nfn resolve_bundled",
            "\nfn path_from_env",
            "\nfn env_override",
            "\nfn path_from_which",
            "\nfn system_candidate",
            "\nfn probe(path:",
            "\nfn probe_outcome",
            "\nfn probe_command",
            "\nfn resolve_candidates",
            "\npub fn resolve_yt_dlp_path",
            "\npub fn resolve_ffmpeg_path",
            "\npub fn resolve_deno_path",
            "\npub fn resolve_ytdlp_config",
            "\nfn expected_digest",
            "\nfn digest_gate",
            "\nfn digest_file",
            "\nfn verdicts",
        ];
        for signature in quiet_fns {
            let body = fn_body(sidecar, signature);
            assert_eq!(
                log_sites(body),
                0,
                "healthy startup must produce zero log lines (product decision 2026-09-15): \
                 sidecar `{}` has log call sites (fully-qualified or bare) on the startup \
                 path. Keep routine logging out; extend this test deliberately for new \
                 anomaly/error paths.",
                signature.trim_start()
            );
        }

        // Completeness: every function defined in sidecar.rs (outside its
        // tests) must be classified — in the quiet list above or the
        // allow-listed `resolve_with`. A new helper joining the startup chain
        // must not slip in unclassified.
        let prod = sidecar.split("#[cfg(test)]").next().unwrap_or(sidecar);
        let mut quiet_names: Vec<String> = quiet_fns
            .iter()
            .map(|sig| {
                let trimmed = sig.trim_start();
                let trimmed = trimmed
                    .strip_prefix("pub(crate) ")
                    .or_else(|| trimmed.strip_prefix("pub "))
                    .unwrap_or(trimmed);
                trimmed
                    .strip_prefix("fn ")
                    .and_then(|rest| rest.split('(').next())
                    .unwrap_or_default()
                    .to_string()
            })
            .collect();
        quiet_names.push("resolve_with".to_string());
        // The digest-verification pair: their logging is the pinned anomaly
        // path (ffmpeg mismatch warn, hash-timeout warn) — enumerated, not
        // silent.
        quiet_names.push("spawn_digest_verification".to_string());
        quiet_names.push("ensure_digest_ok".to_string());

        for line in prod.lines() {
            let trimmed = line.trim_start();
            let trimmed = trimmed
                .strip_prefix("pub(crate) ")
                .or_else(|| trimmed.strip_prefix("pub "))
                .or_else(|| trimmed.strip_prefix("async "))
                .unwrap_or(trimmed);
            let Some(rest) = trimmed.strip_prefix("fn ") else {
                continue;
            };
            let Some(name) = rest.split('(').next() else {
                continue;
            };
            let name = name.trim();
            if name.is_empty() {
                continue;
            }
            assert!(
                quiet_names.iter().any(|q| q == name),
                "sidecar fn `{name}` is neither in the quiet list nor the allow-listed \
                 resolve_with; classify it deliberately (quiet, or an enumerated \
                 allow-list with pinned messages)"
            );
        }

        // resolve_with(): exactly the three degradation warns, nothing else.
        let walk = fn_body(sidecar, "\nfn resolve_with");
        let walk_sites = log_sites(walk);
        assert_eq!(
            walk_sites, 3,
            "healthy startup must produce zero log lines (product decision 2026-09-15): \
             `resolve_with` has {walk_sites} log call sites (fully-qualified or bare), \
             only the three degradation warns (fallback origin / skipped candidate / no \
             usable binary) are allowed. Extend this test deliberately for new \
             anomaly/error paths."
        );
        assert_eq!(
            walk.matches("tracing::warn!").count(),
            3,
            "the three allowed `resolve_with` sites must stay fully-qualified warns"
        );
        assert!(walk.contains("改用{origin}的二进制"));
        assert!(walk.contains("无法运行（{origin}），跳过"));
        assert!(walk.contains("无可用二进制"));
        // The fallback warn must stay gated on losing the bundled binary:
        // a dev run without bundled sidecars has no degradation to report.
        assert!(
            walk.contains("if bundled_present && origin != ORIGIN_BUNDLED"),
            "the fallback warn must stay anomaly-gated (bundled binary lost)"
        );
        // Last: no import may enable unqualified log macros in this file.
        assert_no_tracing_imports("sidecar.rs", sidecar);
    }
}
