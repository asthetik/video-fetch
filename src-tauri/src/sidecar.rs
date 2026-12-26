use sha2::Sha256;
use std::path::PathBuf;
use std::process::Command as StdCommand;

use tauri::AppHandle;
use tauri_plugin_shell::ShellExt;

pub const YT_DLP_SIDECAR: &str = "binaries/yt-dlp";
pub const FFMPEG_SIDECAR: &str = "binaries/ffmpeg";
pub const DENO_SIDECAR: &str = "binaries/deno";

fn sidecar_filename(base_name: &str) -> String {
    if cfg!(windows) {
        format!("{base_name}.exe")
    } else {
        base_name.to_string()
    }
}

pub(crate) fn sidecar_in_dir(dir: &std::path::Path, base_name: &str) -> Option<PathBuf> {
    let path = dir.join(sidecar_filename(base_name));
    if path.is_file() { Some(path) } else { None }
}

fn sidecar_next_to_current_exe(base_name: &str) -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    sidecar_in_dir(dir, base_name)
}

/// Resolve a bundled sidecar binary path via Tauri shell (production/dev bundle layout).
fn bundled_sidecar_path(app: &AppHandle, sidecar_name: &str) -> Option<PathBuf> {
    let std_cmd: StdCommand = app.shell().sidecar(sidecar_name).ok()?.into();
    let path = PathBuf::from(std_cmd.get_program());
    if path.is_file() { Some(path) } else { None }
}

/// Dev fallback: `src-tauri/binaries/{name}-{TARGET_TRIPLE}` when sidecars were fetched locally.
#[cfg_attr(not(debug_assertions), allow(unused_variables))]
fn dev_sidecar_path(base_name: &str) -> Option<PathBuf> {
    #[cfg(debug_assertions)]
    {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("binaries");
        let prefix = format!("{base_name}-");
        let entries = std::fs::read_dir(&dir).ok()?;
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with(&prefix) && path.is_file() {
                return Some(path);
            }
        }
    }
    None
}

fn resolve_bundled(app: &AppHandle, sidecar_name: &str, dev_base: &str) -> Option<PathBuf> {
    sidecar_next_to_current_exe(dev_base)
        .or_else(|| bundled_sidecar_path(app, sidecar_name))
        .or_else(|| dev_sidecar_path(dev_base))
}

fn path_from_env(var: &str) -> Option<PathBuf> {
    env_override(std::env::var(var).ok(), cfg!(debug_assertions))
}

/// Split from the lookup so the gate can be asserted: `cfg!` is fixed at
/// compile time, and a test build always takes the permissive branch.
fn env_override(value: Option<String>, allowed: bool) -> Option<PathBuf> {
    // Debug-only, like the PATH fallback below. A release build must run the
    // bundled sidecar: its digest is what `scripts/sidecar_pins.json` fixes,
    // and an override here would put an arbitrary binary on that trust path.
    // It also keeps the version floor honest — an overridden yt-dlp is not
    // guaranteed to accept every flag `ytdlp.rs` now passes. The README
    // describes these variables as a development convenience.
    if !allowed {
        return None;
    }
    value.map(PathBuf::from).filter(|p| p.is_file())
}

fn path_from_which(name: &str) -> Option<PathBuf> {
    which::which(name).ok()
}

/// Where a resolved binary came from, for the log line that explains a fallback.
const ORIGIN_BUNDLED: &str = "内置";
const ORIGIN_ENV: &str = "环境变量";
const ORIGIN_SYSTEM: &str = "系统 PATH";

pub(crate) const TOOL_YT_DLP: &str = "yt-dlp";
pub(crate) const TOOL_FFMPEG: &str = "ffmpeg";
pub(crate) const TOOL_DENO: &str = "deno";

// --- Runtime integrity ------------------------------------------------------
//
// `sidecar_pins.json` vouches for each shipped binary per target; build.rs
// injects the current target's digests at compile time. A background thread
// per tool hashes the resolved binaries once at startup (off the main
// thread — the version probe's 3s startup cost was the reason a probe-free
// resolution exists and hashing is an order of magnitude under it), and every
// yt-dlp spawn in `ytdlp.rs` (resolve, format probes, list fallbacks and
// download) refuses a binary whose digest does not match, so a mismatched
// sidecar never runs at all.
// ffmpeg and deno are invoked by yt-dlp rather than by us: ffmpeg mismatches
// are logged loudly and surface at the delivery point (`looks_unmerged`);
// deno is additionally blocked by `ytdlp::ensure_js_runtime_ready` before
// any YouTube spawn, and its mismatch is logged when the hash finishes.
//
// Env/PATH origins are exempt by design: they are dev-only overrides (a
// release build refuses them) and a system binary was never ours to vouch
// for.
//
// Accepted TOCTOU window: a binary swapped after hashing but before the
// first spawn still runs — hashing on every spawn would reintroduce the
// per-invocation cost this resolution avoids. The hash targets disk rot
// and installer corruption, which it covers.

