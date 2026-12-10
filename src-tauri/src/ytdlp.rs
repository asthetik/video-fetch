use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};

use serde::Deserialize;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;

use crate::download::{StopFlags, StopKind, stop_kind_of, stop_message};
use crate::error::{AppError, AppResult};
use crate::models::{FormatOption, PageItem, VideoMeta};
use crate::platform::{canonicalize_video_url, detect_platform};

#[derive(Debug, Clone)]
pub struct YtDlpConfig {
    pub yt_dlp_path: PathBuf,
    pub ffmpeg_path: Option<PathBuf>,
}

/// Structured download progress from yt-dlp (percent is 0.0..=100.0).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ProgressUpdate {
    pub percent: f64,
    pub speed: Option<f64>,
    pub eta: Option<u64>,
    pub downloaded_bytes: Option<u64>,
    pub total_bytes: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct YtDlpProgressJson {
    status: Option<String>,
    downloaded_bytes: Option<f64>,
    total_bytes: Option<f64>,
    total_bytes_estimate: Option<f64>,
    speed: Option<f64>,
    eta: Option<f64>,
    #[serde(rename = "_percent")]
    percent: Option<f64>,
}

fn bytes_opt(v: Option<f64>) -> Option<u64> {
    v.filter(|n| n.is_finite() && *n >= 0.0).map(|n| n as u64)
}

fn parse_progress_json(line: &str) -> Option<ProgressUpdate> {
    let trimmed = line.trim();
    if !trimmed.starts_with('{') {
        return None;
    }
    let parsed: YtDlpProgressJson = serde_json::from_str(trimmed).ok()?;
    let downloaded = bytes_opt(parsed.downloaded_bytes);
    let total = bytes_opt(parsed.total_bytes).or_else(|| bytes_opt(parsed.total_bytes_estimate));
    let speed = parsed.speed.filter(|n| n.is_finite() && *n > 0.0);
    let eta = parsed
        .eta
        .filter(|n| n.is_finite() && *n >= 0.0)
        .map(|n| n.round() as u64);

    let percent = if parsed.status.as_deref() == Some("finished") {
        100.0
    } else if let (Some(done), Some(all)) = (downloaded, total) {
        if all > 0 {
            ((done as f64) * 100.0 / (all as f64)).clamp(0.0, 100.0)
        } else {
            0.0
        }
    } else {
        let p = parsed.percent?;
        p.clamp(0.0, 100.0)
    };

    Some(ProgressUpdate {
        percent,
        speed,
        eta,
        downloaded_bytes: downloaded,
        total_bytes: total,
    })
}

/// Legacy `[download] 45.3% of …` text progress (percent only).
pub fn parse_progress_line(line: &str) -> Option<f64> {
    let line = line.trim();
    // yt-dlp ≥2024 often prints `[download] …%` progress on stdout when piped.
    if !line.starts_with("[download]") {
        return None;
    }
    line.split_whitespace().find_map(|part| {
        part.strip_suffix('%')
            .and_then(|num_str| num_str.parse::<f64>().ok())
    })
}

/// Prefer JSON progress lines; fall back to legacy text percent parsing.
pub fn parse_progress_update(line: &str) -> Option<ProgressUpdate> {
    if let Some(update) = parse_progress_json(line) {
        return Some(update);
    }
    parse_progress_line(line).map(|percent| ProgressUpdate {
        percent,
        ..Default::default()
    })
}

/// True when a stdout line is a progress/status line rather than `--print` filepath output.
fn is_ytdlp_status_line(line: &str) -> bool {
    let trimmed = line.trim();
    trimmed.starts_with('[') || trimmed.starts_with('{')
}

/// yt-dlp writes warnings and errors to stderr under these prefixes. Everything
/// else on stderr is progress, `[Merger]`-style status, or JSON ticks.
const STDERR_NOTABLE_PREFIXES: [&str; 2] = ["WARNING:", "ERROR:"];

/// The deduplicated warning/error lines from yt-dlp's stderr tail, keeping the
/// last `limit`. Identical repeats collapse, and the tail is what survives: a
/// run that warns once per fragment must not bury the merge failure behind them.
fn notable_stderr_lines(tail: &str, limit: usize) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut notable: Vec<String> = Vec::new();
    for line in tail.lines().map(str::trim) {
        if !STDERR_NOTABLE_PREFIXES.iter().any(|p| line.starts_with(p)) {
            continue;
        }
        if seen.insert(line.to_string()) {
            notable.push(line.to_string());
        }
    }
    if notable.len() > limit {
        notable.drain(..notable.len() - limit);
    }
    notable
}

/// Cap the stderr tail to its last `keep` bytes, cutting only at a UTF-8
/// character boundary. `String::split_off` panics on a non-boundary index, and
/// yt-dlp's WARNING/ERROR lines carry multi-byte titles: a raw byte cut of a
/// tail past the cap can land mid-character and kill the runner task.
fn trim_stderr_tail(tail: &mut String, keep: usize) {
    if tail.len() <= keep * 2 {
        return;
    }
    let mut split = tail.len() - keep;
    while split < tail.len() && !tail.is_char_boundary(split) {
        split += 1;
    }
    tail.drain(..split);
}

pub fn video_meta_from_yt_dlp_json(v: &serde_json::Value) -> AppResult<VideoMeta> {
    map_video_meta(v)
}

fn map_video_meta(v: &serde_json::Value) -> AppResult<VideoMeta> {
    let id = v
        .get("id")
        .and_then(|x| x.as_str())
        .ok_or_else(|| AppError::Message("yt-dlp JSON missing id".into()))?
        .to_string();

    let title = v
        .get("title")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();

    let webpage_url = v
        .get("webpage_url")
        .or_else(|| v.get("original_url"))
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();

    let platform = detect_platform(&webpage_url)
        .map(str::to_string)
        .unwrap_or_else(|| "unknown".into());

    let uploader = v
        .get("uploader")
        .and_then(|x| x.as_str())
        .map(str::to_string);

    let pages = parse_pages(v, &title, &id);

    let mut thumbnail = v
        .get("thumbnail")
        .and_then(|x| x.as_str())
        .map(crate::space::normalize_cover);
    if thumbnail.is_none() {
        let media_source = media_source_value(v);
        thumbnail = media_source
            .get("thumbnail")
            .and_then(|x| x.as_str())
            .map(crate::space::normalize_cover);
    }
    // Playlists may only carry duration per entry, mirroring the thumbnail
    // fallback to the first media-bearing source.
    let duration_secs = v.get("duration").and_then(|x| x.as_u64()).or_else(|| {
        media_source_value(v)
            .get("duration")
            .and_then(|x| x.as_u64())
    });
    let formats = finalize_formats_for_pages(collect_formats_from_playlist(v), pages.len());

    Ok(VideoMeta {
        id,
        title,
        uploader,
        thumbnail,
        duration_secs,
        webpage_url,
        pages,
        formats,
        audio_formats: parse_audio_only_formats(media_source_value(v)),
        platform,
    })
}

/// Gather video formats from the playlist JSON: top-level plus every entry that
/// already carries a `formats` list (not only the first page).
fn collect_formats_from_playlist(v: &serde_json::Value) -> Vec<FormatOption> {
    let mut out = parse_formats(v);
    if let Some(entries) = v.get("entries").and_then(|e| e.as_array()) {
        for entry in entries {
            out.extend(parse_formats(entry));
        }
    }
    if out.is_empty() {
        out = parse_formats(media_source_value(v));
    }
    out
}

/// Prefer top-level formats; fall back to the first playlist entry when empty.
fn media_source_value(v: &serde_json::Value) -> &serde_json::Value {
    let top_has_formats = v
        .get("formats")
        .and_then(|f| f.as_array())
        .is_some_and(|a| !a.is_empty());
    if top_has_formats {
        return v;
    }
    v.get("entries")
        .and_then(|e| e.as_array())
        .and_then(|arr| arr.first())
        .unwrap_or(v)
}

fn parse_pages(v: &serde_json::Value, default_title: &str, default_id: &str) -> Vec<PageItem> {
    if let Some(entries) = v.get("entries").and_then(|e| e.as_array())
        && !entries.is_empty()
    {
        return entries
            .iter()
            .enumerate()
            .map(|(i, entry)| PageItem {
                index: page_index_from_entry(entry, i),
                title: entry
                    .get("title")
                    .and_then(|t| t.as_str())
                    .unwrap_or(default_title)
                    .to_string(),
                page_id: entry
                    .get("id")
                    .and_then(|id| id.as_str())
                    .unwrap_or(default_id)
                    .to_string(),
            })
            .collect();
    }

    vec![PageItem {
        index: 1,
        title: default_title.to_string(),
        page_id: default_id.to_string(),
    }]
}

/// Bilibili / yt-dlp page numbers are 1-based (`?p=` / `playlist_index`).
fn page_index_from_entry(entry: &serde_json::Value, enumerate_idx: usize) -> u32 {
    if let Some(idx) = entry
        .get("playlist_index")
        .and_then(|x| x.as_u64())
        .map(|x| x as u32)
        && idx >= 1
    {
        return idx;
    }
    if let Some(url) = entry
        .get("webpage_url")
        .or_else(|| entry.get("url"))
        .and_then(|u| u.as_str())
        && let Some(p) = page_query_param(url)
    {
        return p;
    }
    (enumerate_idx as u32) + 1
}

fn page_query_param(url: &str) -> Option<u32> {
    let q = url.split_once('?')?.1;
    for pair in q.split('&') {
        let mut kv = pair.splitn(2, '=');
        let key = kv.next()?;
        let val = kv.next().unwrap_or("");
        if key == "p" {
            return val.parse().ok().filter(|n| *n >= 1);
        }
    }
    None
}

fn parse_formats(v: &serde_json::Value) -> Vec<FormatOption> {
    let Some(formats) = v.get("formats").and_then(|f| f.as_array()) else {
        return Vec::new();
    };

    let mut out: Vec<FormatOption> = formats
        .iter()
        .filter_map(|f| {
            if is_audio_only_format(f) {
                return None;
            }

            let format_id = f.get("format_id")?.as_str()?.to_string();
            let height = f.get("height").and_then(|h| h.as_u64()).map(|h| h as u32);
            let fps = f
                .get("fps")
                .and_then(|fp| fp.as_f64())
                .map(|fp| fp.round() as u32);
            let vcodec = f.get("vcodec").and_then(|c| c.as_str());
            let tbr = f.get("tbr").and_then(|t| t.as_f64());
            let dynamic_range = f
                .get("dynamic_range")
                .and_then(|d| d.as_str())
                .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("sdr"));

            let label = build_format_label(height, fps, vcodec, tbr, dynamic_range);

            Some(FormatOption {
                format_id,
                label,
                height,
                fps,
                tbr,
                hires: false,
            })
        })
        .collect();
    sort_formats_by_quality(&mut out);
    out
}

/// Highest resolution first, then highest bitrate within the same height.
fn sort_formats_by_quality(formats: &mut [FormatOption]) {
    formats.sort_by(|a, b| {
        let height = b.height.unwrap_or(0).cmp(&a.height.unwrap_or(0));
        if height != std::cmp::Ordering::Equal {
            return height;
        }
        b.tbr
            .unwrap_or(0.0)
            .partial_cmp(&a.tbr.unwrap_or(0.0))
            .unwrap_or(std::cmp::Ordering::Equal)
    });
}

/// Drop audio-only DASH tracks from the quality picker (vcodec none / no height).
fn is_audio_only_format(f: &serde_json::Value) -> bool {
    let vcodec = f.get("vcodec").and_then(|v| v.as_str());
    if vcodec == Some("none") {
        return true;
    }
    let height_none = f.get("height").and_then(|h| h.as_u64()).is_none();
    // height-none heuristic: no height and no real video codec
    height_none && vcodec.map(|v| v.is_empty()).unwrap_or(true)
}

pub(crate) fn audio_stream_label(codecs: &str, abr: Option<f64>) -> String {
    let c = codecs.to_ascii_lowercase();
    if c.starts_with("flac") {
        return "Hi-Res 无损".to_string();
    }
    let kbps = format!("{:.0}kbps", abr.unwrap_or(0.0));
    if c.contains("ec-3") || c.contains("eac3") || c.contains("ac-3") || c.starts_with("ac3") {
        format!("{kbps} Dolby")
    } else if c.starts_with("mp4a") || c.contains("aac") {
        format!("{kbps} AAC")
    } else {
        let short = codecs.split('.').next().unwrap_or(codecs);
        if short.is_empty() {
            kbps
        } else {
            format!("{kbps} {short}")
        }
    }
}

/// Audio-only tiers for the app's audio-only mode, highest bitrate first. Lower tiers
/// use `bestaudio[abr<=N]`; the top tier is uncapped `bestaudio`.
fn parse_audio_only_formats(v: &serde_json::Value) -> Vec<FormatOption> {
    let Some(formats) = v.get("formats").and_then(|f| f.as_array()) else {
        return Vec::new();
    };
    let mut seen: HashSet<(String, i64)> = HashSet::new();
    let mut out: Vec<FormatOption> = Vec::new();
    for f in formats.iter().filter(|f| is_audio_only_format(f)) {
        let abr = f.get("abr").and_then(|a| a.as_f64());
        let acodec = f.get("acodec").and_then(|c| c.as_str()).unwrap_or("");
        if acodec.is_empty() {
            continue;
        }
        // Entries without a usable bitrate can't form a tier cap and would
        // render as "0kbps"; skip them instead of falling through to the top.
        let Some(abr) = abr else {
            continue;
        };
        let key = (acodec.to_string(), abr.round() as i64);
        if !seen.insert(key) {
            continue;
        }
        out.push(FormatOption {
            format_id: String::new(),
            label: audio_stream_label(acodec, Some(abr)),
            height: None,
            fps: None,
            tbr: Some(abr),
            hires: acodec.to_ascii_lowercase().starts_with("flac"),
        });
    }
    sort_formats_by_quality(&mut out);
    for f in out.iter_mut() {
        f.format_id = audio_tier_selector(f.hires, f.tbr);
    }
    out
}

/// Prefix for multi-P height preferences (`vh1080` → max 1080p per part).
pub const HEIGHT_FORMAT_PREFIX: &str = "vh";

