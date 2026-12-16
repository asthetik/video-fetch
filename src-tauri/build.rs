use std::fs;
use std::path::PathBuf;

// Shared with the unit tests (see the module header); same source file that
// `lib.rs` includes under `#[cfg(test)]`.
#[path = "src/build_pins.rs"]
mod build_pins;

fn main() {
    // The pin files live outside the src-tauri package dir, and emitting any
    // rerun-if-changed replaces cargo's default rebuild policy, so both files
    // must be declared explicitly or a Dependabot bump would not recompile.
    println!("cargo:rerun-if-changed=../scripts/requirements-sidecars.txt");
    println!("cargo:rerun-if-changed=../scripts/fetch_sidecars.py");
    println!("cargo:rerun-if-changed=../scripts/sidecar_pins.json");

    let scripts = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../scripts");
    let requirements = fs::read_to_string(scripts.join("requirements-sidecars.txt"))
        .unwrap_or_else(|e| panic!("failed to read scripts/requirements-sidecars.txt: {e}"));
    let fetch_script = fs::read_to_string(scripts.join("fetch_sidecars.py"))
        .unwrap_or_else(|e| panic!("failed to read scripts/fetch_sidecars.py: {e}"));

    let ytdlp = normalize_ytdlp_pin(&requirements);
    let ffmpeg = build_pins::extract_ffmpeg_version(&fetch_script);
    let deno = build_pins::extract_deno_version(&fetch_script);

    println!("cargo:rustc-env=SIDECAR_YTDLP_VERSION={ytdlp}");
    println!("cargo:rustc-env=SIDECAR_FFMPEG_VERSION={ffmpeg}");
    println!("cargo:rustc-env=SIDECAR_DENO_VERSION={deno}");

    // The per-target digests power the runtime integrity check in
    // `sidecar.rs`: the resolved binary is hashed and compared against what
    // the pins vouch for. Every supported target is pinned, so an absent
    // entry is a schema regression and fails the build instead of shipping
    // an unverifiable sidecar.
    let pins_source = fs::read_to_string(scripts.join("sidecar_pins.json"))
        .unwrap_or_else(|e| panic!("failed to read scripts/sidecar_pins.json: {e}"));
    let target = std::env::var("TARGET")
        .unwrap_or_else(|_| panic!("cargo did not set TARGET; cannot select the sidecar digest"));
    for (tool, var) in [
        ("yt-dlp", "SIDECAR_SHA256_YT_DLP"),
        ("ffmpeg", "SIDECAR_SHA256_FFMPEG"),
        ("deno", "SIDECAR_SHA256_DENO"),
    ] {
        let digest = build_pins::target_digest(&pins_source, tool, &target).unwrap_or_else(|| {
            panic!(
                "sidecar_pins.json has no digest for {tool} on {target}; \
                     every shipped target must be pinned"
            )
        });
        println!("cargo:rustc-env={var}={digest}");
    }

    tauri_build::build()
}

/// yt-dlp pin: parse the `yt-dlp==<version>` line and zero-pad the
/// PyPI-normalized version (2026.8.19) back to the GitHub release tag
/// (2026.08.19). Mirrors the validation in scripts/fetch_sidecars.py so the
/// shown value always matches the binary the release downloads.
fn normalize_ytdlp_pin(source: &str) -> String {
    let mut pin: Option<String> = None;
    for line in source.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((name, rest)) = line.split_once("==") else {
            continue;
        };
        if name.trim() != "yt-dlp" {
            continue;
        }
        // Tolerate a trailing comment after the version.
        let raw = rest.split('#').next().unwrap_or("").trim();
        let Some(tag) = normalize_version_tag(raw) else {
            panic!(
                "unsupported yt-dlp pin {raw:?} in scripts/requirements-sidecars.txt; \
                 expected a stable release like 2026.8.19"
            );
        };
        // Mirror fetch_sidecars.py: refuse ambiguous multi-pin files.
        if pin.is_some() {
            panic!("multiple yt-dlp pins found in scripts/requirements-sidecars.txt");
        }
        pin = Some(tag);
    }
    pin.unwrap_or_else(|| {
        panic!("no 'yt-dlp==<version>' pin found in scripts/requirements-sidecars.txt")
    })
}

/// PyPI strips leading zeros (2026.08.19 -> 2026.8.19); GitHub release tags
/// zero-pad month and day. Requires 3 numeric segments, a 4-digit year and
/// month 1-12 / day 1-31.
fn normalize_version_tag(raw: &str) -> Option<String> {
    let parts: Vec<&str> = raw.split('.').collect();
    if parts.len() != 3 || parts[0].len() != 4 {
        return None;
    }
    if !parts
        .iter()
        .all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
    {
        return None;
    }
    let nums: Vec<u32> = parts.iter().filter_map(|p| p.parse().ok()).collect();
    let [year, month, day] = nums[..] else {
        return None;
    };
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    Some(format!("{year}.{month:02}.{day:02}"))
}