/// Placeholders written synchronously by `spawn_digest_verification` so a
/// spawn racing the hash thread waits instead of running unverified.
const VERIFYING: &str = "校验中";

static DIGEST_VERDICTS: std::sync::Mutex<
    Option<std::collections::HashMap<&'static str, Result<(), String>>>,
> = std::sync::Mutex::new(None);

// Per-thread verdict stand-in for the spawn-gate wiring tests in `ytdlp.rs`.
// A failed verdict seeded into `DIGEST_VERDICTS` under a production tool name
// would fail every parallel test that spawns yt-dlp through the gate; a
// thread-local keeps the stand-in on the test's own thread.
#[cfg(test)]
thread_local! {
    static TEST_VERDICT_OVERRIDE: std::cell::RefCell<Option<(&'static str, Result<(), String>)>> =
        const { std::cell::RefCell::new(None) };
}

/// Seed the stand-in verdict the gate consults for `tool` on the calling
/// thread in place of the recorded one (None clears it). Test-only; see
/// `TEST_VERDICT_OVERRIDE`.
#[cfg(test)]
pub(crate) fn override_verdict_for_test(tool: &'static str, verdict: Option<Result<(), String>>) {
    TEST_VERDICT_OVERRIDE.with(|slot| {
        *slot.borrow_mut() = verdict.map(|verdict| (tool, verdict));
    });
}

/// Whether the calling thread's stand-in decides for `tool`, and how.
#[cfg(test)]
fn test_verdict_override(tool: &str) -> Option<Result<(), String>> {
    TEST_VERDICT_OVERRIDE.with(|slot| {
        slot.borrow()
            .as_ref()
            .filter(|(t, _)| *t == tool)
            .map(|(_, verdict)| verdict.clone())
    })
}

/// The verdict the gate consults for `tool`: the recorded one, replaced by the
/// calling thread's test stand-in when one is set. The pin decision stays with
/// the caller, so a stand-in is honoured only on the pinned path — the path
/// the wiring tests in `ytdlp.rs` exercise.
fn gate_verdict(tool: &str) -> Option<Result<(), String>> {
    #[cfg(test)]
    if let Some(verdict) = test_verdict_override(tool) {
        return Some(verdict);
    }
    verdicts().as_ref().and_then(|m| m.get(tool).cloned())
}

fn expected_digest(tool: &str) -> Option<&'static str> {
    match tool {
        TOOL_YT_DLP => option_env!("SIDECAR_SHA256_YT_DLP"),
        TOOL_FFMPEG => option_env!("SIDECAR_SHA256_FFMPEG"),
        TOOL_DENO => option_env!("SIDECAR_SHA256_DENO"),
        _ => None,
    }
}

/// The gate decision, pure so every branch is unit-testable: nothing to
/// vouch for (no pin compiled in) and nothing vouched for (verification
/// never started — the test harness) both pass; only a started verification
/// that failed blocks.
fn digest_gate(expected: bool, verdict: Option<Result<(), String>>) -> Result<(), String> {
    match (expected, verdict) {
        (false, _) => Ok(()),
        (true, None) => Ok(()),
        (true, Some(Ok(()))) => Ok(()),
        (true, Some(Err(e))) => Err(e),
    }
}

fn digest_file(path: &std::path::Path) -> Result<String, String> {
    use sha2::Digest;
    use std::io::Read;
    let mut file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut hasher = Sha256::new();
    // sha2 0.11 dropped the io::Write impl on hashers and LowerHex on the
    // output array: feed chunks through update and hex-encode by hand.
    let mut buf = [0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buf).map_err(|e| e.to_string())?;
        if read == 0 {
            break;
        }
        hasher.update(&buf[..read]);
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write as _;
        write!(hex, "{byte:02x}").map_err(|e| e.to_string())?;
    }
    Ok(hex)
}

fn verdicts() -> std::sync::MutexGuard<
    'static,
    Option<std::collections::HashMap<&'static str, Result<(), String>>>,