/// Cap on pages probed when the anthology is large.
const MULTI_PAGE_FORMAT_SAMPLES: usize = 8;

/// Probe every page when the anthology has at most this many parts (avoids gaps
/// like skipping P8 when count is 9 and the sample cap is 8).
const MULTI_PAGE_FULL_PROBE_AT_MOST: usize = 16;

pub fn parse_height_format_id(format_id: &str) -> Option<u32> {
    format_id
        .strip_prefix(HEIGHT_FORMAT_PREFIX)?
        .parse()
        .ok()
        .filter(|h| *h > 0)
}

/// Multi-P: collapse raw yt-dlp formats to unique heights (one `vh{N}` option
/// each). Already-height-keyed results (vh ids or playurl DASH selectors) are
/// returned unchanged, and single-P keeps codec/bitrate detail.
pub fn finalize_formats_for_pages(
    formats: Vec<FormatOption>,
    page_count: usize,
) -> Vec<FormatOption> {
    if page_count <= 1 {
        return formats;
    }
    // Raw yt-dlp formats carry bare numeric ids and must be collapsed to vh{N}.
    // playurl/vh results are already keyed by height or full DASH selectors, so
    // leave them intact (keeps cached fast-path results rich across cache hits).
    let needs_collapse = formats.iter().any(|f| {
        !f.format_id.starts_with(HEIGHT_FORMAT_PREFIX)
            && !f.format_id.contains("bestvideo[")
            && f.format_id.parse::<u64>().is_ok()
    });
    if !needs_collapse {
        return formats;
    }
    multi_page_quality_from_observed(&formats)
}

fn distinct_heights(formats: &[FormatOption]) -> Vec<u32> {
    use std::collections::BTreeSet;
    formats
        .iter()
        .filter_map(|f| f.height.filter(|h| *h > 0))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

fn multi_page_quality_from_observed(observed: &[FormatOption]) -> Vec<FormatOption> {
    use std::collections::BTreeMap;

    // height -> max fps (label only)
    let mut by_height: BTreeMap<u32, Option<u32>> = BTreeMap::new();
    for f in observed {
        let Some(h) = f.height.filter(|h| *h > 0) else {
            continue;
        };
        let entry = by_height.entry(h).or_insert(None);
        *entry = match (*entry, f.fps) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        };
    }

    by_height
        .into_iter()
        .rev()
        .map(|(h, fps)| FormatOption {
            format_id: format!("{HEIGHT_FORMAT_PREFIX}{h}"),
            label: resolution_label(Some(h), fps),
            height: Some(h),
            fps,
            tbr: None,
            hires: false,
        })
        .collect()
}

/// 1-based page indexes to probe for formats.
///
/// Returns every page when `page_count <= max_samples`; otherwise first, last,
/// and evenly spaced intermediates (at most `max_samples` indexes).
pub fn sample_page_indices(page_count: u32, max_samples: usize) -> Vec<u32> {
    if page_count == 0 || max_samples == 0 {
        return Vec::new();
    }
    if page_count as usize <= max_samples {
        return (1..=page_count).collect();
    }
    use std::collections::BTreeSet;
    let mut set = BTreeSet::new();
    let last_i = (max_samples - 1) as u32;
    for i in 0..max_samples {
        let idx = 1 + (i as u32) * (page_count - 1) / last_i;
        set.insert(idx.clamp(1, page_count));
    }
    set.into_iter().collect()
}

fn page_url_for_index(base: &str, page_index: u32) -> String {
    let Ok(mut u) = url::Url::parse(base) else {
        return if page_index <= 1 {
            base.to_string()
        } else {
            format!("{base}?p={page_index}")
        };
    };
    let pairs: Vec<(String, String)> = u
        .query_pairs()
        .filter(|(k, _)| k != "p")
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    {
        let mut qp = u.query_pairs_mut();
        qp.clear();
        for (k, v) in &pairs {
            qp.append_pair(k, v);
        }
        if page_index > 1 {
            qp.append_pair("p", &page_index.to_string());
        }
    }
    u.to_string()
}

/// Build a yt-dlp `-f` selector for Bilibili DASH.
///
/// Height preferences (`vh1080`) pick the best stream at or below that height on
/// each part. Exact numeric ids (usually from a single-P resolve) are preferred
/// first, then `bestvideo+bestaudio` / `best` — needed because multi-P DASH ids
/// are per-cid and P1's id is often missing elsewhere.
pub fn dash_format_selector(format_id: &str) -> String {
    if format_id.contains('+') || format_id.contains('/') {
        return format_id.to_string();
    }
    if let Some(height) = parse_height_format_id(format_id) {
        return format!("bestvideo[height<={height}]+bestaudio/best");
    }
    format!("{format_id}+bestaudio/bestvideo+bestaudio/best")
}

pub(crate) struct DownloadFormatPlan {
    pub selector: String,
    pub extract_audio: Option<String>,
}

fn is_audio_only_selector(format_id: &str) -> bool {
    format_id.starts_with("bestaudio")
}

/// Parses the abr cap out of an audio tier selector like `bestaudio[abr<=64]`.
/// Uncapped selectors (`bestaudio`) and exact numeric ids return None.
pub(crate) fn audio_tier_cap(format_id: &str) -> Option<f64> {
    let rest = format_id.strip_prefix("bestaudio[abr<=")?;
    rest.strip_suffix(']')?.parse::<f64>().ok()
}

/// Selector for a single audio tier. Hi-Res pins to the FLAC stream so a
/// higher-bitrate Dolby track cannot demote it to a capped tier; lossy tiers
/// cap on their own bitrate.
pub(crate) fn audio_tier_selector(hires: bool, abr: Option<f64>) -> String {
    if hires {
        "bestaudio[acodec^=flac]".to_string()
    } else {
        format!("bestaudio[abr<={:.0}]", abr.unwrap_or(0.0))
    }
}

/// Exact (format_id, codec) of the highest-abr audio-only stream yt-dlp
/// reports at or below `cap`, mirroring `bestaudio[abr<=N]` selection
/// semantics. Playurl floors bandwidth/1000 when building caps while yt-dlp
/// keeps the float abr (66.6 kbps rounds to a 66 cap), so compare on floored abr.
fn best_audio_format_under(v: &serde_json::Value, cap: f64) -> Option<(String, String)> {
    let formats = v.get("formats")?.as_array()?;
    let mut best: Option<(f64, String, String)> = None;
    for f in formats.iter().filter(|f| is_audio_only_format(f)) {
        let Some(abr) = f.get("abr").and_then(|a| a.as_f64()) else {
            continue;
        };
        let Some(id) = f.get("format_id").and_then(|i| i.as_str()) else {
            continue;
        };
        if abr.floor() <= cap && best.as_ref().map(|(b, _, _)| abr > *b).unwrap_or(true) {
            let codec = f.get("acodec").and_then(|c| c.as_str()).unwrap_or("");
            best = Some((abr, id.to_string(), codec.to_string()));
        }
    }
    best.map(|(_, id, codec)| (id, codec))
}

/// Highest-abr FLAC stream in yt-dlp's table; None when the video has no
/// lossless source. Used to refuse FLAC jobs that would otherwise silently
/// transcode a lossy stream into a "lossless" file.
fn best_flac_audio_format(v: &serde_json::Value) -> Option<(String, String)> {
    let formats = v.get("formats")?.as_array()?;
    let mut best: Option<(f64, String, String)> = None;
    for f in formats.iter().filter(|f| is_audio_only_format(f)) {
        let codec = f.get("acodec").and_then(|c| c.as_str()).unwrap_or("");
        if !codec.to_ascii_lowercase().starts_with("flac") {
            continue;
        }
        let Some(abr) = f.get("abr").and_then(|a| a.as_f64()) else {
            continue;
        };
        let Some(id) = f.get("format_id").and_then(|i| i.as_str()) else {
            continue;
        };
        if best.as_ref().map(|(b, _, _)| abr > *b).unwrap_or(true) {
            best = Some((abr, id.to_string(), codec.to_string()));
        }
    }
    best.map(|(_, id, codec)| (id, codec))
}

/// Audio jobs must never go through `dash_format_selector`, including legacy
/// m4a rows that stored `audio_format = None` with a `bestaudio*` format id.
pub(crate) fn download_format_plan(
    format_id: &str,
    audio_format: Option<&str>,
) -> DownloadFormatPlan {
    let extract = match audio_format {
        Some(fmt) => Some(fmt.to_string()),
        None if is_audio_only_selector(format_id) => Some("m4a".to_string()),
        None => None,
    };
    if extract.is_some() {
        // Audio jobs never fall back to a video stream (`/best`): when no
        // audio stream matches, yt-dlp errors out instead of silently
        // downloading the video. The uncapped top tier needs no chain.
        let selector = if format_id == "bestaudio" {
            "bestaudio".to_string()
        } else {
            format!("{format_id}/bestaudio")
        };
        DownloadFormatPlan {
            selector,
            extract_audio: extract,
        }
    } else {
        DownloadFormatPlan {
            selector: dash_format_selector(format_id),
            extract_audio: None,
        }
    }
}

pub(crate) fn resolution_label(height: Option<u32>, fps: Option<u32>) -> String {
    match (height, fps) {
        (Some(h), Some(f)) if f > 30 => format!("{h}p{f}"),
        (Some(h), _) => format!("{h}p"),
        (_, Some(f)) => format!("{f}fps"),
        _ => "未知清晰度".into(),
    }
}

fn codec_short(vcodec: Option<&str>) -> Option<&'static str> {
    let v = vcodec?.to_ascii_lowercase();
    if v.is_empty() || v == "none" {
        return None;
    }
    if v.starts_with("av01") || v.starts_with("av1") {
        return Some("AV1");
    }
    if v.starts_with("hev1") || v.starts_with("hvc1") || v.contains("hevc") {
        return Some("HEVC");
    }
    if v.starts_with("avc1") || v.contains("h264") {
        return Some("AVC");
    }
    if v.starts_with("vp09") || v.starts_with("vp9") {
        return Some("VP9");
    }
    None
}

fn build_format_label(
    height: Option<u32>,
    fps: Option<u32>,
    vcodec: Option<&str>,
    tbr: Option<f64>,
    dynamic_range: Option<&str>,
) -> String {
    let mut parts = vec![resolution_label(height, fps)];
    if let Some(codec) = codec_short(vcodec) {
        parts.push(codec.to_string());
    }
    if let Some(dr) = dynamic_range {
        parts.push(dr.to_ascii_uppercase());
    }
    if let Some(rate) = tbr.filter(|r| *r > 0.0) {
        parts.push(format!("{}kbps", rate.round() as u32));
    }
    parts.join(" · ")
}

fn missing_yt_dlp_message() -> String {
    if cfg!(debug_assertions) {
        "缺少 yt-dlp，请安装或运行 python3 scripts/fetch_sidecars.py".into()
    } else {
        "安装包缺少下载组件（yt-dlp）。请重新安装影取。".into()
    }
}

/// On Windows, spawn without a console window (CREATE_NO_WINDOW).
/// Otherwise GUI launches of yt-dlp briefly show a black terminal window.
#[cfg_attr(not(windows), allow(unused_variables))]
pub(crate) fn hide_windows_console(cmd: &mut Command) {
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
}

/// Flags every invocation carries, whatever it is being asked to do.
///
/// `--ignore-config` is the load-bearing one: yt-dlp otherwise reads a config
/// file from `~/.config/yt-dlp/config`, `/etc/yt-dlp.conf`, the portable
/// location beside the binary and the process CWD, and merges anything it
/// finds there — `--exec`, `--paths`, `--output` — into the run. Any process
/// running as the same user can plant one, which both overrides the output
/// template the app chose and turns the app into a code-execution channel.
/// `--no-plugin-dirs` closes the same door for plugin loading.
fn harden(cmd: &mut Command) {
    cmd.arg("--ignore-config").arg("--no-plugin-dirs");
}

/// Pass `url` as the positional argument, after ending option parsing.
///
/// The URL reaches these call sites from the frontend, and without `--` a
/// value starting with `-` is read as an option: `yt-dlp -J "--version"`
/// prints the version and exits 0.
pub(crate) fn arg_url(cmd: &mut Command, url: &str) {
    cmd.arg("--").arg(url);
}

/// Shared yt-dlp spawn policy: no console window on Windows, ambient
/// configuration ignored, an optional cookie file (ignored when missing), and
/// UTF-8 Python IO for stable JSON.
pub fn base_command(ytdlp_path: &Path, cookies_path: Option<&Path>) -> Command {
    let mut cmd = Command::new(ytdlp_path);
    hide_windows_console(&mut cmd);
    harden(&mut cmd);
    if let Some(p) = cookies_path.filter(|p| p.exists()) {
        cmd.arg("--cookies").arg(p);
    }
    cmd.env("PYTHONIOENCODING", "utf-8").env("PYTHONUTF8", "1");
    cmd
}

/// [`base_command`] plus the ffmpeg location from the resolved config, for the
/// invocations that work from a [`YtDlpConfig`] rather than a bare path.
fn cfg_command(cfg: &YtDlpConfig, cookies_path: Option<&Path>) -> Command {
    let mut cmd = base_command(&cfg.yt_dlp_path, cookies_path);
    if let Some(path) = cfg.ffmpeg_path.as_ref() {
        cmd.arg("--ffmpeg-location").arg(path);
    }
    cmd
}

pub async fn resolve_meta(
    children: &DownloadChildren,
    cfg: &YtDlpConfig,
    url: &str,
    cookies_path: Option<&Path>,
) -> AppResult<VideoMeta> {
    if !cfg.yt_dlp_path.exists() {
        return Err(AppError::Message(missing_yt_dlp_message()));
    }

    let url = canonicalize_video_url(url);

    let mut cmd = cfg_command(cfg, cookies_path);
    // Keep playlist entries so Bilibili multi-P `pages` can be mapped.
    cmd.arg("-J");

    arg_url(&mut cmd, &url);

    let output =
        run_registered_output(children, "resolve", cmd, METADATA_TIMEOUT, WAIT_EXIT_GRACE).await?;

    if !output.status.success() {
        return Err(resolve_failed_message(&output.stderr));
    }

    let v: serde_json::Value = serde_json::from_slice(&output.stdout)
        .map_err(|e| AppError::Message(format!("yt-dlp 输出不是有效 JSON: {e}")))?;

    let mut meta = video_meta_from_yt_dlp_json(&v)?;
    if meta.pages.len() > 1 {
        enrich_multi_page_formats_by_sampling(children, cfg, cookies_path, &mut meta).await?;
    }
    Ok(meta)
}

/// The resolve failure message carries only the tail of yt-dlp's stderr —
/// the same 4 KiB bound the download path keeps — so a chatty failure (pages
/// of WARNINGs before the fatal line) cannot ship megabytes through toasts,
/// the activity log and IPC payloads.
fn resolve_failed_message(stderr_bytes: &[u8]) -> AppError {
    let mut stderr = String::from_utf8_lossy(stderr_bytes).into_owned();
    trim_stderr_tail(&mut stderr, 4096);
    AppError::Message(format!("yt-dlp 解析失败: {stderr}"))
}

/// An anthology whose `-J` carried no formats and whose every sampled probe
/// failed ends with an empty quality list: surface that instead of a silent
/// success the UI renders as an undownloadable video.
fn all_probes_failed_error(
    observed_formats: usize,
    failed: usize,
    attempted: usize,
) -> Option<AppError> {
    if observed_formats == 0 && attempted > 0 && failed == attempted {
        Some(AppError::Message(format!(
            "清晰度列表获取失败（{failed}/{attempted} 个分 P 探测均未成功），请稍后重试"
        )))
    } else {
        None
    }
}

/// Probe additional parts when playlist `-J` only filled formats for early entries.
///
/// Skips probing when the playlist JSON already exposed ≥2 distinct heights.
/// Anthologies with ≤`MULTI_PAGE_FULL_PROBE_AT_MOST` parts probe every page;
/// larger ones probe at most `MULTI_PAGE_FORMAT_SAMPLES` (skipping page 1 when
/// its formats are already present).
async fn enrich_multi_page_formats_by_sampling(
    children: &DownloadChildren,
    cfg: &YtDlpConfig,
    cookies_path: Option<&Path>,
    meta: &mut VideoMeta,
) -> AppResult<()> {
    let kids = Arc::clone(children);
    let cfg = cfg.clone();
    let cookies = cookies_path.map(Path::to_path_buf);
    enrich_with_probe(meta, move |page_url: String| {
        let kids = Arc::clone(&kids);
        let cfg = cfg.clone();
        let cookies = cookies.clone();
        async move { fetch_formats_for_url(&kids, &cfg, &page_url, cookies.as_deref()).await }
    })
    .await
}

/// The sampling orchestration with an injected per-page probe: skip rules,
/// semaphore-bounded concurrency and the all-probes-failed guard, testable
/// without spawning yt-dlp.
async fn enrich_with_probe<F, Fut>(meta: &mut VideoMeta, probe: F) -> AppResult<()>
where
    F: Fn(String) -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = Option<Vec<FormatOption>>> + Send,
{
    let known_heights = distinct_heights(&meta.formats);
    if known_heights.len() >= 2 {
        return Ok(());
    }

    let page_count = meta.pages.len();
    let max_samples = if page_count <= MULTI_PAGE_FULL_PROBE_AT_MOST {
        page_count
    } else {
        MULTI_PAGE_FORMAT_SAMPLES
    };
    let mut indices = sample_page_indices(page_count as u32, max_samples);
    if !known_heights.is_empty() {
        indices.retain(|&i| i != 1);
    }
    if indices.is_empty() {
        return Ok(());
    }

    let base = if meta.webpage_url.is_empty() {
        return Ok(());
    } else {
        meta.webpage_url.clone()
    };

    let probe = std::sync::Arc::new(probe);
    let mut observed = meta.formats.clone();
    let mut handles = Vec::new();
    let attempted = indices.len();
    let sem = Arc::new(tokio::sync::Semaphore::new(4));
    for index in indices {
        let page_url = page_url_for_index(&base, index);
        let permit = Arc::clone(&sem);
        let probe = Arc::clone(&probe);
        handles.push(tokio::spawn(async move {
            let _permit = permit.acquire_owned().await.ok()?;
            let formats = probe(page_url.clone()).await;
            Some((index, page_url, formats))
        }));
    }

    let mut failed = 0usize;
    for handle in handles {
        match handle.await {
            Ok(Some((_, _, Some(formats)))) => observed.extend(formats),
            Ok(Some((index, page_url, None))) => {
                failed += 1;
                tracing::warn!(
                    target: "core",
                    "resolve: format probe failed for page {index} ({})",
                    crate::activity_log::clean_log_message(&page_url)
                );
            }
            Ok(None) | Err(_) => {
                failed += 1;
                tracing::warn!(target: "core", "resolve: format probe task failed");
            }
        }
    }
    if failed > 0 {
        tracing::warn!(
            target: "core",
            "resolve: {failed} multi-P format probe(s) failed; quality list may be incomplete"
        );
    }

    let observed_len = observed.len();
    meta.formats = finalize_formats_for_pages(observed, meta.pages.len());
    if let Some(e) = all_probes_failed_error(observed_len, failed, attempted) {
        return Err(e);
    }
    Ok(())
}

/// Hard ceiling for one-shot metadata yt-dlp runs. The main download path
/// is user-cancellable and swept on exit; a metadata spawn used to be
/// neither — a network sink could park it forever, and quitting leaked it.
/// Set so a full multi-P `-J` (which extracts playurls for every part; a
/// 100+ part anthology can legitimately take minutes) does not fail
/// near-deterministically — a slow success beats a guaranteed timeout.
pub(crate) const METADATA_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(180);
/// Light one-shot runs: per-part format sampling and flat space listings,
/// where one request answers the whole call.
pub(crate) const SAMPLE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
/// Bound on the final `wait()` after both pipes hit EOF: a child that closed
/// its output but keeps hanging would otherwise park the request forever.
pub(crate) const WAIT_EXIT_GRACE: std::time::Duration = std::time::Duration::from_secs(10);

/// One-shot metadata run with the download path's lifecycle guarantees:
/// registered in the child registry (so the exit sweep kills it instead of
/// leaking it past quit), kill_on_drop, its own process group, and a hard
/// timeout that kills the whole tree. Mirrors `download`'s spawn → take
/// pipes → register → drain → reclaim → wait dance; reclaiming matters so
/// `wait` can report the real status while the registry stays the kill
/// surface in between.
pub(crate) async fn run_registered_output(
    children: &DownloadChildren,
    purpose: &str,
    mut cmd: Command,
    timeout: std::time::Duration,
    wait_grace: std::time::Duration,
) -> AppResult<std::process::Output> {
    use tokio::io::AsyncReadExt as _;

    static META_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = META_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let key = format!("meta:{purpose}:{seq}");

    cmd.kill_on_drop(true);
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    #[cfg(unix)]
    cmd.process_group(0);

    let mut child = cmd
        .spawn()
        .map_err(|e| AppError::Message(format!("无法启动 yt-dlp: {e}")))?;
    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| AppError::Message("yt-dlp stdout unavailable".into()))?;
    let mut stderr = child
        .stderr
        .take()
        .ok_or_else(|| AppError::Message("yt-dlp stderr unavailable".into()))?;

    // Token 0: only the timeout path and the exit sweep remove this entry,
    // both by key, so no other run can ever claim it.
    register_child(children, &key, 0, child)?;

    let mut out_buf = Vec::new();
    let mut err_buf = Vec::new();
    let drained = tokio::time::timeout(timeout, async {
        let (a, b) = tokio::join!(
            stdout.read_to_end(&mut out_buf),
            stderr.read_to_end(&mut err_buf)
        );
        a.and(b)
    })
    .await;

    let mut child = take_child(children, &key, 0)
        .map_err(|e| AppError::Message(format!("元数据进程已被回收: {e}")))?;

    match drained {
        Ok(Ok(_)) => {
            let waited = tokio::time::timeout(wait_grace, child.wait()).await;
            match waited {
                Ok(status) => {
                    let status = status
                        .map_err(|e| AppError::Message(format!("等待 yt-dlp 退出失败: {e}")))?;
                    Ok(std::process::Output {
                        status,
                        stdout: out_buf,
                        stderr: err_buf,
                    })
                }
                Err(_) => {
                    // Pipes closed but the process never exited: bounded
                    // here instead of parking the request forever.
                    let _ = kill_child_process_tree(&mut child);
                    Err(AppError::Message(
                        "yt-dlp 关闭输出后未退出，已终止（请重试）".into(),
                    ))
                }
            }
        }
        Ok(Err(e)) => {
            let _ = kill_child_process_tree(&mut child);
            Err(AppError::Message(format!("读取 yt-dlp 输出失败: {e}")))
        }
        Err(_) => {
            // Stuck past the ceiling: kill the whole tree (grandchildren
            // included) before reporting — start_kill alone only reaches
            // the direct child, and relying on kill_on_drop alone would
            // leave the tree running until this handle's drop.
            let _ = kill_child_process_tree(&mut child);
            Err(AppError::Message(format!(
                "解析超时（{} 秒），请重试",
                timeout.as_secs()
            )))
        }
    }
}

/// Runs `yt-dlp -J` and returns the parsed format table JSON, if any.
async fn fetch_json_for_url(
    children: &DownloadChildren,
    cfg: &YtDlpConfig,
    url: &str,
    cookies_path: Option<&Path>,
) -> Option<serde_json::Value> {
    let mut cmd = cfg_command(cfg, cookies_path);
    cmd.arg("-J").arg("--no-playlist");
    arg_url(&mut cmd, url);

    let output = run_registered_output(children, "probe", cmd, SAMPLE_TIMEOUT, WAIT_EXIT_GRACE)
        .await
        .ok()?;
    if !output.status.success() {
        return None;
    }
    serde_json::from_slice(&output.stdout).ok()
}

async fn fetch_formats_for_url(
    children: &DownloadChildren,
    cfg: &YtDlpConfig,
    url: &str,
    cookies_path: Option<&Path>,
) -> Option<Vec<FormatOption>> {
    fetch_json_for_url(children, cfg, url, cookies_path)
        .await
        .map(|v| parse_formats(&v))
}

/// Inputs for a single yt-dlp download spawn.
pub struct DownloadRequest<'a> {
    pub cfg: &'a YtDlpConfig,
    pub job_id: &'a str,
    /// The run's registration token (the manager's runner token): the only
    /// identity under which this run may take or kill its child, and the
    /// handle a panic cleanup outside this function uses to kill the same
    /// registration. Minted once per run, so it never names two children.
    pub token: u64,
    pub url: &'a str,
    pub format_id: &'a str,
    pub audio_format: Option<&'a str>,
    pub output_template: &'a str,
    pub output_dir: &'a Path,
    pub cookies_path: Option<&'a Path>,
    pub children: &'a DownloadChildren,
    pub stop_flags: &'a StopFlags,
}

fn stop_err(kind: StopKind) -> AppError {
    AppError::Message(stop_message(kind).into())
}

/// yt-dlp names per-stream intermediates `Title.f<format-id>.<ext>`. A
/// reported product still carrying that infix is a fragment whose merge never
/// ran (an ffmpeg sidecar that cannot execute), not a finished download. The
/// infix must be the last component before the extension, so a title that
/// merely contains `.f123.` inside it is not mistaken for a fragment.
pub(crate) fn has_fragment_infix(name: &str) -> bool {
    let mut rest = name;
    while let Some(pos) = rest.find(".f") {
        let after = &rest[pos + 2..];
        let digits = after.bytes().take_while(|b| b.is_ascii_digit()).count();
        if digits > 0
            && let Some(ext) = after[digits..].strip_prefix('.')
        {
            // yt-dlp's concurrent-fragment temp keeps the stream name and
            // appends `.part-Frag<N>` (`clip.f256.mp4.part-Frag6`); the
            // fragment identity sits in the `.f<digits>.` infix before that
            // tail, so strip it before the plain-extension test. Without
            // this, a `-Frag` temp walked past every fragment guard: the
            // `.part` suffix test misses it too (soak delivered one as the
            // finished product).
            let ext = ext.split_once(".part-Frag").map_or(ext, |(head, _)| head);
            if !ext.is_empty() && !ext.contains('.') {
                return true;
            }
        }
        rest = after;
    }
    // A fragment temp whose target carries no `.f<digits>.` infix (a single
    // stream, or a `/best`-style fallback) still writes the concurrent-
    // fragment tail directly: `Title.mp4.part-Frag3`. The loop above can
    // never see it, so match the tail itself — one check here covers every
    // consumer of this predicate (product finder, unmerged verdict, coexist
    // guard). The digits requirement keeps a title that merely embeds
    // `.part-Frag` mid-name (`Foo.part-Frag6.mp4`) a product.
    if let Some((_, frag)) = name.rsplit_once(".part-Frag") {
        return !frag.is_empty() && frag.bytes().all(|b| b.is_ascii_digit());
    }
    false
}

/// True when a yt-dlp run that exited 0 clearly did not finish: the reported
/// product is a stream fragment, or it does not exist while the work dir
/// holds several media files (the audio/video pair that never got merged).
/// A user config with `-k` leaves fragments next to the merged file, so the
/// file count only counts against a run whose reported product is missing.
/// Also applied to leftovers before a retry relocates them as a finished
/// download (see `DownloadManager::run_job`).
pub(crate) fn looks_unmerged(reported: &Path, media_files: usize) -> bool {
    let name = reported
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    has_fragment_infix(&name) || (!reported.exists() && media_files >= 2)
}