> {
    DIGEST_VERDICTS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Hash the resolved bundled binaries once, off the main thread, and record
/// per-tool verdicts. Called from `build_app_state` before queued work can
/// resume; the placeholders it writes synchronously make a racing spawn
/// wait for the verdict instead of running an unverified binary.
/// One tool's resolved startup facts: path, origin, and the pair the digest
/// verification consumes.
pub type ResolvedTool = (&'static str, Option<PathBuf>, &'static str);

pub fn spawn_digest_verification(tools: [ResolvedTool; 3]) {
    mark_verifying(&tools);
    // Hash each tool independently so a large Deno binary cannot delay the
    // yt-dlp/ffmpeg verdicts past the gate's bounded wait. No lock is held
    // while hashing; each verdict lands under a brief lock as soon as it is
    // ready.
    for (tool, path, origin) in tools {
        std::thread::spawn(move || {
            let verdict = tool_verdict(tool, expected_digest(tool), origin, path.as_deref());
            if let Err(message) = &verdict {
                if tool == TOOL_FFMPEG {
                    // yt-dlp spawns ffmpeg itself; the mismatch cannot be
                    // blocked here. The merge failure is already caught
                    // loudly at the delivery point.
                    tracing::warn!(target: "core", "sidecar: {message}（合并失败会在交付点浮出）");
                } else if tool == TOOL_DENO {
                    tracing::warn!(target: "core", "sidecar: {message}（YouTube 解析会拒绝该运行时）");
                }
            }
            let mut verdicts = verdicts();
            if let Some(map) = verdicts.as_mut() {
                map.insert(tool, verdict);
            }
        });
    }
}

/// Record a `VERIFYING` placeholder for every tool before any hash thread
/// starts, so a spawn racing the threads waits on the gate instead of
/// running an unverified binary.
fn mark_verifying(tools: &[ResolvedTool]) {
    let mut verdicts = verdicts();
    for (tool, _, _) in tools {
        verdicts
            .get_or_insert_with(std::collections::HashMap::new)
            .insert(tool, Err(VERIFYING.into()));
    }
}

/// One tool's verdict from its startup facts. Env/PATH origins are dev-only
/// overrides and a system binary was never ours to vouch for: exempt. Without
/// a pin or without a path there is nothing to verify; a bundled binary with
/// a pin must hash to it.
fn tool_verdict(
    tool: &str,
    expected: Option<&str>,
    origin: &str,
    path: Option<&std::path::Path>,
) -> Result<(), String> {
    if origin != ORIGIN_BUNDLED {
        return Ok(());
    }
    match (expected, path) {
        (Some(expected), Some(path)) => match digest_file(path) {
            Ok(digest) if digest == expected => Ok(()),
            Ok(digest) => Err(format!(
                "{tool} 完整性校验失败：SHA-256 不匹配（期望 {expected}，实际 {digest}）"
            )),
            Err(e) => Err(format!("{tool} 完整性校验失败：无法读取（{e}）")),
        },
        _ => Ok(()),
    }
}

/// The spawn gate: refuse to run a tool whose digest failed verification.
/// Every yt-dlp invocation in `ytdlp.rs` passes here before spawning, so a
/// mismatched binary's first execution — the user's resolve — is refused,
/// not only the download that follows. Waits (bounded) while the background
/// hash is still running; a 5s timeout proceeds with a loud warning —
/// hashing a single sidecar has never come close, and a permanently stalled
/// hash thread must not brick the app. The verdict is cached, so a
/// multi-spawn download pays one map lookup per spawn.
pub async fn ensure_digest_ok(tool: &str) -> Result<(), String> {
    await_verdict(tool, expected_digest(tool).is_some()).await
}

/// [`ensure_digest_ok`] with the pin presence decided by the caller, so the
/// wait can be exercised for a tool no pin names.
async fn await_verdict(tool: &str, pinned: bool) -> Result<(), String> {
    if !pinned {
        return Ok(());
    }
    for _ in 0..100 {
        match digest_gate(true, gate_verdict(tool)) {
            Ok(()) => return Ok(()),
            Err(e) if e == VERIFYING => {
                tokio::time::sleep(std::time::Duration::from_millis(50)).await
            }
            Err(e) => return Err(e),
        }
    }
    tracing::warn!(target: "core", "sidecar: {tool} 完整性校验超时，本次执行放行");
    Ok(())
}

/// ffmpeg answers `-version`. yt-dlp's parser reads that as `-v ersion` and
/// exits 2, so a shared flag would reject every healthy yt-dlp.
const FFMPEG_VERSION_FLAG: &str = "-version";
const YT_DLP_VERSION_FLAG: &str = "--version";
const DENO_VERSION_FLAG: &str = "--version";

/// One tool's candidates, already looked up so resolution stays a pure function
/// over paths.
struct ToolCandidates {
    label: &'static str,
    version_flag: &'static str,
    bundled: Option<PathBuf>,
    from_env: Option<PathBuf>,
    from_system: Option<PathBuf>,
}

/// Only the dev build may use a binary from PATH: a release must ship the
/// bundled one, and a broken bundle has to surface as the missing-sidecar error
/// rather than silently running whatever the user happens to have installed.
fn system_candidate(name: &str) -> Option<PathBuf> {
    if cfg!(debug_assertions) {
        path_from_which(name)
    } else {
        None
    }
}

/// Map a probe spawn's outcome to its verdict: a zero exit passes; any other
/// exit, signal or spawn error names the failure. Kept separate from `probe`
/// so the mapping is unit-testable without spawning a process.
fn probe_outcome(result: std::io::Result<std::process::ExitStatus>) -> Result<(), String> {
    match result {
        Ok(status) if status.success() => Ok(()),
        Ok(status) => Err(match status.code() {
            Some(code) => format!("退出码 {code}"),
            None => "被信号终止".to_string(),
        }),
        Err(e) => Err(e.to_string()),
    }
}

/// Spawn a candidate with its version flag. A binary that cannot execute fails
/// here with the OS error, which is how the 0.4.0 macOS build shipped an ffmpeg
/// that could never merge: Intel-only, so `exec format error` on Apple silicon.
fn probe(path: &std::path::Path, version_flag: &str) -> Result<(), String> {
    probe_outcome(probe_command(path, version_flag).status())
}

/// Build the argv for a version probe.
///
/// Unlike the invocations in `ytdlp.rs` this one carries no URL and no
/// frontend-supplied value, and yt-dlp answers `--version` while parsing argv,
/// before it loads any configuration file — so it is deliberately left without
/// `--ignore-config`. The flag set is per tool (ffmpeg takes `-version`), so
/// there is nothing to share here either.
fn probe_command(path: &std::path::Path, version_flag: &str) -> StdCommand {
    let mut cmd = StdCommand::new(path);
    cmd.arg(version_flag)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

/// Walk the candidates in preference order and return the first that runs,
/// naming the ones that exist but cannot. Skipping in silence is what kept a
/// broken sidecar invisible until a download failed.
fn resolve_candidates(spec: ToolCandidates) -> Option<(PathBuf, &'static str)> {
    resolve_with(spec, probe)
}

/// `probe` is the only syscall under here, so callers that cannot spawn (the
/// tests) inject their own and still exercise the walk.
///
/// Probing means spawning the candidate and waiting for it to exit, which is
/// the most expensive thing startup does: a release bundle offers exactly one
/// candidate, so the walk below would only ever be *verifying* it, and yt-dlp
/// is a PyInstaller bundle that takes seconds to unpack and boot just to print
/// a version (measured ~2.8-3.5 s against the shipped macOS build). That cost
/// sits inside the Tauri `setup` hook, which blocks the main thread before the
/// event loop pumps, so it lands directly on time-to-window.
///
/// A single candidate is therefore taken as-is. The shipped binary's digest
/// is verified off the main thread by `spawn_digest_verification` (against
/// the compile-time-injected pin), and every yt-dlp spawn refuses a binary
/// whose verdict failed — see the runtime-integrity block above. ffmpeg is
/// yt-dlp's to spawn, so its mismatch is logged and caught at the delivery
/// point by `looks_unmerged`.
fn resolve_with(
    spec: ToolCandidates,
    probe: impl Fn(&std::path::Path, &str) -> Result<(), String>,
) -> Option<(PathBuf, &'static str)> {
    let ToolCandidates {
        label,
        version_flag,
        bundled,
        from_env,
        from_system,
    } = spec;
    let bundled_present = bundled.is_some();
    // Each candidate was already existence-checked where it was looked up, so
    // everything that survives here is a real file.
    let present = [
        (ORIGIN_BUNDLED, bundled),
        (ORIGIN_ENV, from_env),
        (ORIGIN_SYSTEM, from_system),
    ]
    .into_iter()
    .filter_map(|(origin, candidate)| candidate.map(|path| (origin, path)))
    .collect::<Vec<_>>();

    // Nothing to choose between: do not pay a spawn to confirm it. The walk
    // below logs as it goes; with a single candidate there is no degradation to
    // report, so this path stays as silent as a healthy bundled binary was.
    if let [(origin, only)] = present.as_slice() {
        return Some((only.clone(), *origin));
    }

    // Candidates are probed lazily: a working bundled binary never spawns the
    // discarded ones.
    for (origin, path) in present {
        match probe(&path, version_flag) {
            Ok(()) => {
                // A fallback is a degradation, so it is a warning, not a state
                // transition; a dev run without bundled sidecars simply has no
                // bundled candidate to lose and stays silent.
                if bundled_present && origin != ORIGIN_BUNDLED {
                    tracing::warn!(
                        target: "core",
                        "sidecar: {label} 改用{origin}的二进制：{}",
                        path.display()
                    );
                }
                return Some((path, origin));
            }
            Err(reason) => tracing::warn!(
                target: "core",
                "sidecar: {label} 无法运行（{origin}），跳过：{}：{reason}",
                path.display()
            ),
        }
    }
    tracing::warn!(target: "core", "sidecar: {label} 无可用二进制，相关下载会失败");
    None
}

pub fn resolve_yt_dlp_path(app: &AppHandle) -> Option<(PathBuf, &'static str)> {
    resolve_candidates(ToolCandidates {
        label: TOOL_YT_DLP,
        version_flag: YT_DLP_VERSION_FLAG,
        bundled: resolve_bundled(app, YT_DLP_SIDECAR, TOOL_YT_DLP),
        from_env: path_from_env("YT_DLP_PATH"),
        from_system: system_candidate(TOOL_YT_DLP),
    })
}

pub fn resolve_ffmpeg_path(app: &AppHandle) -> Option<(PathBuf, &'static str)> {
    resolve_candidates(ToolCandidates {
        label: TOOL_FFMPEG,
        version_flag: FFMPEG_VERSION_FLAG,
        bundled: resolve_bundled(app, FFMPEG_SIDECAR, TOOL_FFMPEG),
        from_env: path_from_env("FFMPEG_PATH"),
        from_system: system_candidate(TOOL_FFMPEG),
    })
}

pub fn resolve_deno_path(app: &AppHandle) -> Option<(PathBuf, &'static str)> {
    resolve_candidates(ToolCandidates {
        label: TOOL_DENO,
        version_flag: DENO_VERSION_FLAG,
        bundled: resolve_bundled(app, DENO_SIDECAR, TOOL_DENO),
        from_env: path_from_env("DENO_PATH"),
        from_system: system_candidate(TOOL_DENO),
    })
}

/// Resolve all tools for startup: the config the download path consumes,
/// plus each tool's origin and resolved path so the digest verification can
/// exempt everything that is not a bundled binary.
pub fn resolve_ytdlp_config(app: &AppHandle) -> (crate::ytdlp::YtDlpConfig, [ResolvedTool; 3]) {
    // Unresolved (None) falls to ORIGIN_SYSTEM: an absent binary is exempt
    // from verification, which only ever applies to a bundled file.
    let (yt_dlp_path, yt_origin) =
        resolve_yt_dlp_path(app).unwrap_or_else(|| (PathBuf::default(), ORIGIN_SYSTEM));
    let (ffmpeg_path, ffmpeg_origin) =
        resolve_ffmpeg_path(app).unwrap_or_else(|| (PathBuf::default(), ORIGIN_SYSTEM));
    let ffmpeg_path = Some(ffmpeg_path);
    let deno_resolved = resolve_deno_path(app);
    let deno_path = deno_resolved.as_ref().map(|(path, _)| path.clone());
    let deno_origin = deno_resolved
        .as_ref()
        .map(|(_, origin)| *origin)
        .unwrap_or(ORIGIN_SYSTEM);
    let config = crate::ytdlp::YtDlpConfig {
        yt_dlp_path: yt_dlp_path.clone(),
        ffmpeg_path: ffmpeg_path.clone(),
        deno_path: deno_path.clone(),
    };
    (
        config,
        [
            (TOOL_YT_DLP, Some(yt_dlp_path), yt_origin),
            (TOOL_FFMPEG, ffmpeg_path, ffmpeg_origin),
            (TOOL_DENO, deno_path, deno_origin),
        ],
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A release build must run the sidecar the pins file vouches for. An
    /// override in the environment would let anything that can set a variable
    /// choose the binary instead, and would put an unvetted yt-dlp — one that
    /// need not accept the flags `ytdlp.rs` passes — on the download path.
    #[test]
    fn digest_file_hashes_known_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sample.bin");
        std::fs::write(&path, b"abc").unwrap();
        // NIST test vector for SHA-256("abc").
        assert_eq!(
            digest_file(&path).unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert!(digest_file(&dir.path().join("absent")).is_err());
    }

    /// The fetched sidecar for `base`, located the way build.rs requires it:
    /// the digest tests hash a real bundled binary whose digest the pin
    /// vouches for.
    fn fetched_sidecar(base: &str) -> PathBuf {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("binaries");
        let prefix = format!("{base}-");
        let mut found: Vec<PathBuf> = std::fs::read_dir(&dir)
            .unwrap_or_else(|e| panic!("read {}: {e}", dir.display()))
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| {
                path.file_name()
                    .map(|name| name.to_string_lossy().starts_with(&prefix))
                    .unwrap_or(false)
                    && path.is_file()
            })
            .collect();
        found.sort();
        found.into_iter().next().unwrap_or_else(|| {
            panic!(
                "no {base}-* under {}; run python3 scripts/fetch_sidecars.py",
                dir.display()
            )
        })
    }

    /// Records a verdict under a tool name no pin names, so parallel tests
    /// that spawn yt-dlp through the gate never see it.
    fn seed_verdict(tool: &'static str, verdict: Result<(), String>) {
        verdicts()
            .get_or_insert_with(std::collections::HashMap::new)
            .insert(tool, verdict);
    }

    /// A bundled binary's verdict follows its digest alone: a match passes; a
    /// mismatch or an unreadable file names the tool; exempt origins, a
    /// missing pin and a missing path leave nothing to verify.
    #[test]
    fn tool_verdict_blocks_only_a_mismatched_bundled_binary() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sidecar");
        std::fs::write(&path, b"abc").unwrap();
        let pinned = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        assert_eq!(
            tool_verdict(TOOL_YT_DLP, Some(pinned), ORIGIN_BUNDLED, Some(&path)),
            Ok(())
        );
        let mismatch =
            tool_verdict(TOOL_YT_DLP, Some("0000"), ORIGIN_BUNDLED, Some(&path)).unwrap_err();
        assert!(
            mismatch.starts_with("yt-dlp 完整性校验失败：SHA-256 不匹配"),
            "got: {mismatch}"
        );
        let unreadable = tool_verdict(
            TOOL_DENO,
            Some(pinned),
            ORIGIN_BUNDLED,
            Some(&dir.path().join("absent")),
        )
        .unwrap_err();
        assert!(
            unreadable.starts_with("deno 完整性校验失败：无法读取"),
            "got: {unreadable}"
        );
        assert_eq!(
            tool_verdict(TOOL_YT_DLP, Some("0000"), ORIGIN_ENV, Some(&path)),
            Ok(())
        );
        assert_eq!(
            tool_verdict(TOOL_YT_DLP, Some("0000"), ORIGIN_SYSTEM, Some(&path)),
            Ok(())
        );
        assert_eq!(
            tool_verdict(TOOL_YT_DLP, None, ORIGIN_BUNDLED, Some(&path)),
            Ok(())
        );
        assert_eq!(
            tool_verdict(TOOL_YT_DLP, Some("0000"), ORIGIN_BUNDLED, None),
            Ok(())
        );
    }

    /// A failed verdict refuses the gate; a `VERIFYING` placeholder makes the
    /// gate wait for the verdict that replaces it instead of passing early,
    /// whichever way that verdict goes; a tool no pin names passes without
    /// consulting the verdicts at all.
    #[tokio::test]
    async fn the_gate_blocks_a_failed_verdict_and_awaits_a_pending_one() {
        const TOOL: &str = "test-tool";
        seed_verdict(TOOL, Err("篡改".into()));
        assert_eq!(await_verdict(TOOL, true).await, Err("篡改".to_string()));

        seed_verdict(TOOL, Err(VERIFYING.into()));
        tokio::spawn(async {
            tokio::time::sleep(std::time::Duration::from_millis(150)).await;
            seed_verdict(TOOL, Ok(()));
        });
        let started = std::time::Instant::now();
        assert_eq!(await_verdict(TOOL, true).await, Ok(()));
        assert!(
            started.elapsed() >= std::time::Duration::from_millis(100),
            "the gate must wait for the verdict that replaces the placeholder"
        );

        seed_verdict(TOOL, Err(VERIFYING.into()));
        tokio::spawn(async {
            tokio::time::sleep(std::time::Duration::from_millis(150)).await;
            seed_verdict(TOOL, Err("篡改".into()));
        });
        assert_eq!(await_verdict(TOOL, true).await, Err("篡改".to_string()));

        seed_verdict(TOOL, Err("篡改".into()));
        assert_eq!(
            ensure_digest_ok(TOOL).await,
            Ok(()),
            "no pin names this tool, so nothing gates it"
        );
    }

    /// `mark_verifying` records a `VERIFYING` placeholder for every tool in
    /// one synchronous step — the step `spawn_digest_verification` completes
    /// before it starts any hash thread — so a spawn racing the threads waits
    /// on the gate instead of running an unverified binary. The names are
    /// test-only: a production name left at the placeholder would stall every
    /// parallel test that spawns through the gate.
    #[test]
    fn mark_verifying_records_every_placeholder_synchronously() {
        const A: &str = "test-verifying-a";
        const B: &str = "test-verifying-b";
        mark_verifying(&[(A, None, ORIGIN_SYSTEM), (B, None, ORIGIN_SYSTEM)]);
        for tool in [A, B] {
            assert_eq!(
                verdicts().as_ref().and_then(|m| m.get(tool).cloned()),
                Some(Err(VERIFYING.into())),
                "{tool} must carry the placeholder before any hash thread starts"
            );
        }
    }

    /// `spawn_digest_verification`'s hash thread replaces the placeholder with
    /// the real verdict: the fetched yt-dlp hashes to its pin, so the gate
    /// waits for that verdict and passes, and the recorded verdict is then the
    /// passing one rather than the placeholder.
    #[tokio::test]
    async fn the_real_verdict_replaces_the_placeholder_and_passes_the_gate() {
        let ytdlp = fetched_sidecar(TOOL_YT_DLP);
        spawn_digest_verification([
            (TOOL_YT_DLP, Some(ytdlp), ORIGIN_BUNDLED),
            (TOOL_FFMPEG, None, ORIGIN_SYSTEM),
            (TOOL_DENO, None, ORIGIN_SYSTEM),
        ]);
        // build.rs refuses a target without a pin, so the gate really waits.
        assert!(expected_digest(TOOL_YT_DLP).is_some());
        assert_eq!(ensure_digest_ok(TOOL_YT_DLP).await, Ok(()));
        assert_eq!(
            verdicts()
                .as_ref()
                .and_then(|m| m.get(TOOL_YT_DLP).cloned()),
            Some(Ok(())),
            "the gate passed, so the real verdict must have replaced the placeholder"
        );
        assert_eq!(ensure_digest_ok(TOOL_DENO).await, Ok(()));
    }

    /// The pinned path honours the stand-in verdict: a failed one refuses the
    /// pinned yt-dlp through `ensure_digest_ok` itself — the path the wiring
    /// tests in `ytdlp.rs` rely on — a passing one lets it through, and a
    /// cleared one hands the decision back to the recorded verdict.
    #[tokio::test]
    async fn a_stand_in_verdict_decides_the_pinned_path_of_the_gate() {
        assert!(expected_digest(TOOL_YT_DLP).is_some());
        override_verdict_for_test(TOOL_YT_DLP, Some(Err("篡改".into())));
        assert_eq!(ensure_digest_ok(TOOL_YT_DLP).await, Err("篡改".to_string()));
        override_verdict_for_test(TOOL_YT_DLP, Some(Ok(())));
        assert_eq!(ensure_digest_ok(TOOL_YT_DLP).await, Ok(()));
        override_verdict_for_test(TOOL_YT_DLP, None);
        // The recorded verdict is a pass or still the placeholder the gate
        // waits out; either way the stand-in no longer decides.
        assert_eq!(ensure_digest_ok(TOOL_YT_DLP).await, Ok(()));
    }

    #[test]
    fn digest_gate_blocks_only_a_failed_verdict() {
        // No pin compiled in: everything passes, nothing can fail.
        assert!(digest_gate(false, None).is_ok());
        assert!(digest_gate(false, Some(Err("篡改".into()))).is_ok());
        // Pin present: no verdict (harness) and a passing verdict pass.
        assert!(digest_gate(true, None).is_ok());
        assert!(digest_gate(true, Some(Ok(()))).is_ok());
        assert!(digest_gate(true, Some(Err("校验失败".into()))).is_err());
    }

    #[test]
    fn a_release_build_ignores_the_sidecar_override() {
        let file = std::env::current_exe()
            .unwrap()
            .to_string_lossy()
            .into_owned();

        assert!(env_override(Some(file.clone()), true).is_some());
        assert!(env_override(Some(file), false).is_none());
        // A value that is not a file is refused either way.
        assert!(env_override(Some("/nonexistent/yt-dlp".into()), true).is_none());
    }

    #[test]
    fn dev_sidecar_path_uses_manifest_binaries_dir() {
        let p = dev_sidecar_path("yt-dlp");
        if let Some(path) = p {
            assert!(path.starts_with(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("binaries")));
        }
    }

    #[test]
    fn probe_rejects_a_missing_path() {
        let err = probe(
            std::path::Path::new("virtual/missing/ffmpeg"),
            FFMPEG_VERSION_FLAG,
        )
        .unwrap_err();
        assert!(!err.is_empty());
    }

    #[test]
    fn probe_outcome_reports_a_spawn_error() {
        let err = probe_outcome(Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "denied",
        )))
        .unwrap_err();
        assert_eq!(err, "denied");
    }

    /// The mapping runs on synthetic statuses, not a spawned script: a child
    /// forked by a sibling test thread can still hold a just-written script's
    /// write descriptor, and Linux then refuses the exec with ETXTBSY.
    #[cfg(unix)]
    #[test]
    fn probe_reports_the_exit_code() {
        use std::os::unix::process::ExitStatusExt;
        // Exit code 3 in the wait(2) encoding: status byte 3, no signal.
        let status = std::process::ExitStatus::from_raw(3 << 8);
        assert_eq!(probe_outcome(Ok(status)).unwrap_err(), "退出码 3");
    }

    /// End-to-end over a real spawn without a freshly written file: `true`
    /// and `false` ignore the flag and exit 0 and 1.
    #[cfg(unix)]
    #[test]
    fn probe_runs_existing_binaries_to_ok_and_exit_code() {
        let yes = path_from_which("true").expect("`true` is on PATH");
        assert_eq!(probe(&yes, FFMPEG_VERSION_FLAG), Ok(()));
        let no = path_from_which("false").expect("`false` is on PATH");
        assert_eq!(probe(&no, FFMPEG_VERSION_FLAG).unwrap_err(), "退出码 1");
    }

    #[cfg(unix)]
    #[test]
    fn probe_outcome_accepts_success_and_names_a_signal() {
        use std::os::unix::process::ExitStatusExt;
        assert_eq!(
            probe_outcome(Ok(std::process::ExitStatus::from_raw(0))),
            Ok(())
        );
        assert_eq!(
            probe_outcome(Ok(std::process::ExitStatus::from_raw(9))).unwrap_err(),
            "被信号终止"
        );
    }

    /// The flag is per tool, and sharing one is a real trap rather than a
    /// style choice: yt-dlp's parser reads `-version` as `-v ersion` and
    /// exits 2, so ffmpeg's flag would reject a healthy yt-dlp.
    #[test]
    fn each_tool_probes_with_its_own_version_flag() {
        let path = std::path::Path::new("/virtual/yt-dlp");
        assert_eq!(
            probe_command(path, YT_DLP_VERSION_FLAG)
                .get_args()
                .collect::<Vec<_>>(),
            ["--version"]
        );
        assert_eq!(
            probe_command(path, FFMPEG_VERSION_FLAG)
                .get_args()
                .collect::<Vec<_>>(),
            ["-version"]
        );
        assert_eq!(
            probe_command(std::path::Path::new("/virtual/deno"), DENO_VERSION_FLAG)
                .get_args()
                .collect::<Vec<_>>(),
            ["--version"]
        );
    }

    /// Resolution with a probe that answers by path, so the walk and its
    /// fallbacks are covered without spawning anything: a spawn that fails for
    /// reasons of the machine would otherwise read as a resolution bug.
    fn resolve_with_fake_probe(
        bundled: Option<&str>,
        from_env: Option<&str>,
        from_system: Option<&str>,
        usable: &[&str],
    ) -> Option<(PathBuf, &'static str)> {
        let spec = ToolCandidates {
            label: TOOL_FFMPEG,
            version_flag: FFMPEG_VERSION_FLAG,
            bundled: bundled.map(PathBuf::from),
            from_env: from_env.map(PathBuf::from),
            from_system: from_system.map(PathBuf::from),
        };
        resolve_with(spec, |path, _flag| {
            if usable.iter().any(|u| path == std::path::Path::new(u)) {
                Ok(())
            } else {
                Err("无法执行".to_string())
            }
        })
    }

    #[test]
    fn resolve_prefers_a_usable_bundled_binary() {
        assert_eq!(
            resolve_with_fake_probe(
                Some("/bundled/ffmpeg"),
                Some("/env/ffmpeg"),
                None,
                &["/bundled/ffmpeg", "/env/ffmpeg"],
            ),
            Some((PathBuf::from("/bundled/ffmpeg"), ORIGIN_BUNDLED))
        );
    }

    #[test]
    fn resolve_falls_back_when_the_bundled_binary_cannot_run() {
        assert_eq!(
            resolve_with_fake_probe(
                Some("/bundled/ffmpeg"),
                Some("/env/ffmpeg"),
                None,
                &["/env/ffmpeg"],
            ),
            Some((PathBuf::from("/env/ffmpeg"), ORIGIN_ENV))
        );
    }

    #[test]
    fn resolve_uses_the_system_candidate_last() {
        assert_eq!(
            resolve_with_fake_probe(
                Some("/bundled/ffmpeg"),
                Some("/env/ffmpeg"),
                Some("/system/ffmpeg"),
                &["/system/ffmpeg"],
            ),
            Some((PathBuf::from("/system/ffmpeg"), ORIGIN_SYSTEM))
        );
    }

    /// A release bundle resolves to exactly one candidate (both the env
    /// override and the PATH lookup are dev-only), and spawning that candidate
    /// to prove it runs is what put seconds on startup. With nothing to choose
    /// between, it must be taken as-is.
    #[test]
    fn a_lone_candidate_is_taken_without_being_spawned() {
        let spec = ToolCandidates {
            label: TOOL_YT_DLP,
            version_flag: YT_DLP_VERSION_FLAG,
            bundled: Some(PathBuf::from("/bundled/yt-dlp")),
            from_env: None,
            from_system: None,
        };
        let spawned = std::cell::Cell::new(false);

        let resolved = resolve_with(spec, |_, _| {
            spawned.set(true);
            Ok(())
        });

        assert_eq!(
            resolved,
            Some((PathBuf::from("/bundled/yt-dlp"), ORIGIN_BUNDLED))
        );
        assert!(!spawned.get(), "a lone candidate must not be spawned");
    }

    #[test]
    fn resolve_returns_none_when_no_candidate_is_usable() {
        assert_eq!(
            resolve_with_fake_probe(
                Some("/bundled/ffmpeg"),
                Some("/env/ffmpeg"),
                Some("/system/ffmpeg"),
                &[],
            ),
            None
        );
    }

    #[test]
    fn resolve_returns_none_when_there_are_no_candidates() {
        assert_eq!(resolve_with_fake_probe(None, None, None, &[]), None);
    }

    #[test]
    fn sidecar_in_dir_finds_sibling_file() {
        let dir = tempfile::tempdir().unwrap();
        let name = sidecar_filename("yt-dlp");
        let path = dir.path().join(&name);
        std::fs::write(&path, b"x").unwrap();
        assert_eq!(sidecar_in_dir(dir.path(), "yt-dlp"), Some(path));
    }

    #[test]
    fn sidecar_in_dir_returns_none_when_missing() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(sidecar_in_dir(dir.path(), "yt-dlp"), None);
    }
}