/// Spawn yt-dlp to download a single video and stream progress from stdout/stderr.
pub async fn download(
    req: DownloadRequest<'_>,
    on_progress: impl Fn(ProgressUpdate) + Send,
) -> AppResult<PathBuf> {
    // Refuse to spawn a yt-dlp that failed the startup digest verification
    // (see sidecar.rs): the pins vouch for the shipped binary, and a
    // mismatch means whatever is on disk is not it.
    crate::sidecar::ensure_digest_ok(crate::sidecar::TOOL_YT_DLP)
        .map_err(crate::error::AppError::Message)?;
    let DownloadRequest {
        cfg,
        job_id,
        token,
        url,
        format_id,
        audio_format,
        output_template,
        output_dir,
        cookies_path,
        children,
        stop_flags,
    } = req;

    if !cfg.yt_dlp_path.exists() {
        return Err(AppError::Message(missing_yt_dlp_message()));
    }

    #[cfg(not(debug_assertions))]
    {
        if cfg.ffmpeg_path.is_none() {
            return Err(AppError::Message(
                "安装包缺少下载组件（ffmpeg）。请重新安装影取。".into(),
            ));
        }
    }

    let url = canonicalize_video_url(url);

    let output_spec = output_dir.join(output_template);
    let mut plan = download_format_plan(format_id, audio_format);
    // Audio tiers from the playurl path are `bestaudio[abr<=N]` caps derived
    // from playurl bandwidths, but yt-dlp resolves them against its own format
    // table at download time. If that table lacks a matching stream the cap
    // falls through to `bestaudio` and the user silently gets the highest tier
    // under a low-tier label. Pin the cap to the exact format id yt-dlp
    // reports whenever possible so the tier label matches reality.
    let wants_flac = audio_format == Some("flac");
    if plan.extract_audio.is_some()
        && (audio_tier_cap(format_id).is_some() || wants_flac)
        && let Some(json) = fetch_json_for_url(children, cfg, &url, cookies_path).await
    {
        if wants_flac {
            // Never upsample a lossy source into a "lossless" FLAC.
            match best_flac_audio_format(&json) {
                Some((exact, _)) => plan.selector = format!("{exact}/bestaudio"),
                None => {
                    return Err(AppError::Message(
                        "该视频没有 Hi-Res 无损音源，无法下载 FLAC".into(),
                    ));
                }
            }
        } else if let Some(cap) = audio_tier_cap(format_id) {
            match best_audio_format_under(&json, cap) {
                Some((exact, _)) => plan.selector = format!("{exact}/bestaudio"),
                None => tracing::warn!(
                    target: "core",
                    "download: 音频档位 {format_id} 在 yt-dlp 格式表中无匹配流，可能回退到更高音质"
                ),
            }
        }
    }
    let mut cmd = cfg_command(cfg, cookies_path);
    cmd.arg("-f").arg(&plan.selector);
    // Bilibili DASH selectors (vh height caps, exact single-P bands, multi-P
    // codec options) all resolve through bestvideo[...]; sort by resolution then
    // bitrate so the default download stays on the highest-bitrate stream.
    // Numeric yt-dlp ids and other platforms keep yt-dlp's default ordering.
    if plan.selector.starts_with("bestvideo[") {
        cmd.arg("--format-sort").arg("res,tbr");
    }
    if let Some(fmt) = plan.extract_audio.as_deref() {
        cmd.arg("-x").arg("--audio-format").arg(fmt);
    }
    cmd
        .arg("-o")
        .arg(&output_spec)
        .arg("--no-playlist")
        .arg("--newline")
        .arg("--progress")
        // Emit one JSON object per progress tick (public fields under `progress`).
        .arg("--progress-template")
        .arg("download:%(progress)j")
        // Prefer UTF-8 so non-ASCII titles don't garble `--print` paths on Windows.
        .arg("--encoding")
        .arg("utf-8")
        .arg("--print")
        .arg("after_move:filepath");

    arg_url(&mut cmd, &url);
    cmd.stdout(Stdio::piped());
    cmd.stderr(Stdio::piped());
    cmd.kill_on_drop(true);
    // Own process group (pgid = child pid): the PyInstaller-built yt-dlp runs
    // as a bootloader parent plus a python child, with ffmpeg as a grandchild;
    // signalling the group is the only way to stop the whole tree on unix.
    #[cfg(unix)]
    cmd.process_group(0);

    let mut child = cmd
        .spawn()
        .map_err(|e| AppError::Message(format!("无法启动 yt-dlp: {e}")))?;

    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| AppError::Message("yt-dlp stdout unavailable".into()))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| AppError::Message("yt-dlp stderr unavailable".into()))?;

    register_child(children, job_id, token, child)?;

    // A stop may have raced before the child was registered; honor it now.
    if let Some(kind) = stop_kind_of(stop_flags, job_id) {
        kill_registered_child(children, job_id, token).await;
        return Err(stop_err(kind));
    }

    let mut stdout_lines = BufReader::new(stdout).lines();
    let mut stderr_lines = BufReader::new(stderr).lines();
    let mut final_path: Option<PathBuf> = None;
    let mut stderr_tail = String::new();
    let mut stdout_done = false;
    let mut stderr_done = false;

    loop {
        if stdout_done && stderr_done {
            break;
        }
        tokio::select! {
            _ = tokio::time::sleep(std::time::Duration::from_millis(200)) => {
                if let Some(kind) = stop_kind_of(stop_flags, job_id) {
                    kill_registered_child(children, job_id, token).await;
                    return Err(stop_err(kind));
                }
            }
            line = stdout_lines.next_line(), if !stdout_done => {
                match line {
                    Ok(Some(line)) => {
                        // JSON template + legacy text progress both appear on stdout when piped.
                        if let Some(update) = parse_progress_update(&line) {
                            on_progress(update);
                        } else if !is_ytdlp_status_line(&line) {
                            let trimmed = line.trim();
                            if !trimmed.is_empty() {
                                final_path = Some(PathBuf::from(trimmed));
                            }
                        }
                    }
                    Ok(None) => stdout_done = true,
                    Err(e) => {
                        // An output-read error still has to stop the whole
                        // tree: dropping just the direct child would leave the
                        // PyInstaller second stage running.
                        kill_registered_child(children, job_id, token).await;
                        return Err(AppError::Message(format!("读取 yt-dlp 输出失败: {e}")));
                    }
                }
            }
            line = stderr_lines.next_line(), if !stderr_done => {
                match line {
                    Ok(Some(line)) => {
                        // Legacy only: avoid double-firing when JSON also lands on stderr.
                        if let Some(percent) = parse_progress_line(&line) {
                            on_progress(ProgressUpdate {
                                percent,
                                ..Default::default()
                            });
                        }
                        trim_stderr_tail(&mut stderr_tail, 4096);
                        stderr_tail.push_str(&line);
                        stderr_tail.push('\n');
                    }
                    Ok(None) => stderr_done = true,
                    Err(e) => {
                        kill_registered_child(children, job_id, token).await;
                        return Err(AppError::Message(format!("读取 yt-dlp 进度失败: {e}")));
                    }
                }
            }
        }
    }

    let mut child = take_child(children, job_id, token)?;
    let status = child
        .wait()
        .await
        .map_err(|e| AppError::Message(format!("等待 yt-dlp 结束失败: {e}")))?;

    if !status.success() {
        let detail = stderr_tail.trim();
        let msg = if detail.is_empty() {
            "yt-dlp 下载失败".to_string()
        } else {
            format!("yt-dlp 下载失败: {detail}")
        };
        return Err(AppError::Message(msg));
    }

    let final_path = final_path.ok_or_else(|| AppError::Message("yt-dlp 未返回输出路径".into()))?;

    // An exit code of 0 can still hide a degraded run: this is where
    // "ffmpeg is not installed, the streams will not be merged" lands, and it
    // used to be discarded along with the rest of stderr.
    let notable = notable_stderr_lines(&stderr_tail, 5);
    if !notable.is_empty() {
        tracing::warn!(
            target: "core",
            "download: yt-dlp 报告告警 {job_id}：{}",
            notable.join(" | ")
        );
    }

    // A merge that never ran still exits 0 and prints a fragment path; the
    // job must fail loudly instead of delivering an audio-only or video-only
    // file as the finished download.
    let media_files = crate::fsutil::count_media_files(output_dir);
    if looks_unmerged(&final_path, media_files) {
        tracing::warn!(
            target: "core",
            "download: 未合成，拒绝交付 {job_id}：回报 {}，媒体文件 {media_files} 个，ffmpeg {}",
            final_path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
            cfg.ffmpeg_path
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "无".to_string())
        );
        return Err(AppError::Message(
            "音视频流未合成完整文件（下载组件异常）。请重新安装影取后重试。".into(),
        ));
    }

    Ok(final_path)
}

/// A registered yt-dlp process and the token of the run that registered it. The
/// registry is keyed by job id, so a resumed run overwrites the entry its
/// predecessor left behind; only the token tells whose process is whose, and a
/// superseded run that wakes up in a synchronous stretch (where `abort()` cannot
/// reach it) must not adopt — and then kill on drop — its successor's child.
/// The token is the run's runner token, so a cleanup that runs outside this
/// module (the manager's panic path) can kill the same registration by it.
pub struct RegisteredChild {
    pub(crate) token: u64,
    pub(crate) child: tokio::process::Child,
}

pub struct ChildRegistry {
    map: Mutex<HashMap<String, RegisteredChild>>,
    sealed: std::sync::atomic::AtomicBool,
}

impl ChildRegistry {
    pub(crate) fn new() -> Self {
        Self {
            map: Mutex::new(HashMap::new()),
            sealed: std::sync::atomic::AtomicBool::new(false),
        }
    }

    /// Same shape as `Mutex::lock`, so every call site reads unchanged.
    pub(crate) fn lock(
        &self,
    ) -> std::sync::LockResult<std::sync::MutexGuard<'_, HashMap<String, RegisteredChild>>> {
        self.map.lock()
    }

    /// Sealed by the exit teardown before it sweeps. A child registered in
    /// the window between the sweep's snapshot and process end is invisible
    /// to the sweep, so registration itself has to kill it.
    pub(crate) fn seal_for_exit(&self) {
        self.sealed.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    pub(crate) fn is_sealed(&self) -> bool {
        self.sealed.load(std::sync::atomic::Ordering::SeqCst)
    }
}

pub type DownloadChildren = Arc<ChildRegistry>;

/// Register the child this run just spawned under the run's own token. The
/// caller supplies the token (its runner token) so a cleanup that runs where
/// this future cannot — the manager's panic path — can kill exactly this
/// registration and nothing a successor registered under the same job id.
///
/// A sealed registry refuses the registration and kills the child on the
/// spot: the exit sweep's snapshot cannot see a child spawned after it was
/// taken, and nothing else would ever reap it.
pub(crate) fn register_child(
    children: &DownloadChildren,
    job_id: &str,
    token: u64,
    mut child: tokio::process::Child,
) -> AppResult<()> {
    let mut guard = children
        .lock()
        .map_err(|e| AppError::Message(format!("download registry lock poisoned: {e}")))?;
    if children.is_sealed() {
        drop(guard);
        let _ = kill_child_process_tree(&mut child);
        return Err(AppError::Message("应用正在退出，下载已停止".into()));
    }
    guard.insert(job_id.to_string(), RegisteredChild { token, child });
    Ok(())
}

/// Kill every in-flight resolve child registration — the whole `meta:*`
/// family that `run_registered_output` registers (`meta:resolve:{seq}` full
/// parses and `meta:probe:{seq}` page samplings). Called when a new resolve
/// supersedes the in-flight one: the full yt-dlp parse is the most expensive
/// call in the app, and letting a superseded request run to completion burns
/// CPU/bandwidth for a result whose consumer is already gone. Token is
/// always 0 for these registrations.
pub(crate) async fn kill_stale_resolves(children: &DownloadChildren) -> usize {
    let victims: Vec<RegisteredChild> = {
        // Poison recovery, same rule as kill_download: a panicked writer must
        // not leave a superseded parse running.
        let mut guard = match children.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        let keys: Vec<String> = guard
            .keys()
            .filter(|k| k.starts_with("meta:"))
            .cloned()
            .collect();
        keys.into_iter().filter_map(|k| guard.remove(&k)).collect()
    };
    let killed = victims.len();
    for entry in victims {
        kill_entry_async(entry).await;
    }
    killed
}

/// Kill and unregister the child this run registered — same ownership rule as
/// `take_child`, so a run that reacts to a stop cannot kill a process its
/// successor registered meanwhile.
pub(crate) async fn kill_registered_child(
    children: &DownloadChildren,
    job_id: &str,
    token: u64,
) -> bool {
    let entry = {
        // Poison recovery, same rule as kill_download: refusing on a poisoned
        // lock would leave the child alive with nothing left to reap it.
        let mut guard = match children.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        if guard.get(job_id).map(|entry| entry.token) != Some(token) {
            return false;
        }
        guard.remove(job_id)
    };
    if let Some(entry) = entry {
        kill_entry_async(entry).await;
        return true;
    }
    false
}

/// Take back the child this run registered. An entry another run registered
/// under the same job id stays put: dropping an adopted child would kill it
/// (`kill_on_drop`), tearing down a healthy resumed download.
fn take_child(
    children: &DownloadChildren,
    job_id: &str,
    token: u64,
) -> AppResult<tokio::process::Child> {
    let mut guard = children
        .lock()
        .map_err(|e| AppError::Message(format!("download registry lock poisoned: {e}")))?;
    match guard.get(job_id) {
        Some(entry) if entry.token == token => Ok(guard
            .remove(job_id)
            .expect("the entry was just observed")
            .child),
        _ => Err(AppError::Message("yt-dlp 进程已结束".into())),
    }
}

/// Outcome of killing a job's process tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KillOutcome {
    /// No live child was registered for the job.
    NoChild,
    /// The whole tree is confirmed dead (Windows: `taskkill /T` succeeded;
    /// Unix: the group SIGKILL landed).
    TreeConfirmed,
    /// Only the direct child could be signalled (the `start_kill` fallback);
    /// grandchildren may survive it.
    DirectChildOnly,
}

/// Kill and unregister whatever child is registered for this job. Async so the
/// Windows `taskkill` spawn-wait never parks the caller's thread (an async
/// command's worker during cancel/pause, or a runner's task). The registry lock
/// is released before the kill: a std mutex guard must not live across the await.
pub async fn kill_download(children: &DownloadChildren, job_id: &str) -> KillOutcome {
    let entry = {
        // Poison recovery, same rule as kill_download_blocking: a panicked
        // writer must not hide a live child behind "NoChild" — cancel treats
        // NoChild as "nothing is writing" and wipes the work dir under it.
        let mut guard = match children.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        guard.remove(job_id)
    };
    match entry {
        Some(entry) => {
            if kill_entry_async(entry).await {
                KillOutcome::TreeConfirmed
            } else {
                KillOutcome::DirectChildOnly
            }
        }
        None => KillOutcome::NoChild,
    }
}

/// Blocking variant of `kill_download` for the exit teardown: it runs on the
/// main thread with no async runtime to await on, and must not leave the
/// process tree behind.
pub fn kill_download_blocking(children: &DownloadChildren, job_id: &str) -> bool {
    let entry = {
        // Same recovery as the exit sweep's snapshot: a poisoned lock must
        // not leave a live child registered and unreaped.
        let mut guard = match children.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        guard.remove(job_id)
    };
    if let Some(mut entry) = entry {
        let _ = kill_child_process_tree(&mut entry.child);
        return true;
    }
    false
}

/// Kill one registered child's whole process tree off the registry lock. On
/// Windows the kill blocks on `taskkill`, so it runs on the blocking pool; the
/// Unix group SIGKILL is fire-and-forget and runs inline. Returns whether the
/// whole tree is confirmed dead.
async fn kill_entry_async(mut entry: RegisteredChild) -> bool {
    #[cfg(windows)]
    {
        tokio::task::spawn_blocking(move || kill_child_process_tree(&mut entry.child))
            .await
            .unwrap_or(false)
    }
    #[cfg(unix)]
    {
        kill_child_process_tree(&mut entry.child)
    }
}

/// Terminate yt-dlp and any children (e.g. ffmpeg), reporting whether the
/// whole tree is confirmed dead. On Windows `Child::start_kill` only kills
/// the root process and leaves downloads running in the tree.
fn kill_child_process_tree(child: &mut tokio::process::Child) -> bool {
    if let Some(pid) = child.id() {
        #[cfg(windows)]
        {
            if taskkill_tree(pid) {
                return true;
            }
        }
        #[cfg(unix)]
        {
            // The child is a process-group leader (spawned with process_group(0)):
            // SIGKILL to -pgid reaches the PyInstaller second stage and ffmpeg.
            // Only a confirmed group kill returns true; a failed one (e.g. a sandbox
            // denying negative-pid signals) falls through so the direct child is
            // still signalled instead of reporting a kill that never landed.
            // SAFETY: kill(2) with a negative pid targets the group; the group
            // belongs to the child we spawned, never to this process.
            if unsafe { libc::kill(-(pid as i32), libc::SIGKILL) } == 0 {
                return true;
            }
        }
    }
    let _ = child.start_kill();
    false
}

/// `taskkill /PID <pid> /T /F` from the absolute System32 path: a bare
/// "taskkill" resolves through PATH, where a planted executable would run
/// with this app's privileges. Any failure — missing SystemRoot, spawn
/// error, non-zero exit — returns false so the caller falls back to
/// `start_kill` on the direct child instead of assuming the tree died.
#[cfg(windows)]
fn taskkill_tree(pid: u32) -> bool {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let Some(system_root) = std::env::var_os("SystemRoot") else {
        return false;
    };
    let taskkill = std::path::Path::new(&system_root)
        .join("System32")
        .join("taskkill.exe");
    std::process::Command::new(taskkill)
        .args(["/PID", &pid.to_string(), "/T", "/F"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn command_args(cmd: &Command) -> Vec<String> {
        cmd.as_std()
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect()
    }

    /// yt-dlp reads a config file from `~/.config/yt-dlp/config`,
    /// `/etc/yt-dlp.conf`, the portable location beside the binary and the
    /// process CWD, and merges any `--exec` / `--paths` / `--output` it finds
    /// into the run. Any process running as the same user can plant one, so
    /// every invocation has to opt out. Confirmed against the pinned
    /// 2026.08.19 build: a `yt-dlp.conf` in the CWD was honoured without it.
    #[test]
    fn every_invocation_ignores_ambient_yt_dlp_configuration() {
        let direct = base_command(Path::new("/nonexistent/yt-dlp"), None);
        let via_cfg = cfg_command(
            &YtDlpConfig {
                yt_dlp_path: PathBuf::from("/nonexistent/yt-dlp"),
                ffmpeg_path: None,
            },
            None,
        );
        for (label, cmd) in [("base_command", direct), ("cfg_command", via_cfg)] {
            let args = command_args(&cmd);
            for flag in ["--ignore-config", "--no-plugin-dirs"] {
                assert!(args.contains(&flag.to_string()), "{label}: {args:?}");
            }
        }
    }

    /// The URL arrives from the frontend. Without `--` a value starting with
    /// `-` is read as an option: `yt-dlp -J "--version"` prints the version
    /// and exits 0.
    #[test]
    fn arg_url_ends_option_parsing_before_the_url() {
        let mut cmd = Command::new("yt-dlp");
        arg_url(&mut cmd, "--version");
        assert_eq!(command_args(&cmd), ["--", "--version"]);
    }

    #[test]
    fn parses_percent_progress() {
        let line = "[download]  45.3% of  10.00MiB at  1.00MiB/s ETA 00:05";
        assert_eq!(parse_progress_line(line), Some(45.3));
        assert_eq!(
            parse_progress_update(line),
            Some(ProgressUpdate {
                percent: 45.3,
                ..Default::default()
            })
        );
    }

    #[test]
    fn parses_complete_progress() {
        let line = "[download] 100% of  10.00MiB in 00:10";
        assert_eq!(parse_progress_line(line), Some(100.0));
    }

    #[test]
    fn ignores_non_download_lines() {
        assert_eq!(parse_progress_line("[info] downloading"), None);
        assert_eq!(parse_progress_update("[info] downloading"), None);
    }

    #[test]
    fn parses_json_progress() {
        let line = r#"{"status":"downloading","downloaded_bytes":4530000,"total_bytes":10000000,"speed":1048576.0,"eta":5.2}"#;
        let update = parse_progress_update(line).expect("json progress");
        assert!((update.percent - 45.3).abs() < 0.01);
        assert_eq!(update.speed, Some(1048576.0));
        assert_eq!(update.eta, Some(5));
        assert_eq!(update.downloaded_bytes, Some(4_530_000));
        assert_eq!(update.total_bytes, Some(10_000_000));
    }

    #[test]
    fn parses_finished_json_progress_as_100() {
        let line = r#"{"status":"finished","downloaded_bytes":1000,"total_bytes":1000,"speed":null,"eta":null}"#;
        let update = parse_progress_update(line).expect("finished");
        assert_eq!(update.percent, 100.0);
        assert_eq!(update.speed, None);
        assert_eq!(update.eta, None);
    }

    #[test]
    fn parses_json_progress_with_total_bytes_estimate() {
        let line = r#"{"status":"downloading","downloaded_bytes":2500,"total_bytes":null,"total_bytes_estimate":10000,"speed":100.0,"eta":75}"#;
        let update = parse_progress_update(line).expect("estimate");
        assert_eq!(update.percent, 25.0);
        assert_eq!(update.total_bytes, Some(10_000));
        assert_eq!(update.eta, Some(75));
    }

    #[test]
    fn parses_json_progress_with_percent_only() {
        let line = r#"{"status":"downloading","_percent":12.5,"speed":null,"eta":null}"#;
        let update = parse_progress_update(line).expect("_percent");
        assert_eq!(update.percent, 12.5);
        assert_eq!(update.downloaded_bytes, None);
        assert_eq!(update.total_bytes, None);
    }

    #[test]
    fn ignores_malformed_json_progress() {
        assert_eq!(parse_progress_update("{not-json"), None);
        assert_eq!(
            parse_progress_update(r#"{"status":"downloading","speed":1.0}"#),
            None
        );
    }

    #[test]
    fn status_line_detection_keeps_filepath_print() {
        assert!(is_ytdlp_status_line(
            "[download]  12.5% of   10.00MiB at    1.00MiB/s ETA 00:08"
        ));
        assert!(is_ytdlp_status_line(
            "[Merger] Merging formats into \"a.mp4\""
        ));
        assert!(is_ytdlp_status_line(
            r#"{"status":"downloading","downloaded_bytes":1,"total_bytes":10}"#
        ));
        assert!(!is_ytdlp_status_line("virtual/out/video.mp4"));
    }

    #[test]
    fn maps_minimal_json() {
        let v = serde_json::json!({
            "id": "BV1xx",
            "title": "demo",
            "uploader": "up",
            "thumbnail": "https://example.com/t.jpg",
            "webpage_url": "https://www.bilibili.com/video/BV1xx",
            "formats": [
                {"format_id": "80", "format_note": "1080P", "height": 1080, "fps": 30}
            ]
        });
        let meta = video_meta_from_yt_dlp_json(&v).unwrap();
        assert_eq!(meta.id, "BV1xx");
        assert_eq!(meta.platform, "bilibili");
        assert!(!meta.formats.is_empty());
        assert_eq!(meta.formats[0].format_id, "80");
        assert_eq!(meta.formats[0].label, "1080p");
    }

    #[test]
    fn format_labels_distinguish_codec_and_bitrate() {
        let v = serde_json::json!({
            "id": "BV1xx",
            "title": "demo",
            "webpage_url": "https://www.bilibili.com/video/BV1xx",
            "formats": [
                {"format_id": "80", "height": 1080, "fps": 30, "vcodec": "avc1.640032", "tbr": 2500.4},
                {"format_id": "112", "height": 1080, "fps": 30, "vcodec": "hev1.1.6.L120.90", "tbr": 1800.0},
                {"format_id": "116", "height": 1080, "fps": 60, "vcodec": "avc1.640032", "tbr": 4000.0}
            ]
        });
        let meta = video_meta_from_yt_dlp_json(&v).unwrap();
        // Same height: highest tbr first (default pick = formats[0]).
        assert_eq!(meta.formats[0].format_id, "116");
        assert_eq!(meta.formats[0].label, "1080p60 · AVC · 4000kbps");
        assert_eq!(meta.formats[0].tbr, Some(4000.0));
        assert_eq!(meta.formats[1].label, "1080p · AVC · 2500kbps");
        assert_eq!(meta.formats[2].label, "1080p · HEVC · 1800kbps");
    }

    #[test]
    fn formats_sorted_by_height_then_bitrate_desc() {
        let v = serde_json::json!({
            "id": "BV1xx",
            "title": "demo",
            "webpage_url": "https://www.bilibili.com/video/BV1xx",
            "formats": [
                {"format_id": "a", "height": 1080, "fps": 30, "vcodec": "avc1", "tbr": 4441.0},
                {"format_id": "b", "height": 720, "fps": 30, "vcodec": "avc1", "tbr": 9000.0},
                {"format_id": "c", "height": 1080, "fps": 30, "vcodec": "avc1", "tbr": 7706.0}
            ]
        });
        let meta = video_meta_from_yt_dlp_json(&v).unwrap();
        assert_eq!(meta.formats[0].format_id, "c");
        assert_eq!(meta.formats[1].format_id, "a");
        assert_eq!(meta.formats[2].format_id, "b");
    }

    #[test]
    fn default_single_page_when_no_entries() {
        let v = serde_json::json!({
            "id": "BV1xx",
            "title": "demo",
            "webpage_url": "https://www.bilibili.com/video/BV1xx",
            "formats": []
        });
        let meta = video_meta_from_yt_dlp_json(&v).unwrap();
        assert_eq!(meta.pages.len(), 1);
        assert_eq!(meta.pages[0].index, 1);
        assert_eq!(meta.pages[0].page_id, "BV1xx");
    }

    #[test]
    fn maps_multi_entry_playlist_with_one_based_indexes() {
        let v = serde_json::json!({
            "id": "BV1xx",
            "title": "合集",
            "webpage_url": "https://www.bilibili.com/video/BV1xx",
            "formats": [],
            "entries": [
                {
                    "id": "BV1xx",
                    "title": "P1 开场",
                    "playlist_index": 1,
                    "webpage_url": "https://www.bilibili.com/video/BV1xx?p=1",
                    "thumbnail": "https://example.com/p1.jpg",
                    "formats": [
                        {"format_id": "80", "format_note": "1080P", "height": 1080, "fps": 30, "vcodec": "avc1"},
                        {"format_id": "30280", "format_note": "audio", "height": null, "vcodec": "none", "acodec": "mp4a"}
                    ]
                },
                {
                    "id": "BV1xx",
                    "title": "P2 正片",
                    "playlist_index": 2,
                    "webpage_url": "https://www.bilibili.com/video/BV1xx?p=2",
                    "formats": [
                        {"format_id": "64", "format_note": "720P", "height": 720, "fps": 30, "vcodec": "avc1"}
                    ]
                }
            ]
        });
        let meta = video_meta_from_yt_dlp_json(&v).unwrap();
        assert_eq!(meta.pages.len(), 2);
        assert_eq!(meta.pages[0].index, 1);
        assert_eq!(meta.pages[0].title, "P1 开场");
        assert_eq!(meta.pages[1].index, 2);
        assert_eq!(
            meta.thumbnail.as_deref(),
            Some("https://example.com/p1.jpg")
        );
        let ids: Vec<_> = meta.formats.iter().map(|f| f.format_id.as_str()).collect();
        assert_eq!(ids, vec!["vh1080", "vh720"]);
        assert!(meta.formats[0].label.starts_with("1080p"));
    }

    #[test]
    fn multi_page_unions_heights_from_all_entries() {
        let v = serde_json::json!({
            "id": "BV1xx",
            "title": "合集",
            "webpage_url": "https://www.bilibili.com/video/BV1xx",
            "formats": [],
            "entries": [
                {
                    "id": "BV1xx_p1",
                    "title": "P1",
                    "playlist_index": 1,
                    "formats": [
                        {"format_id": "30032", "height": 480, "fps": 30, "vcodec": "avc1", "tbr": 300.0}
                    ]
                },
                {
                    "id": "BV1xx_p2",
                    "title": "P2",
                    "playlist_index": 2,
                    "formats": [
                        {"format_id": "30112", "height": 1080, "fps": 30, "vcodec": "avc1", "tbr": 2000.0},
                        {"format_id": "30116", "height": 2160, "fps": 60, "vcodec": "avc1", "tbr": 8000.0}
                    ]
                }
            ]
        });
        let meta = video_meta_from_yt_dlp_json(&v).unwrap();
        let ids: Vec<_> = meta.formats.iter().map(|f| f.format_id.as_str()).collect();
        assert_eq!(ids, vec!["vh2160", "vh1080", "vh480"]);
        assert_eq!(meta.formats[0].label, "2160p60");
    }

    #[test]
    fn finalize_keeps_rich_playurl_selectors_on_multi_page() {
        let rich = vec![
            FormatOption {
                format_id: "bestvideo[height=1080][vcodec^=avc1]+bestaudio/bestvideo[height=1080]+bestaudio/best".into(),
                label: "1080p · avc1.640033".into(),
                height: Some(1080),
                fps: Some(24),
                tbr: Some(800.0),
                hires: false,
            },
            FormatOption {
                format_id: "bestvideo[height=720][vcodec^=avc1]+bestaudio/bestvideo[height=720]+bestaudio/best".into(),
                label: "720p · avc1.640033".into(),
                height: Some(720),
                fps: Some(24),
                tbr: Some(400.0),
                hires: false,
            },
        ];
        assert_eq!(finalize_formats_for_pages(rich, 2).len(), 2);

        let raw = vec![FormatOption {
            format_id: "30112".into(),
            label: "1080p".into(),
            height: Some(1080),
            fps: Some(30),
            tbr: Some(2000.0),
            hires: false,
        }];
        assert_eq!(finalize_formats_for_pages(raw, 2)[0].format_id, "vh1080");
    }

    #[test]
    fn sample_page_indices_includes_ends_and_respects_cap() {
        assert_eq!(sample_page_indices(3, 8), vec![1, 2, 3]);
        assert_eq!(sample_page_indices(9, 9), (1..=9).collect::<Vec<_>>());
        assert_eq!(sample_page_indices(9, 16), (1..=9).collect::<Vec<_>>());
        let sampled = sample_page_indices(200, 8);
        assert_eq!(sampled.first(), Some(&1));
        assert_eq!(sampled.last(), Some(&200));
        assert!(sampled.len() <= 8);
    }

    #[test]
    fn page_index_falls_back_to_webpage_url_query() {
        let v = serde_json::json!({
            "id": "BV1xx",
            "title": "合集",
            "webpage_url": "https://www.bilibili.com/video/BV1xx",
            "entries": [
                {
                    "id": "a",
                    "title": "second",
                    "webpage_url": "https://www.bilibili.com/video/BV1xx?p=3"
                }
            ]
        });
        let meta = video_meta_from_yt_dlp_json(&v).unwrap();
        assert_eq!(meta.pages[0].index, 3);
    }

    #[test]
    fn filters_audio_only_formats() {
        let v = serde_json::json!({
            "id": "BV1xx",
            "title": "demo",
            "webpage_url": "https://www.bilibili.com/video/BV1xx",
            "formats": [
                {"format_id": "80", "format_note": "1080P", "height": 1080, "fps": 30, "vcodec": "avc1"},
                {"format_id": "30280", "vcodec": "none", "acodec": "mp4a", "height": null},
                {"format_id": "audio2", "acodec": "mp4a"}
            ]
        });
        let meta = video_meta_from_yt_dlp_json(&v).unwrap();
        assert_eq!(meta.formats.len(), 1);
        assert_eq!(meta.formats[0].format_id, "80");
    }

    #[test]
    fn parses_audio_only_formats_from_ytdlp_json() {
        let v = serde_json::json!({
            "id": "BV1xx",
            "title": "demo",
            "webpage_url": "https://www.bilibili.com/video/BV1xx",
            "formats": [
                {"format_id": "30216", "height": null, "vcodec": "none", "acodec": "mp4a.40.2", "abr": 66.0},
                {"format_id": "30280", "height": null, "vcodec": "none", "acodec": "mp4a.40.2", "abr": 192.0},
                {"format_id": "30251", "height": null, "vcodec": "none", "acodec": "flac", "abr": 1011.0}
            ]
        });
        let meta = video_meta_from_yt_dlp_json(&v).unwrap();
        assert_eq!(meta.audio_formats.len(), 3);
        assert!(meta.audio_formats[0].label.contains("Hi-Res"));
        assert_eq!(meta.audio_formats[1].format_id, "bestaudio[abr<=192]");
    }

    #[test]
    fn audio_only_formats_dedupe_same_codec_and_bitrate() {
        let v = serde_json::json!({
            "id": "BV1xx",
            "title": "demo",
            "webpage_url": "https://www.bilibili.com/video/BV1xx",
            "formats": [
                {"format_id": "30280", "height": null, "vcodec": "none", "acodec": "mp4a.40.2", "abr": 192.0},
                {"format_id": "30280-dup", "height": null, "vcodec": "none", "acodec": "mp4a.40.2", "abr": 192.0},
                {"format_id": "30216", "height": null, "vcodec": "none", "acodec": "mp4a.40.2", "abr": 66.0}
            ]
        });
        let meta = video_meta_from_yt_dlp_json(&v).unwrap();
        assert_eq!(meta.audio_formats.len(), 2);
        assert_eq!(meta.audio_formats[0].format_id, "bestaudio[abr<=192]");
        assert_eq!(meta.audio_formats[1].format_id, "bestaudio[abr<=66]");
    }

    #[test]
    fn download_format_plan_keeps_audio_jobs_off_video_selector() {
        let m4a = download_format_plan("bestaudio", Some("m4a"));
        assert_eq!(m4a.selector, "bestaudio");
        assert_eq!(m4a.extract_audio.as_deref(), Some("m4a"));
        assert!(!m4a.selector.contains("bestvideo"));

        let capped = download_format_plan("bestaudio[abr<=192]", Some("mp3"));
        assert_eq!(capped.selector, "bestaudio[abr<=192]/bestaudio");
        assert_eq!(capped.extract_audio.as_deref(), Some("mp3"));

        let legacy_m4a = download_format_plan("bestaudio", None);
        assert_eq!(legacy_m4a.selector, "bestaudio");
        assert_eq!(legacy_m4a.extract_audio.as_deref(), Some("m4a"));

        let video = download_format_plan("80", None);
        assert_eq!(video.selector, dash_format_selector("80"));
        assert!(video.extract_audio.is_none());
    }

    #[test]
    fn audio_tier_cap_parses_only_capped_audio_selectors() {
        assert_eq!(audio_tier_cap("bestaudio[abr<=64]"), Some(64.0));
        assert_eq!(audio_tier_cap("bestaudio[abr<=192]"), Some(192.0));
        assert_eq!(audio_tier_cap("bestaudio"), None);
        assert_eq!(audio_tier_cap("30216"), None);
        assert_eq!(audio_tier_cap("bestvideo[height=1080]"), None);
    }

    #[test]
    fn best_audio_format_under_picks_highest_abr_at_or_below_cap() {
        let v = serde_json::json!({
            "formats": [
                {"format_id": "30216", "height": null, "vcodec": "none", "acodec": "mp4a.40.2", "abr": 66.6},
                {"format_id": "30280", "height": null, "vcodec": "none", "acodec": "mp4a.40.2", "abr": 192.0},
                {"format_id": "30251", "height": null, "vcodec": "none", "acodec": "flac", "abr": 1011.0},
                {"format_id": "80", "height": 1080, "vcodec": "avc1", "abr": 100.0}
            ]
        });
        // Playurl floors bandwidth/1000, so a 66.6 kbps stream matches cap 66.
        assert_eq!(best_audio_format_under(&v, 66.0).unwrap().0, "30216");
        assert_eq!(best_audio_format_under(&v, 192.0).unwrap().0, "30280");
        assert_eq!(
            best_audio_format_under(&v, 5000.0).unwrap(),
            ("30251".into(), "flac".into())
        );
        // No stream at or below the cap: nothing to pin, fall back to the cap.
        assert_eq!(best_audio_format_under(&v, 32.0), None);
        // Video-only streams are ignored even when their tbr fits the cap.
        assert!(
            best_audio_format_under(
                &serde_json::json!({
                    "formats": [{"format_id": "80", "height": 1080, "vcodec": "avc1", "abr": 64.0}]
                }),
                64.0
            )
            .is_none()
        );
    }

    #[test]
    fn best_flac_audio_format_finds_highest_abr_flac_or_none() {
        let v = serde_json::json!({
            "formats": [
                {"format_id": "30280", "height": null, "vcodec": "none", "acodec": "mp4a.40.2", "abr": 192.0},
                {"format_id": "30251", "height": null, "vcodec": "none", "acodec": "flac", "abr": 1011.0}
            ]
        });
        assert_eq!(
            best_flac_audio_format(&v).unwrap(),
            ("30251".into(), "flac".into())
        );
        // No flac stream: FLAC jobs must be refused, not upsampled.
        let lossy = serde_json::json!({
            "formats": [
                {"format_id": "30280", "height": null, "vcodec": "none", "acodec": "mp4a.40.2", "abr": 192.0}
            ]
        });
        assert_eq!(best_flac_audio_format(&lossy), None);
    }

    #[test]
    fn dash_format_selector_merges_bestaudio_with_bestvideo_fallback() {
        assert_eq!(
            dash_format_selector("80"),
            "80+bestaudio/bestvideo+bestaudio/best"
        );
        assert_eq!(
            dash_format_selector("30112"),
            "30112+bestaudio/bestvideo+bestaudio/best"
        );
        assert_eq!(dash_format_selector("80+bestaudio"), "80+bestaudio");
        assert_eq!(dash_format_selector("bestvideo/best"), "bestvideo/best");
    }

    #[test]
    fn dash_format_selector_uses_height_cap_for_vh_prefs() {
        assert_eq!(
            dash_format_selector("vh1080"),
            "bestvideo[height<=1080]+bestaudio/best"
        );
        assert_eq!(
            dash_format_selector("vh720"),
            "bestvideo[height<=720]+bestaudio/best"
        );
        assert_eq!(parse_height_format_id("vh1080"), Some(1080));
        assert_eq!(parse_height_format_id("80"), None);
    }

    #[test]
    fn detects_fragment_infixes() {
        assert!(has_fragment_infix("clip.f30016.mp4"));
        assert!(has_fragment_infix("clip.f30280.m4a"));
        assert!(has_fragment_infix("标题.f100026.mp4"));
        assert!(!has_fragment_infix("clip.mp4"));
        assert!(!has_fragment_infix("clip.f.mp4"));
        assert!(!has_fragment_infix("clip.f1a.mp4"));
        assert!(!has_fragment_infix("clip.f30016.backup.mp4"));
        // Concurrent-fragment temps: the `.f<digits>.` infix sits before the
        // `.part-Frag<N>` tail.
        assert!(has_fragment_infix("clip.f256.mp4.part-Frag6"));
        assert!(has_fragment_infix("标题.f30280.m4a.part-Frag12"));
        // ...and without an infix at all (a single stream / best fallback
        // target): the tail alone marks it a fragment.
        assert!(has_fragment_infix("Title.mp4.part-Frag3"));
        // A title that merely embeds the token mid-name stays a product.
        assert!(!has_fragment_infix("Foo.part-Frag6.mp4"));
    }

    #[test]
    fn flags_unmerged_runs() {
        let dir = tempfile::tempdir().unwrap();
        let merged = dir.path().join("clip.mp4");
        std::fs::write(&merged, b"x").unwrap();
        let missing = dir.path().join("gone.mp4");
        assert!(looks_unmerged(Path::new("clip.f30016.mp4"), 1));
        assert!(looks_unmerged(&missing, 2));
        assert!(!looks_unmerged(&missing, 1));
        assert!(!looks_unmerged(&merged, 1));
        // `-k` in a user config leaves fragments next to a finished merge.
        assert!(!looks_unmerged(&merged, 3));
    }

    #[test]
    fn keeps_only_warnings_and_errors_from_stderr() {
        let tail = "\
[download] Destination: clip.f137.mp4
[download] 100% of 12.34MiB
[Merger] Merging formats into clip.mp4
{\"status\": \"finished\"}
WARNING: You have requested merging of multiple formats but ffmpeg is not installed
[download] Destination: clip.f140.m4a";
        assert_eq!(
            notable_stderr_lines(tail, 5),
            vec![
                "WARNING: You have requested merging of multiple formats but ffmpeg is not installed"
                    .to_string()
            ]
        );
    }

    #[test]
    fn collapses_repeats_and_keeps_the_latest_lines() {
        let mut tail = String::new();
        for _ in 0..3 {
            tail.push_str("WARNING: same extractor note\n");
        }
        tail.push_str("ERROR: unable to merge\n");
        tail.push_str("WARNING: same extractor note\n");
        // The repeat collapses, and the newest lines survive the cap.
        assert_eq!(
            notable_stderr_lines(&tail, 1),
            vec!["ERROR: unable to merge".to_string()]
        );
    }

    #[test]
    fn a_quiet_run_produces_no_notable_lines() {
        assert!(notable_stderr_lines("", 5).is_empty());
        assert!(notable_stderr_lines("[download] 42% of 1MiB\n", 5).is_empty());
    }

    /// The tail cap must never cut mid multi-byte character: `String::split_off`
    /// panics on a non-boundary index, and a stderr full of Chinese titles hits
    /// exactly that. The cap keeps byte counts (threshold `2 * keep`), so the
    /// contract to pin is: the result stays a suffix-shaped buffer of at most
    /// `keep` bytes made of whole characters, even when the raw cut index is
    /// adversarial.
    #[test]
    fn stderr_tail_trim_only_cuts_at_character_boundaries() {
        // 2732 × 3-byte chars = 8196 bytes > 2 × 4096; the raw cut index
        // 8196 - 4096 = 4100 is not a char boundary (4100 % 3 == 2).
        let mut tail = "测".repeat(2732);
        assert_eq!(tail.len(), 8196);
        assert!(!tail.is_char_boundary(4100), "the cut must be adversarial");
        trim_stderr_tail(&mut tail, 4096);
        assert!(tail.len() <= 4096, "over keep: {}", tail.len());
        assert!(tail.len() >= 4096 - 3, "cut too far back: {}", tail.len());
        assert!(tail.chars().all(|c| c == '测'), "cut split a character");

        // A tail within the cap is left alone.
        let mut small = "测".repeat(2000);
        trim_stderr_tail(&mut small, 4096);
        assert_eq!(small, "测".repeat(2000));

        // ASCII-only tails cut straight to `keep` bytes.
        let mut ascii = "a".repeat(9000);
        trim_stderr_tail(&mut ascii, 4096);
        assert_eq!(ascii, "a".repeat(4096));
    }

    /// The PyInstaller yt-dlp is two processes (bootloader + python) with
    /// ffmpeg as a grandchild, so a pause must terminate the whole process
    /// group — killing only the direct child leaves the real downloader
    /// running as an orphan (the macOS bug the process_group(0) hardening
    /// fixes). This drives a fake first stage (as the real sidecar binary
    /// would run) that spawns a real child and writes a `.part` file, then
    /// asserts the pause error, the whole tree's death, and that the partial
    /// file survives the pause cleanup.
    ///
    /// Value: protects=the unix group-kill hardening and the pause path of the
    /// stop-flag poll; fails_when=process_group(0) is removed at spawn or
    /// kill_child_process_tree falls back to start_kill (the grandchild
    /// survives); why_new=no test exercises ytdlp::download or any kill path
    /// (the real sidecar is not available in tests); seam=none
    #[cfg(unix)]
    #[tokio::test]
    async fn pause_kill_terminates_the_whole_two_stage_process_tree() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("fake-yt-dlp");
        // First stage: write an in-flight `.part` file into the requested
        // output dir, start the "python child", publish its pid, then wait —
        // mirroring the bootloader/python pair the sidecar ships.
        std::fs::write(
            &script,
            "#!/bin/sh\n\
             out=\"\"\nprev=\"\"\n\
             for a in \"$@\"; do\n  if [ \"$prev\" = \"-o\" ]; then out=\"$a\"; fi\n  prev=\"$a\"\ndone\n\
             dir=$(dirname \"$out\")\n\
             : > \"$dir/demo.f30064.mp4.part\"\n\
             sleep 30 &\n\
             echo $! > \"$(dirname \"$0\")/child.pid\"\n\
             wait\n",
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

        let work_root = dir.path().join("work");
        let children: DownloadChildren = Arc::new(ChildRegistry::new());
        let stop_flags: StopFlags = Arc::new(Mutex::new(HashMap::new()));

        const JOB_ID: &str = "job-tree-kill";
        let job = crate::models::DownloadJob {
            uploader: String::new(),
            id: JOB_ID.into(),
            url: "https://www.bilibili.com/video/BV1xx".into(),
            video_id: "BV1xx".into(),
            page_index: 1,
            format_id: "80".into(),
            audio_format: None,
            title: "demo".into(),
            output_template: "%(title)s [%(id)s].%(ext)s".into(),
            status: crate::models::JobStatus::Running,
            progress: 0.0,
            error: None,
            output_path: None,
            thumbnail_url: None,
            duration_secs: None,
            file_size: None,
            created_at: None,
        };
        let downloader = Arc::new(crate::download::YtDlpDownloader::new(
            YtDlpConfig {
                yt_dlp_path: script,
                ffmpeg_path: None,
            },
            work_root.clone(),
            None,
            Arc::clone(&children),
            Arc::clone(&stop_flags),
        ));

        let handle = tokio::spawn({
            let downloader = Arc::clone(&downloader);
            async move {
                use crate::download::Downloader as _;
                downloader.run(&job, 1, Box::new(|_| {})).await
            }
        });

        // Wait until the second stage has actually started.
        let pid_file = dir.path().join("child.pid");
        let mut grandchild = None;
        for _ in 0..100 {
            if let Ok(text) = std::fs::read_to_string(&pid_file)
                && let Ok(pid) = text.trim().parse::<i32>()
            {
                grandchild = Some(pid);
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        }
        let grandchild = grandchild.expect("fake yt-dlp child should start");

        stop_flags
            .lock()
            .unwrap()
            .insert(JOB_ID.to_string(), StopKind::Pause);

        let err = tokio::time::timeout(std::time::Duration::from_secs(5), handle)
            .await
            .expect("download() must react to the pause flag")
            .expect("join the download task")
            .expect_err("a paused download returns Err");
        assert!(err.contains("用户暂停下载"), "unexpected: {err}");
        assert!(
            children.lock().unwrap().is_empty(),
            "the killed child must leave the process registry"
        );
        assert!(
            crate::fsutil::work_dir_for(&work_root, JOB_ID)
                .join("demo.f30064.mp4.part")
                .exists(),
            "the partial file must survive the pause cleanup"
        );

        // The grandchild (ffmpeg analog) must be gone too: start_kill on the
        // direct child alone would leave it running as an orphan.
        let mut dead = false;
        for _ in 0..100 {
            if unsafe { libc::kill(grandchild, 0) } != 0 {
                dead = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        }
        assert!(dead, "the grandchild process survived the pause kill");
    }

    /// A resumed run registers its child under the same job id the paused run
    /// used, so the registry entry can only be taken — or killed — by the run
    /// that registered it.
    ///
    /// Value: protects=the per-registration token checked by take_child and
    /// kill_registered_child; fails_when=either looks up by job id alone — a
    /// superseded run that wakes up in a synchronous stretch (where `abort()`
    /// cannot reach it) adopts its successor's child, and dropping it
    /// (kill_on_drop) tears down a healthy resumed download; why_new=the
    /// registry had no notion of who registered an entry; seam=none
    #[cfg(unix)]
    #[tokio::test]
    async fn a_run_only_touches_the_child_it_registered() {
        let children: DownloadChildren = Arc::new(ChildRegistry::new());
        const JOB_ID: &str = "job-registry";
        // Two run tokens, one identity per run — the shape `mint_runner_token`
        // produces for real runners (a process-wide sequence, never reused).
        const STALE: u64 = 1;
        const OWNER: u64 = 2;
        let spawn = || {
            let mut cmd = tokio::process::Command::new("sleep");
            cmd.arg("30");
            cmd.process_group(0);
            cmd.kill_on_drop(true);
            cmd.spawn().unwrap()
        };

        register_child(&children, JOB_ID, STALE, spawn()).unwrap();
        register_child(&children, JOB_ID, OWNER, spawn()).unwrap();

        let err = take_child(&children, JOB_ID, STALE)
            .unwrap_err()
            .to_string();
        assert!(err.contains("yt-dlp 进程已结束"), "unexpected: {err}");
        assert!(
            !kill_registered_child(&children, JOB_ID, STALE).await,
            "a superseded run must not kill the registered child"
        );
        assert!(
            children.lock().unwrap().contains_key(JOB_ID),
            "the successor's entry must survive both attempts"
        );

        let mut mine = take_child(&children, JOB_ID, OWNER).unwrap();
        let _ = mine.kill().await;
        assert!(children.lock().unwrap().is_empty());
    }

    /// B18: a group kill that lands reports the whole tree confirmed.
    /// B12: a superseding resolve kills every in-flight `meta:*` resolve
    /// registration (resolve and probe alike) — as a full TREE (the
    /// resolve's own children, e.g. an ffmpeg it spawned, must die too, not
    /// just the direct yt-dlp process, which kill_on_drop already handles).
    /// Unrelated registrations (downloads) stay put.
    #[cfg(unix)]
    #[tokio::test]
    async fn kill_stale_resolves_clears_only_resolve_registrations() {
        let children: DownloadChildren = Arc::new(ChildRegistry::new());

        // A shell wrapping a background grandchild: killing the direct
        // child (sh) alone leaves the grandchild alive, while the tree kill
        // takes the whole process group down. The observable difference is
        // group liveness (`kill -0 -- -<pgid>`).
        let resolve_child = tokio::process::Command::new("sh")
            .args(["-c", "sleep 30 & wait $!"])
            .process_group(0)
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let pgid = resolve_child.id().expect("pid");
        register_child(&children, "meta:resolve:1", 0, resolve_child)
            .expect("resolve registration");

        // The probe phase of the same resolve flow registers under the same
        // `meta:` family; a supersede must clear it too.
        let probe_child = tokio::process::Command::new("sleep")
            .arg("30")
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        register_child(&children, "meta:probe:1", 0, probe_child).expect("probe registration");

        let download_child = tokio::process::Command::new("sleep")
            .arg("30")
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        register_child(&children, "job-1", 7, download_child).expect("download registration");

        let killed = kill_stale_resolves(&children).await;
        assert_eq!(
            killed, 2,
            "exactly the resolve-flow registrations (resolve + probe) are killed"
        );
        assert!(
            !children.lock().unwrap().contains_key("meta:resolve:1"),
            "the superseded resolve registration must be removed"
        );
        assert!(
            !children.lock().unwrap().contains_key("meta:probe:1"),
            "the superseded probe registration must be removed too"
        );
        assert!(
            children.lock().unwrap().contains_key("job-1"),
            "an unrelated download registration must stay put"
        );
        // Give the SIGKILL a moment to take the group down; then nothing in
        // the process group may survive. pgrep -g filters by process group
        // (portable across macOS/Linux); /bin/kill -0 rejects negative pids
        // on macOS.
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        let group_alive = tokio::process::Command::new("pgrep")
            .args(["-g", &pgid.to_string()])
            .output()
            .await
            .unwrap();
        assert!(
            group_alive.stdout.is_empty(),
            "the superseded resolve's whole process group must be dead — a drop-only kill would leave the grandchild alive; pgrep -g {pgid} found: {}",
            String::from_utf8_lossy(&group_alive.stdout)
        );
    }

    /// B18: a group kill that lands reports the whole tree confirmed.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_group_kill_reports_the_tree_confirmed() {
        let mut child = tokio::process::Command::new("sleep")
            .arg("30")
            .process_group(0)
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        assert!(
            kill_child_process_tree(&mut child),
            "a landed group kill must report the tree as confirmed"
        );
        let _ = child.wait().await.unwrap();
    }

    /// B18: a reaped child has no pid, so no group exists to kill — the
    /// direct-child fallback is the only option and must report degraded.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_reaped_child_reports_the_tree_only_via_fallback() {
        let mut child = tokio::process::Command::new("sleep")
            .arg("0")
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let status = child.wait().await.unwrap();
        assert!(status.success(), "the stand-in must exit cleanly first");
        assert!(
            !kill_child_process_tree(&mut child),
            "with no pid there is no tree to confirm; only start_kill remains"
        );
    }

    /// B17: a registered metadata run returns the collected output and
    /// leaves the registry clean.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_registered_metadata_run_returns_output() {
        let children: DownloadChildren = Arc::new(ChildRegistry::new());
        let mut cmd = Command::new("printf");
        cmd.arg("meta!");
        let out = run_registered_output(
            &children,
            "test",
            cmd,
            std::time::Duration::from_secs(5),
            WAIT_EXIT_GRACE,
        )
        .await
        .unwrap();
        assert!(out.status.success());
        assert_eq!(std::str::from_utf8(&out.stdout).unwrap(), "meta!");
        assert!(children.lock().unwrap().is_empty());
    }

    /// B17: while a metadata run is alive its child sits in the registry —
    /// that is what makes the exit sweep kill it instead of leaking it.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_live_metadata_run_is_registered() {
        let children: DownloadChildren = Arc::new(ChildRegistry::new());
        let kids: DownloadChildren = Arc::clone(&children);
        let run = tokio::spawn(async move {
            let mut cmd = Command::new("sleep");
            cmd.arg("2");
            run_registered_output(
                &kids,
                "test",
                cmd,
                std::time::Duration::from_secs(10),
                WAIT_EXIT_GRACE,
            )
            .await
        });
        let mut seen = false;
        for _ in 0..100 {
            if !children.lock().unwrap().is_empty() {
                seen = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert!(seen, "the metadata child must be registered while it runs");
        run.await.unwrap().unwrap();
        assert!(children.lock().unwrap().is_empty());
    }

    /// An anthology whose `-J` carried no formats and whose every sampled
    /// probe failed must surface as an error, not a silent Ok with an empty
    /// quality list the UI renders as an undownloadable video.
    ///
    /// Value: protects=all_probes_failed_error; fails_when=the decision
    /// treats all-failed as success; why_new=probe failures were warn-only;
    /// seam=none (pure decision function)
    #[test]
    fn all_probe_failure_surfaces_as_an_error() {
        assert!(all_probes_failed_error(0, 3, 3).is_some());
        // Partial failures keep the partial list plus the existing warn.
        assert!(all_probes_failed_error(0, 2, 3).is_none());
        // -J already supplied formats: probes are additive, never fatal.
        assert!(all_probes_failed_error(2, 3, 3).is_none());
        // Nothing was attempted: not this guard's case.
        assert!(all_probes_failed_error(0, 0, 0).is_none());
    }

    /// The resolve failure message must carry only the tail of yt-dlp's
    /// stderr — the same bound the download path keeps — so a chatty -J
    /// failure cannot ship megabytes through toasts, the activity log and
    /// IPC payloads.
    ///
    /// Value: protects=resolve_failed_message's tail bound; fails_when=the
    /// full stderr is embedded; why_new=the download path bounds its tail
    /// (trim_stderr_tail) but resolve never did; seam=none
    #[test]
    fn resolve_failed_message_keeps_only_the_tail() {
        let mut noise = vec![b'x'; 512 * 1024];
        noise.extend_from_slice(b"TAIL-MARKER");
        let msg = resolve_failed_message(&noise).to_string();
        assert!(msg.len() < 8 * 1024, "got {} bytes", msg.len());
        assert!(msg.ends_with("TAIL-MARKER"), "the tail must survive");
        assert!(msg.starts_with("yt-dlp 解析失败"));
    }

    /// A child that closes both pipes but never exits parks the metadata
    /// request forever: the timeout only bounds the drain, and the wait
    /// after EOF had no bound at all. The grace kills the tree and reports.
    /// The hazard is the hung request itself — take_child removes the
    /// registry entry before the wait, so no slot is held while it hangs.
    ///
    /// Value: protects=run_registered_output's post-drain wait bound and its
    /// tree kill; fails_when=the grace is missing (the request never
    /// returns) or its kill is dropped (the tree outlives the call);
    /// why_new=existing tests cover drain-timeout and registration, never
    /// the wait-after-EOF; seam=none
    #[cfg(unix)]
    #[tokio::test]
    async fn a_child_that_closes_pipes_but_hangs_is_killed_after_the_grace() {
        let children: DownloadChildren = Arc::new(ChildRegistry::new());
        let dir = tempfile::tempdir().unwrap();
        let heartbeat = dir.path().join("heartbeat");
        // Closes both pipes, then a GRANDCHILD keeps appending: dropping the
        // handle alone kills only the direct child (kill_on_drop), so a
        // growing file after the call proves the grace arm failed to kill
        // the whole tree.
        let mut cmd = Command::new("sh");
        cmd.arg("-c").arg(format!(
            "exec 1>&- 2>&-; sh -c 'while :; do echo x >> {hb}; sleep 0.1; done' & while :; do sleep 0.1; done",
            hb = heartbeat.display()
        ));
        let started = std::time::Instant::now();
        let err = run_registered_output(
            &children,
            "test",
            cmd,
            std::time::Duration::from_secs(10),
            std::time::Duration::from_millis(300),
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("未退出"), "got: {err}");
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
        // take_child already removed the registry entry before the wait, so
        // emptiness proves nothing; the heartbeat is what pins the kill.
        let size_after = std::fs::metadata(&heartbeat).map(|m| m.len()).unwrap_or(0);
        tokio::time::sleep(std::time::Duration::from_millis(700)).await;
        let size_later = std::fs::metadata(&heartbeat).map(|m| m.len()).unwrap_or(0);
        assert_eq!(
            size_after, size_later,
            "the grace arm must kill the process tree, not just return"
        );
    }

    fn anthology(pages: u32) -> VideoMeta {
        VideoMeta {
            id: "BV1test".into(),
            title: "t".into(),
            uploader: None,
            thumbnail: None,
            duration_secs: None,
            webpage_url: "https://www.bilibili.com/video/BV1test".into(),
            pages: (1..=pages)
                .map(|i| PageItem {
                    index: i,
                    title: format!("p{i}"),
                    page_id: format!("pid{i}"),
                })
                .collect(),
            formats: vec![],
            audio_formats: vec![],
            platform: "bilibili".into(),
        }
    }

    fn probe_format(height: u32) -> FormatOption {
        FormatOption {
            format_id: format!("f{height}"),
            label: format!("{height}P"),
            height: Some(height),
            fps: None,
            tbr: None,
            hires: false,
        }
    }

    /// The sampling orchestration itself — skip rules, concurrency, the
    /// all-probes-failed guard — with an injected probe instead of a real
    /// yt-dlp spawn: #255 pinned only the pure predicate.
    ///
    /// Value: protects=enrich_with_probe's orchestration and guard wiring;
    /// fails_when=the guard is dropped (all-failed resolves Ok) or sampled
    /// formats never land; why_new=enrich had no test at all and its call
    /// site could be deleted; seam=injected probe closure
    #[tokio::test]
    async fn all_probe_failures_surface_from_the_live_enrich_path() {
        let mut meta = anthology(3);
        let err = enrich_with_probe(&mut meta, |_url: String| async {
            None::<Vec<FormatOption>>
        })
        .await
        .expect_err("all probes failing must surface, not resolve Ok");
        assert!(err.to_string().contains("清晰度列表获取失败"), "got: {err}");
    }

    #[tokio::test]
    async fn sampled_formats_land_and_partial_failures_stay_ok() {
        let mut meta = anthology(3);
        enrich_with_probe(&mut meta, |url: String| async move {
            if url.ends_with("p=1") {
                None
            } else {
                Some(vec![probe_format(if url.ends_with("p=2") {
                    480
                } else {
                    720
                })])
            }
        })
        .await
        .expect("a partial failure keeps the partial list");
        let heights: Vec<u32> = meta.formats.iter().filter_map(|f| f.height).collect();
        assert!(
            heights.contains(&480) && heights.contains(&720),
            "got: {heights:?}"
        );
    }

    /// B17: a stuck metadata run is killed at the timeout and reported,
    /// with nothing left in the registry.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_timed_out_metadata_run_is_killed_and_reported() {
        let children: DownloadChildren = Arc::new(ChildRegistry::new());
        let mut cmd = Command::new("sleep");
        cmd.arg("30");
        let err = run_registered_output(
            &children,
            "test",
            cmd,
            std::time::Duration::from_millis(150),
            WAIT_EXIT_GRACE,
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("超时"), "got: {err}");
        assert!(children.lock().unwrap().is_empty());
    }

    /// A child spawned just as the exit teardown sweeps the registry must not
    /// outlive it: the sweep's snapshot can miss a registration that lands
    /// afterwards, so the registry is sealed first and a late registration
    /// kills its own child.
    ///
    /// Value: protects=the sealed check in register_child; fails_when=a late
    /// registration is inserted after the sweep (the child survives the exit,
    /// or the map keeps an entry nothing will reap); why_new=the post-0.4.2
    /// review found the spawn→register window; seam=none
    #[cfg(unix)]
    #[tokio::test]
    async fn a_child_registered_during_exit_is_killed_and_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let started = dir.path().join("started");
        let survived = dir.path().join("survived");
        let children: DownloadChildren = Arc::new(ChildRegistry::new());
        children.seal_for_exit();

        // The markers are written by a grandchild: killing only the direct
        // child (kill_on_drop) leaves it alive, so this pins the group kill.
        // Wait until the grandchild has started, or the direct-child kill can
        // win the race against the shell even spawning it.
        let mut cmd = tokio::process::Command::new("sh");
        cmd.arg("-c")
            .arg(format!(
                "(: > {}; sleep 1; : > {}) & wait",
                started.display(),
                survived.display()
            ))
            .process_group(0)
            .kill_on_drop(true);
        let child = cmd.spawn().unwrap();
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        while !started.exists() {
            assert!(
                tokio::time::Instant::now() < deadline,
                "the test grandchild never started"
            );
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }

        let err = register_child(&children, "job-exit", 7, child)
            .unwrap_err()
            .to_string();
        assert!(err.contains("应用正在退出"), "unexpected: {err}");
        assert!(
            children.lock().unwrap().is_empty(),
            "a late registration must not enter the registry"
        );

        tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
        assert!(
            !survived.exists(),
            "the child that registered during exit must be killed"
        );
    }

    /// Shared body of the huge-multibyte-stderr tail regression. `dir` holds
    /// the payload file `stderr.txt`; `script` is the platform fake yt-dlp,
    /// which must stream that file to stderr and exit 1. The payload and the
    /// assertions live only here so the unix and Windows variants pin the same
    /// contract byte-for-byte.
    #[cfg(any(unix, windows))]
    async fn assert_huge_multibyte_stderr_tail_fails_instead_of_panicking(
        dir: &std::path::Path,
        script: &std::path::Path,
    ) {
        let payload_path = dir.join("stderr.txt");
        let mut payload = String::new();
        for _ in 0..40 {
            payload.push_str("ERROR: ");
            payload.push_str(&"测".repeat(100));
            payload.push('\n');
        }
        std::fs::write(&payload_path, &payload).unwrap();

        let work_root = dir.join("work");
        let children: DownloadChildren = Arc::new(ChildRegistry::new());
        let stop_flags: StopFlags = Arc::new(Mutex::new(HashMap::new()));

        const JOB_ID: &str = "job-stderr-tail";
        let job = crate::models::DownloadJob {
            uploader: String::new(),
            id: JOB_ID.into(),
            url: "https://www.bilibili.com/video/BV1xx".into(),
            video_id: "BV1xx".into(),
            page_index: 1,
            format_id: "80".into(),
            audio_format: None,
            title: "demo".into(),
            output_template: "%(title)s [%(id)s].%(ext)s".into(),
            status: crate::models::JobStatus::Running,
            progress: 0.0,
            error: None,
            output_path: None,
            thumbnail_url: None,
            duration_secs: None,
            file_size: None,
            created_at: None,
        };
        let downloader = crate::download::YtDlpDownloader::new(
            YtDlpConfig {
                yt_dlp_path: script.to_path_buf(),
                ffmpeg_path: None,
            },
            work_root,
            None,
            children,
            stop_flags,
        );

        let err = tokio::time::timeout(std::time::Duration::from_secs(5), async move {
            use crate::download::Downloader as _;
            downloader.run(&job, 1, Box::new(|_| {})).await
        })
        .await
        .expect("the download must not hang on a panicking tail trim")
        .expect_err("a failing yt-dlp run returns its stderr tail as the error");
        assert!(err.contains("yt-dlp 下载失败"), "unexpected error: {err}");
        // The tail keeps the newest lines: the final ERROR line (written by
        // the fake yt-dlp at the very end of a 12KB stream) must survive.
        assert!(
            err.contains("ERROR: 测测测"),
            "the trimmed tail lost the newest stderr lines: {err}"
        );
    }

    /// The stderr tail is capped with a raw byte index (`split_off(len -
    /// 4096)`), and `String::split_off` panics when that index lands mid
    /// multi-byte character. yt-dlp WARNING/ERROR lines carry Chinese titles,
    /// so a tail over 8KB whose cut misses a char boundary kills the runner
    /// task: the job silently freezes at "downloading" with no auto-recovery.
    /// Every line here is `ERROR: ` + 100 × `测` (308 bytes with the newline),
    /// so 27 accumulated lines are 8316 bytes and the next trim cuts at byte
    /// 4220 — offset 216 inside a line, the middle of a `测` — which panics
    /// unless the cut is walked to a character boundary.
    ///
    /// Value: protects=the boundary-safe stderr tail cap; fails_when=the cap
    /// cuts at a raw byte index again (the download panics and the caller
    /// joins a panicked task instead of getting an error); why_new=no test
    /// drove ytdlp::download with stderr large enough to trigger the tail
    /// trim; seam=none
    #[cfg(unix)]
    #[tokio::test]
    async fn a_huge_multibyte_stderr_tail_fails_instead_of_panicking() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("fake-yt-dlp");
        std::fs::write(
            &script,
            "#!/bin/sh\n\
             cat \"$(dirname \"$0\")/stderr.txt\" >&2\n\
             exit 1\n",
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

        assert_huge_multibyte_stderr_tail_fails_instead_of_panicking(dir.path(), &script).await;
    }

    /// Windows variant of the huge-multibyte-stderr tail regression: the same
    /// payload and the same assertions (shared helper), driven by a `.bat`
    /// fake yt-dlp so Windows CI — a primary platform — executes this e2e
    /// path instead of compiling the unix-only shell script test away. The
    /// fake `type`s the payload file to stderr and exits 1, mirroring the sh
    /// launcher byte-for-byte on stderr.
    ///
    /// Value: protects=the boundary-safe stderr tail cap on Windows CI;
    /// fails_when=the cap cuts at a raw byte index again (both variants share
    /// trim_stderr_tail); why_new=the sh-only fake meant Windows never ran
    /// the regression; seam=none
    #[cfg(windows)]
    #[tokio::test]
    async fn a_huge_multibyte_stderr_tail_fails_instead_of_panicking() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("fake-yt-dlp.bat");
        std::fs::write(
            &script,
            "@echo off\r\n\
             type \"%~dp0stderr.txt\" 1>&2\r\n\
             exit /b 1\r\n",
        )
        .unwrap();

        assert_huge_multibyte_stderr_tail_fails_instead_of_panicking(dir.path(), &script).await;
    }

    /// A9: the kill path must be awaitable — the Windows `taskkill` spawn waits
    /// for the tool to finish, and a sync kill parks the caller's thread (a
    /// command's async worker during cancel/pause, the main thread before they
    /// were async). Compile-time pin: these `.await`s fail to build if the kill
    /// helpers revert to blocking `fn`s.
    #[tokio::test]
    async fn kill_helpers_are_async() {
        let children: DownloadChildren = Arc::new(ChildRegistry::new());
        assert_eq!(
            kill_download(&children, "ghost").await,
            KillOutcome::NoChild
        );
        assert!(!kill_registered_child(&children, "ghost", 1).await);
    }

    /// A poisoned registry lock must not surface as NoChild: cancel treats
    /// NoChild as "nothing is writing" and wipes the work dir under a child
    /// that is still alive. The kill recovers the guard (the entries are
    /// valid data; poison only means some writer panicked) and reaps.
    #[cfg(unix)]
    #[tokio::test]
    async fn kill_download_recovers_a_poisoned_registry() {
        let children: DownloadChildren = Arc::new(ChildRegistry::new());
        let child = tokio::process::Command::new("sleep")
            .arg("30")
            .process_group(0)
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let pid = child.id().expect("pid");
        register_child(&children, "job-poison", 7, child).expect("registration");
        // A second registration exercises the token-checked sibling, which
        // has the same poison rule.
        let sibling = tokio::process::Command::new("sleep")
            .arg("30")
            .process_group(0)
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let sibling_pid = sibling.id().expect("pid");
        register_child(&children, "job-poison-sibling", 8, sibling).expect("registration");

        // Poison the registry lock the way a panicking holder would.
        let registry = Arc::clone(&children);
        let _ = std::thread::spawn(move || {
            let _guard = registry.lock().unwrap();
            panic!("poison the registry");
        })
        .join();

        let outcome = kill_download(&children, "job-poison").await;
        assert_eq!(
            outcome,
            KillOutcome::TreeConfirmed,
            "a poisoned lock must still reap the registered child"
        );
        assert!(
            !children
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .contains_key("job-poison"),
            "the entry must be removed despite the poison"
        );
        // The return value is not the contract: poll the pid itself.
        assert_pid_dead(pid).await;
        assert!(
            kill_registered_child(&children, "job-poison-sibling", 8).await,
            "the token-checked kill must recover the same poisoned lock"
        );
        assert_pid_dead(sibling_pid).await;
    }

    /// The supersede sweep has the same poison rule: a panicked writer must
    /// not leave a superseded parse running to completion.
    #[cfg(unix)]
    #[tokio::test]
    async fn kill_stale_resolves_recovers_a_poisoned_registry() {
        let children: DownloadChildren = Arc::new(ChildRegistry::new());
        let child = tokio::process::Command::new("sleep")
            .arg("30")
            .process_group(0)
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let pid = child.id().expect("pid");
        register_child(&children, "meta:resolve:1", 0, child).expect("registration");

        let registry = Arc::clone(&children);
        let _ = std::thread::spawn(move || {
            let _guard = registry.lock().unwrap();
            panic!("poison the registry");
        })
        .join();

        assert_eq!(
            kill_stale_resolves(&children).await,
            1,
            "the sweep must still count and reap the superseded parse"
        );
        assert_pid_dead(pid).await;
    }

    /// Poll liveness itself: a returned kill that leaves the process alive
    /// would satisfy every value-level assertion.
    #[cfg(unix)]
    async fn assert_pid_dead(pid: u32) {
        let pid = pid as libc::pid_t;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            // SAFETY: kill(pid, 0) only probes liveness; the caller owns the pid.
            if unsafe { libc::kill(pid, 0) } != 0 {
                return;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the reaped child must actually die, not just report a kill"
            );
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    }
}
