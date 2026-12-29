use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};

use serde::Deserialize;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;

use crate::download::{StopFlags, StopKind, stop_kind_of, stop_message};
use crate::error::{AppError, AppResult};
use crate::models::{FormatOption, PageItem, VideoMeta};
use crate::platform::{Platform, canonicalize_video_url, detect_platform};

#[derive(Debug, Clone)]
pub struct YtDlpConfig {
    pub yt_dlp_path: PathBuf,
    pub ffmpeg_path: Option<PathBuf>,
    /// Bundled Deno runtime for yt-dlp's EJS YouTube challenge solver.
    /// Passed as an explicit `--js-runtimes deno:<path>` so PATH discovery
    /// cannot select a different version.
    pub deno_path: Option<PathBuf>,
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

#[cfg(test)]
pub fn video_meta_from_yt_dlp_json(v: &serde_json::Value) -> AppResult<VideoMeta> {
    map_video_meta(v, None)
}

fn map_video_meta(v: &serde_json::Value, known_platform: Option<Platform>) -> AppResult<VideoMeta> {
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

    let platform = known_platform
        .map(|p| p.as_str().to_string())
        .unwrap_or_else(|| {
            detect_platform(&webpage_url)
                .map(str::to_string)
                .unwrap_or_else(|| "unknown".into())
        });
    if platform == "youtube"
        && let Some(reason) = youtube_live_rejection(v)
    {
        return Err(AppError::Message(reason.into()));
    }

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
    let media_source = media_source_value(v);
    let formats = if platform == "youtube" {
        parse_youtube_formats(media_source)
    } else {
        finalize_formats_for_pages(collect_formats_from_playlist(v), pages.len())
    };
    let audio_formats = if platform == "youtube" {
        parse_youtube_audio_formats(media_source)
    } else {
        parse_audio_only_formats(media_source)
    };
    if platform == "youtube" && formats.is_empty() && audio_formats.is_empty() {
        let message = if v.get("live_status").and_then(|x| x.as_str()) == Some("was_live") {
            "该直播回放暂无可下载格式，请稍后重试"
        } else {
            "该 YouTube 视频没有可下载的音视频格式"
        };
        return Err(AppError::Message(message.into()));
    }

    Ok(VideoMeta {
        id,
        title,
        uploader,
        thumbnail,
        duration_secs,
        webpage_url,
        pages,
        formats,
        audio_formats,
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

/// YouTube live/premiere statuses v1 refuses. `was_live` (finished replay
/// with formats) and `not_live` pass through.
fn youtube_live_rejection(v: &serde_json::Value) -> Option<&'static str> {
    let live_status = v.get("live_status").and_then(|x| x.as_str()).unwrap_or("");
    let is_live = v.get("is_live").and_then(|x| x.as_bool()).unwrap_or(false);
    let is_upcoming = v
        .get("is_upcoming")
        .and_then(|x| x.as_bool())
        .unwrap_or(false);
    if is_live || live_status == "is_live" {
        return Some("暂不支持下载正在直播的 YouTube 视频");
    }
    if is_upcoming || live_status == "is_upcoming" {
        return Some("该 YouTube 视频尚未开始首播，暂不支持下载");
    }
    if live_status == "post_live" {
        return Some("直播刚结束，回放尚未生成，请稍后重试");
    }
    None
}

fn youtube_codec_family(vcodec: &str) -> Option<&'static str> {
    let v = vcodec.to_ascii_lowercase();
    if v.starts_with("avc1") || v.contains("h264") {
        Some("avc")
    } else if v.starts_with("av01") || v.starts_with("av1") {
        Some("av1")
    } else if v.starts_with("vp09") || v.starts_with("vp9") {
        Some("vp9")
    } else if v.starts_with("hev1") || v.starts_with("hvc1") || v.contains("hevc") {
        Some("hevc")
    } else {
        None
    }
}

fn youtube_protocol_rank(protocol: &str) -> u8 {
    if protocol == "https" || protocol == "http" {
        2
    } else if protocol.starts_with("m3u8") {
        1
    } else {
        0
    }
}

struct YoutubeVideoCandidate<'a> {
    format_id: &'a str,
    height: u32,
    fps: Option<u32>,
    tbr: Option<f64>,
    vcodec: &'a str,
    dynamic_range: Option<&'a str>,
    protocol: &'a str,
    has_audio: bool,
}

fn youtube_candidate_better(
    candidate: &YoutubeVideoCandidate<'_>,
    current: &YoutubeVideoCandidate<'_>,
) -> bool {
    let cand_fps = candidate.fps.unwrap_or(0);
    let cur_fps = current.fps.unwrap_or(0);
    if cand_fps != cur_fps {
        return cand_fps > cur_fps;
    }
    let cand_hdr = candidate.dynamic_range.is_some();
    let cur_hdr = current.dynamic_range.is_some();
    if cand_hdr != cur_hdr {
        return cand_hdr;
    }
    let cand_proto = youtube_protocol_rank(candidate.protocol);
    let cur_proto = youtube_protocol_rank(current.protocol);
    if cand_proto != cur_proto {
        return cand_proto > cur_proto;
    }
    let cand_tbr = candidate.tbr.unwrap_or(0.0);
    let cur_tbr = current.tbr.unwrap_or(0.0);
    if (cand_tbr - cur_tbr).abs() > f64::EPSILON {
        return cand_tbr > cur_tbr;
    }
    candidate.format_id < current.format_id
}

fn youtube_video_format_option(c: &YoutubeVideoCandidate<'_>) -> FormatOption {
    let label = build_format_label(
        Some(c.height),
        c.fps,
        Some(c.vcodec),
        c.tbr,
        c.dynamic_range,
    );
    let selector = if c.has_audio {
        // Progressive stream already carries audio: never append +bestaudio.
        format!("{}/best[height<={}]", c.format_id, c.height)
    } else {
        let id = c.format_id;
        let h = c.height;
        format!(
            "{id}+bestaudio[ext=m4a]/{id}+bestaudio/bestvideo[height<={h}]+bestaudio[ext=m4a]/bestvideo[height<={h}]+bestaudio/best[height<={h}]"
        )
    };
    FormatOption {
        format_id: selector,
        label,
        height: Some(c.height),
        fps: c.fps,
        tbr: c.tbr,
        hires: false,
    }
}

/// Normalize YouTube's raw format table for the quality picker.
///
/// Per height we keep at most two video options: the compatibility AVC/H.264
/// stream (when present) plus the best modern codec (AV1, then VP9, then
/// HEVC); heights without AVC show up to two modern codecs. Duplicate HLS vs
/// progressive responses collapse to the best representative (fps, direct
/// HTTP, bitrate). Combined/progressive formats only surface when that height
/// has no video-only stream, with a selector that never appends +bestaudio.
/// Selector strings are backend-owned and opaque to the frontend.
fn parse_youtube_formats(v: &serde_json::Value) -> Vec<FormatOption> {
    let Some(formats) = v.get("formats").and_then(|f| f.as_array()) else {
        return Vec::new();
    };
    let mut by_height: BTreeMap<u32, BTreeMap<&'static str, YoutubeVideoCandidate<'_>>> =
        BTreeMap::new();
    let mut combined_by_height: BTreeMap<u32, YoutubeVideoCandidate<'_>> = BTreeMap::new();

    for f in formats {
        if f.get("has_drm").and_then(|x| x.as_bool()).unwrap_or(false) {
            continue;
        }
        let Some(format_id) = f.get("format_id").and_then(|x| x.as_str()) else {
            continue;
        };
        let Some(height) = f
            .get("height")
            .and_then(|x| x.as_u64())
            .filter(|h| *h > 0)
            .map(|h| h as u32)
        else {
            continue;
        };
        let Some(vcodec) = f.get("vcodec").and_then(|x| x.as_str()) else {
            continue;
        };
        let low_v = vcodec.to_ascii_lowercase();
        if low_v.is_empty() || low_v == "none" {
            continue;
        }
        let Some(family) = youtube_codec_family(vcodec) else {
            continue;
        };
        let acodec = f.get("acodec").and_then(|x| x.as_str()).unwrap_or("");
        let has_audio = !acodec.is_empty() && !acodec.eq_ignore_ascii_case("none");
        let candidate = YoutubeVideoCandidate {
            format_id,
            height,
            fps: f
                .get("fps")
                .and_then(|x| x.as_f64())
                .map(|x| x.round() as u32),
            tbr: f.get("tbr").and_then(|x| x.as_f64()),
            vcodec,
            dynamic_range: f
                .get("dynamic_range")
                .and_then(|x| x.as_str())
                .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("sdr")),
            protocol: f.get("protocol").and_then(|x| x.as_str()).unwrap_or(""),
            has_audio,
        };
        if has_audio {
            let replace = combined_by_height
                .get(&height)
                .map(|old| youtube_candidate_better(&candidate, old))
                .unwrap_or(true);
            if replace {
                combined_by_height.insert(height, candidate);
            }
        } else {
            let slot = by_height.entry(height).or_default();
            let replace = slot
                .get(family)
                .map(|old| youtube_candidate_better(&candidate, old))
                .unwrap_or(true);
            if replace {
                slot.insert(family, candidate);
            }
        }
    }

    let mut out = Vec::new();
    let mut video_only_heights = BTreeSet::new();
    for (height, families) in &by_height {
        video_only_heights.insert(*height);
        let mut selected: Vec<&YoutubeVideoCandidate<'_>> = Vec::new();
        if let Some(avc) = families.get("avc") {
            selected.push(avc);
        }
        for family in ["av1", "vp9", "hevc"] {
            if selected.len() >= 2 {
                break;
            }
            if let Some(c) = families.get(family) {
                selected.push(c);
            }
        }
        for candidate in selected {
            out.push(youtube_video_format_option(candidate));
        }
    }
    for (height, candidate) in &combined_by_height {
        if !video_only_heights.contains(height) {
            out.push(youtube_video_format_option(candidate));
        }
    }
    sort_formats_by_quality(&mut out);
    out
}

/// YouTube audio-only tiers: AAC/Opus streams with exact format ids (pin the
/// cited stream at download time, no extra -J probe), DRC duplicates dropped,
/// no FLAC/Hi-Res row because YouTube has no lossless source.
fn parse_youtube_audio_formats(v: &serde_json::Value) -> Vec<FormatOption> {
    let Some(formats) = v.get("formats").and_then(|f| f.as_array()) else {
        return Vec::new();
    };
    let mut best_by_key: HashMap<(String, i64), (u8, FormatOption)> = HashMap::new();
    for f in formats {
        if f.get("has_drm").and_then(|x| x.as_bool()).unwrap_or(false) {
            continue;
        }
        let vcodec = f.get("vcodec").and_then(|x| x.as_str()).unwrap_or("none");
        if !vcodec.is_empty() && !vcodec.eq_ignore_ascii_case("none") {
            continue;
        }
        let Some(format_id) = f.get("format_id").and_then(|x| x.as_str()) else {
            continue;
        };
        if format_id.is_empty()
            || format_id.to_ascii_lowercase().contains("-drc")
            || f.get("format_note")
                .and_then(|x| x.as_str())
                .is_some_and(|note| note.to_ascii_lowercase().contains("drc"))
        {
            continue;
        }
        let acodec = f.get("acodec").and_then(|x| x.as_str()).unwrap_or("");
        let lower = acodec.to_ascii_lowercase();
        if !(lower.starts_with("mp4a") || lower.starts_with("opus")) {
            continue;
        }
        let Some(abr) = f.get("abr").and_then(|x| x.as_f64()) else {
            continue;
        };
        let key = (acodec.to_string(), abr.round() as i64);
        let rank = youtube_protocol_rank(f.get("protocol").and_then(|x| x.as_str()).unwrap_or(""));
        let replace = best_by_key
            .get(&key)
            .map(|(old_rank, _)| rank > *old_rank)
            .unwrap_or(true);
        if replace {
            best_by_key.insert(
                key,
                (
                    rank,
                    FormatOption {
                        format_id: format_id.to_string(),
                        label: audio_stream_label(acodec, Some(abr)),
                        height: None,
                        fps: None,
                        tbr: Some(abr),
                        hires: false,
                    },
                ),
            );
        }
    }
    let mut out: Vec<FormatOption> = best_by_key
        .into_values()
        .map(|(_, option)| option)
        .collect();
    sort_formats_by_quality(&mut out);
    out
}

/// Highest resolution first, then highest bitrate within the same height.
/// Format id is the deterministic tie-break (audio options come from a
/// HashMap, so equal-bitrate entries would otherwise land in random order).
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
            .then_with(|| a.format_id.cmp(&b.format_id))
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

/// Fixed tier set offered by the batch dialog (spec §4.4). Anything else is
/// rejected instead of flowing an arbitrary selector string into yt-dlp -f.
pub(crate) const BATCH_FORMAT_TIERS: &[&str] = &[
    "bestvideo+bestaudio/best",
    "vh1080",
    "vh720",
    "vh480",
    "bestaudio",
];

fn youtube_batch_height_selector(height: u32) -> String {
    format!(
        "bestvideo[height<={height}][ext=mp4]+bestaudio[ext=m4a]/bestvideo[height<={height}]+bestaudio[ext=m4a]/bestvideo[height<={height}]+bestaudio/best[height<={height}]"
    )
}

/// The top batch tier (best quality), height first and container second. yt-dlp
/// takes the first `/` alternative whose two sides both match, and 1080p AVC
/// plus m4a exist on nearly every upload, so a mp4-first order stops at 1080p
/// and never reaches a VP9-only 1440p/2160p stream (most 4K sources published
/// before ~2022). Above 1080p any container is accepted; at or below it the
/// AVC mp4 stream is kept, as the `vh` tiers do. m4a audio is tried first so
/// the merge stays mp4 whenever the video stream is (AV1), mirroring the
/// single-video default's chain.
pub(crate) const YOUTUBE_BATCH_TOP_TIER_SELECTOR: &str = "bestvideo[height>1080]+bestaudio[ext=m4a]/bestvideo[height>1080]+bestaudio/bestvideo[ext=mp4]+bestaudio[ext=m4a]/bestvideo+bestaudio/best";

/// Fixed batch quality tiers expanded into backend-owned YouTube selectors.
/// The frontend only sends the tier id; arbitrary selector strings never cross
/// IPC. Returns None for a tier the batch contract does not allow.
pub(crate) fn youtube_batch_format_selector(tier: &str) -> Option<String> {
    if !BATCH_FORMAT_TIERS.contains(&tier) {
        return None;
    }
    match tier {
        "bestvideo+bestaudio/best" => Some(YOUTUBE_BATCH_TOP_TIER_SELECTOR.to_string()),
        "vh1080" => Some(youtube_batch_height_selector(1080)),
        "vh720" => Some(youtube_batch_height_selector(720)),
        "vh480" => Some(youtube_batch_height_selector(480)),
        "bestaudio" => Some("bestaudio".to_string()),
        _ => None,
    }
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
    platform: Platform,
    format_id: &str,
    audio_format: Option<&str>,
) -> DownloadFormatPlan {
    let extract = match audio_format {
        Some(fmt) => Some(fmt.to_string()),
        None if is_audio_only_selector(format_id) => Some("m4a".to_string()),
        None => None,
    };
    if let Some(extract) = extract {
        // Audio jobs never fall back to a video stream (`/best`): when no
        // audio stream matches, yt-dlp errors out instead of silently
        // downloading the video. The uncapped top tier needs no chain, except
        // for an m4a job on YouTube: plain `bestaudio` ranks Opus above AAC
        // (itag 251 over 140), and `-x --audio-format m4a` then transcodes it;
        // the native AAC stream is only remuxed. The mp3 tier has no native
        // stream to prefer, and Bilibili's top stream may be Hi-Res FLAC,
        // which is the better source for an AAC transcode.
        let selector = match (platform, format_id, extract.as_str()) {
            (Platform::YouTube, "bestaudio", "m4a") => "bestaudio[ext=m4a]/bestaudio".to_string(),
            (_, "bestaudio", _) => "bestaudio".to_string(),
            (_, format_id, _) => format!("{format_id}/bestaudio"),
        };
        DownloadFormatPlan {
            selector,
            extract_audio: Some(extract),
        }
    } else {
        let selector = match platform {
            // YouTube format ids from the current resolver are complete
            // backend-built selectors (exact stream id + fallback chain);
            // pass them through untouched so a progressive selector never
            // becomes `18+bestaudio`. Bare ids from previously persisted jobs
            // still need the audio merge, so keep the Bilibili selector rule
            // for that legacy shape only.
            Platform::YouTube => {
                if format_id.contains('+') || format_id.contains('/') {
                    format_id.to_string()
                } else {
                    dash_format_selector(format_id)
                }
            }
            Platform::Bilibili => dash_format_selector(format_id),
        };
        DownloadFormatPlan {
            selector,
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

pub(crate) fn missing_yt_dlp_message() -> String {
    if cfg!(debug_assertions) {
        "缺少 yt-dlp，请安装或运行 python3 scripts/fetch_sidecars.py".into()
    } else {
        "安装包缺少下载组件（yt-dlp）。请重新安装影取。".into()
    }
}

fn missing_deno_message() -> String {
    if cfg!(debug_assertions) {
        "缺少 Deno 运行时（YouTube 解析需要），请运行 python3 scripts/fetch_sidecars.py".into()
    } else {
        "安装包缺少 YouTube 解析组件（Deno）。请重新安装影取。".into()
    }
}

/// Verify the configured Deno runtime is present and passed its digest gate.
/// Called before YouTube resolve/download; Bilibili invocations never depend
/// on it.
pub(crate) async fn ensure_js_runtime_ready(cfg: &YtDlpConfig) -> AppResult<()> {
    match cfg.deno_path.as_ref() {
        Some(path) if path.exists() => crate::sidecar::ensure_digest_ok(crate::sidecar::TOOL_DENO)
            .await
            .map_err(AppError::Message),
        _ => Err(AppError::Message(missing_deno_message())),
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
/// `include_js_runtime` is true only for YouTube (Bilibili must keep working
/// with older yt-dlp overrides that do not know `--js-runtimes`).
pub(crate) fn cfg_command(
    cfg: &YtDlpConfig,
    cookies_path: Option<&Path>,
    include_js_runtime: bool,
) -> Command {
    let mut cmd = base_command(&cfg.yt_dlp_path, cookies_path);
    if let Some(path) = cfg.ffmpeg_path.as_ref() {
        cmd.arg("--ffmpeg-location").arg(path);
    }
    if include_js_runtime && let Some(path) = cfg.deno_path.as_ref() {
        // Build the prefixed value as OsString so non-UTF-8 paths survive.
        let mut runtime = std::ffi::OsString::from("deno:");
        runtime.push(path);
        cmd.arg("--js-runtimes").arg(runtime);
    }
    cmd
}

/// Canonicalize platform URLs strictly, but leave non-platform URLs intact
/// for the lower-level yt-dlp entry points (integration fixtures serve local
/// HLS URLs through this layer; production commands gate with
/// `platform::require_supported` before reaching here).
fn canonicalize_for_ytdlp(raw: &str) -> AppResult<String> {
    let trimmed = raw.trim();
    if crate::platform::platform_for_url(trimmed).is_some() {
        return canonicalize_video_url(trimmed).map_err(|e| AppError::Message(e.into()));
    }
    // Integration fixtures serve loopback HLS URLs through the lower-level
    // yt-dlp entry points; production paths gate with require_supported and
    // must never hand an arbitrary URL to yt-dlp.
    #[cfg(any(test, feature = "test-utils"))]
    {
        if let Ok(url) = url::Url::parse(trimmed) {
            let loopback = url
                .host_str()
                .is_some_and(|host| matches!(host, "127.0.0.1" | "localhost" | "[::1]"));
            if loopback {
                return Ok(trimmed.to_string());
            }
        }
    }
    Err(AppError::Message(
        "暂不支持该链接，当前版本支持哔哩哔哩（B 站）和 YouTube".into(),
    ))
}

/// Resolve metadata through yt-dlp's `-J`. `is_current` is re-checked after
/// the YouTube Deno digest gate and before the multi-P probe fan-out: a
/// request superseded while either awaited step was pending must not spawn a
/// full parse nobody will consume.
pub async fn resolve_meta(
    children: &DownloadChildren,
    cfg: &YtDlpConfig,
    url: &str,
    cookies_path: Option<&Path>,
    platform: Platform,
    is_current: &(dyn Fn() -> bool + Send + Sync),
) -> AppResult<VideoMeta> {
    if !cfg.yt_dlp_path.exists() {
        return Err(AppError::Message(missing_yt_dlp_message()));
    }
    // Snapshot the owned claim mirror at entry: a claim landing while this
    // resolve awaits must not re-anchor the expected request to the newer id
    // and let stale probes believe they are still current.
    let probe_request = children.active_request(platform.as_str());
    if platform == Platform::YouTube {
        ensure_js_runtime_ready(cfg).await?;
    }
    if !is_current() {
        return Err(AppError::with_kind(
            crate::error::ErrorKind::Cancelled,
            "解析已取消（有更新的请求）",
        ));
    }

    let url = canonicalize_for_ytdlp(url)?;
    // YouTube never carries the Bilibili cookie jar, even if a caller passed it.
    let cookies_path = if platform == Platform::YouTube {
        None
    } else {
        cookies_path
    };

    let mut cmd = cfg_command(cfg, cookies_path, platform == Platform::YouTube);
    // Keep playlist entries so Bilibili multi-P `pages` can be mapped.
    cmd.arg("-J");
    if platform == Platform::YouTube {
        cmd.arg("--no-playlist");
    }

    arg_url(&mut cmd, &url);

    let purpose = format!("resolve:{}", platform.as_str());
    let output = run_registered_output_checked(
        children,
        &purpose,
        cmd,
        METADATA_TIMEOUT,
        WAIT_EXIT_GRACE,
        Some(is_current),
    )
    .await?;

    if !output.status.success() {
        if platform == Platform::YouTube {
            let stderr = String::from_utf8_lossy(&output.stderr);
            tracing::warn!(
                target: "core",
                "resolve: YouTube 原始错误: {}",
                crate::activity_log::clean_log_message(&stderr)
            );
            return Err(AppError::Message(youtube_error_message(&stderr)));
        }
        return Err(resolve_failed_message(&output.stderr));
    }

    let v: serde_json::Value = serde_json::from_slice(&output.stdout)
        .map_err(|e| AppError::Message(format!("yt-dlp 输出不是有效 JSON: {e}")))?;

    let mut meta = map_video_meta(&v, Some(platform))?;
    if platform == Platform::Bilibili && meta.pages.len() > 1 {
        if !is_current() {
            return Err(AppError::with_kind(
                crate::error::ErrorKind::Cancelled,
                "解析已取消（有更新的请求）",
            ));
        }
        enrich_multi_page_formats_by_sampling(
            children,
            cfg,
            cookies_path,
            &mut meta,
            platform,
            probe_request,
        )
        .await?;
        if !is_current() {
            return Err(AppError::with_kind(
                crate::error::ErrorKind::Cancelled,
                "解析已取消（有更新的请求）",
            ));
        }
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

/// Map common yt-dlp YouTube failures to actionable Chinese messages. Returns
/// None when nothing specific matches so callers keep the raw tail (and its
/// diagnostics). Raw stderr is also logged by the caller before substitution.
pub(crate) fn explain_youtube_failure(message: &str) -> Option<String> {
    // Prefer the terminal ERROR line so an unrelated earlier warning (e.g. a
    // playlist note) cannot decide the classification.
    let relevant = terminal_error_line(message).unwrap_or(message);
    let low = relevant.to_ascii_lowercase();
    let has = |needles: &[&str]| needles.iter().any(|needle| low.contains(needle));

    if has(&[
        "no supported javascript runtime",
        "js challenge",
        "challenge solver",
        "n challenge",
        "yt-dlp-ejs",
        "could not find deno",
        "failed to run deno",
    ]) {
        return Some("YouTube 解析组件（Deno）不可用，请重新安装影取".into());
    }
    if has(&[
        "sign in to confirm your age",
        "confirm your age",
        "age-restricted",
        "age restricted",
    ]) {
        return Some("该内容有年龄限制，当前版本暂不支持需要登录的内容".into());
    }
    if has(&[
        "sign in to confirm you're not a bot",
        "confirm you're not a bot",
        "not a bot",
        "po token",
        "gvs po token",
        "requires a po token",
        "po_token",
        "sabr",
        "missing a url",
    ]) {
        return Some(
            "YouTube 当前拒绝了该视频的下载请求（可能需要登录或 PO Token），请稍后重试或更新下载组件"
                .into(),
        );
    }
    if has(&[
        "not available in your country",
        "blocked it in your country",
        "geo-restrict",
        "geo restrict",
        "not available from your location",
        "has not made this video available in your country",
    ]) {
        return Some("该内容在当前地区不可用".into());
    }
    if has(&[
        "channel/playlist does not exist",
        "redirected to youtube.com home page",
    ]) {
        return Some(
            "该 YouTube 频道或播放列表不存在、已删除或不可访问，请确认链接正确且公开".into(),
        );
    }
    if has(&[
        "this channel does not exist",
        "channel does not exist",
        "this channel is not available",
        "channel is not available",
        "does not have a videos tab",
        "does not have a shorts tab",
        "does not have a streams tab",
        "does not have a playlists tab",
        "unable to find selected tab",
        "unable to recognize tab page",
    ]) {
        return Some("该 YouTube 频道不存在、没有该栏目或不可访问，请确认链接公开且有效".into());
    }
    if has(&[
        "is a playlist",
        "playlist does not exist",
        "playlist is private",
        "playlist is not available",
        "this playlist",
    ]) {
        return Some("该 YouTube 播放列表不可访问，请确认链接公开、未删除或无需登录".into());
    }
    if has(&[
        "premieres in",
        "will begin soon",
        "will begin in",
        "live event will begin",
        "not currently live",
        "is_upcoming",
        "upcoming live",
    ]) {
        return Some("该 YouTube 视频尚未开始首播，暂不支持下载".into());
    }
    if has(&[
        "video is live",
        "stream is live",
        "is currently live",
        "is a live stream",
        "premiered live",
    ]) {
        return Some("暂不支持下载正在直播的 YouTube 视频".into());
    }
    if has(&["this video is private", "private video", "video is private"]) {
        return Some("该视频为私享视频，无法下载".into());
    }
    if has(&["members-only", "members only", "join this channel"]) {
        return Some("该视频为频道会员专属内容，当前版本暂不支持".into());
    }
    if has(&["http error 429", "too many requests"]) {
        return Some("YouTube 请求过于频繁，请稍后重试".into());
    }
    if has(&["http error 403", "403: forbidden", "403 forbidden"]) {
        return Some("YouTube 拒绝了请求（HTTP 403），请稍后重试或更新下载组件".into());
    }
    if has(&[
        "requested format is not available",
        "no video formats found",
        "only images are available",
    ]) {
        return Some("未找到可用的下载格式，请更新下载组件或确认 Deno 运行时正常".into());
    }
    if has(&[
        "video unavailable",
        "this video is unavailable",
        "has been removed",
        "account associated with this video has been terminated",
        "video has been removed",
        "live stream has ended",
        "live event has ended",
    ]) {
        return Some("该内容不可用、已删除或受地区限制".into());
    }
    if has(&["sign in", "login required", "use cookies"]) {
        return Some("该 YouTube 内容需要登录才能访问，当前版本暂不支持需要登录的内容".into());
    }
    None
}

/// User-facing YouTube failure text. Raw stderr is never returned to the UI;
/// callers log it separately and use this generic fallback for unmapped errors.
pub(crate) fn youtube_error_message(raw: &str) -> String {
    explain_youtube_failure(raw)
        .unwrap_or_else(|| "YouTube 视频处理失败，请稍后重试或更新下载组件".into())
}

/// User-facing failure text for playlist/channel listing (same classification,
/// list-specific generic fallback).
pub(crate) fn youtube_list_error_message(raw: &str) -> String {
    explain_youtube_failure(raw)
        .unwrap_or_else(|| "YouTube 列表获取失败，请稍后重试或更新下载组件".into())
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
    platform: Platform,
    expected_request: u64,
) -> AppResult<()> {
    let kids = Arc::clone(children);
    let cfg = cfg.clone();
    let cookies = cookies_path.map(Path::to_path_buf);
    let guard_platform = platform.as_str();
    // The probe tasks are spawned (`'static`): they compare the registry's
    // owned mirror of the active claim against the request id this resolve
    // captured at entry. A newer claim (resolve or Bilibili space list)
    // turns this false, so queued probes skip spawning and a probe overtaken
    // between its checks retires at the post-registration guard.
    enrich_with_probe(meta, move |page_url: String| {
        let kids = Arc::clone(&kids);
        let cfg = cfg.clone();
        let cookies = cookies.clone();
        async move {
            if kids.active_request(guard_platform) != expected_request {
                return Some(Vec::new());
            }
            let is_current = || kids.active_request(guard_platform) == expected_request;
            let result = fetch_formats_for_url(
                &kids,
                &cfg,
                &page_url,
                cookies.as_deref(),
                platform,
                Some(&is_current),
            )
            .await;
            if result.is_none() && kids.active_request(guard_platform) != expected_request {
                // Superseded while probing: report an empty success so the
                // fan-out neither logs a failure nor turns cancellation into
                // "清晰度列表获取失败"; resolve_meta's post-enrich claim check
                // returns Cancelled right after.
                return Some(Vec::new());
            }
            result
        }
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

/// Monotonic sequence stamped onto every `meta:*` registration. A sweep
/// snapshots it before claiming and only reaps entries stamped below the
/// snapshot, so a newer request's child can never be swept by an older claim
/// that resumes late.
static META_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Current metadata registration sequence, for use as an exclusive upper
/// bound by a sweep started at claim time.
pub(crate) fn meta_seq_snapshot() -> u64 {
    META_SEQ.load(std::sync::atomic::Ordering::SeqCst)
}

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
    cmd: Command,
    timeout: std::time::Duration,
    wait_grace: std::time::Duration,
) -> AppResult<std::process::Output> {
    run_registered_output_checked(children, purpose, cmd, timeout, wait_grace, None).await
}

/// How a one-shot yt-dlp run registers its child. The key decides which stop
/// paths may reap it: `meta:*` keys belong to the request sweeps, a job key to
/// the job's own cancel/pause paths.
pub(crate) enum Registration<'a> {
    /// A metadata run: `meta:{purpose}:{seq}` under token 0, reaped by a
    /// superseding request's [`kill_stale_resolves`] and the exit sweep. Only
    /// the timeout path and the sweeps remove such an entry, both by key, so
    /// no other run can ever claim it.
    Meta { purpose: &'a str },
    /// A download run's own pre-spawn probe: the job's key under the run
    /// token, so cancel/pause ([`kill_download`]) reap it like the download
    /// child while the per-platform request sweeps never match it.
    Job { job_id: &'a str, token: u64 },
}

impl Registration<'_> {
    /// The registry key and token this run registers and takes its child under.
    fn key_and_token(self) -> (String, u64) {
        match self {
            Registration::Meta { purpose } => {
                let seq = META_SEQ.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                (format!("meta:{purpose}:{seq}"), 0)
            }
            Registration::Job { job_id, token } => (job_id.to_string(), token),
        }
    }
}

/// [`run_registered_output`] with an optional current-request predicate,
/// checked once after the child is registered. A request superseded between
/// its pre-spawn check and registration is covered by no claim-time sweep (its
/// sequence is newer than the sweep bound), so it retires its own child here
/// and returns Cancelled instead of running to completion.
pub(crate) async fn run_registered_output_checked(
    children: &DownloadChildren,
    purpose: &str,
    cmd: Command,
    timeout: std::time::Duration,
    wait_grace: std::time::Duration,
    is_current: Option<&(dyn Fn() -> bool + Send + Sync)>,
) -> AppResult<std::process::Output> {
    run_registered_output_as(
        children,
        Registration::Meta { purpose },
        cmd,
        timeout,
        wait_grace,
        is_current,
    )
    .await
}

/// [`run_registered_output_checked`] under an explicit [`Registration`].
/// `is_current` is the same once-after-registration predicate; under a job
/// registration it reads the job's stop flag, because a stop that landed
/// before the registration left `kill_download` no entry to reap.
///
/// Every kill of the child goes through [`kill_entry_async`]: the kill
/// blocks on the OS (`taskkill` on Windows; on Unix the group is stopped and
/// left to settle before the SIGKILL), so it must not park the async worker
/// polling this future (the same rule as [`kill_download`]).
pub(crate) async fn run_registered_output_as(
    children: &DownloadChildren,
    registration: Registration<'_>,
    mut cmd: Command,
    timeout: std::time::Duration,
    wait_grace: std::time::Duration,
    is_current: Option<&(dyn Fn() -> bool + Send + Sync)>,
) -> AppResult<std::process::Output> {
    use tokio::io::AsyncReadExt as _;

    // Every yt-dlp spawn passes this gate (resolve, format probes, list
    // fallbacks and download alike): the first execution of a tampered
    // sidecar would otherwise be the user's resolve, before any download
    // could refuse it. The verdict is cached after startup, so this is a map
    // lookup per spawn.
    crate::sidecar::ensure_digest_ok(crate::sidecar::TOOL_YT_DLP)
        .await
        .map_err(AppError::Message)?;

    let (key, token) = registration.key_and_token();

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

    register_child(children, &key, token, child)?;
    if is_current.is_some_and(|is_current| !is_current()) {
        if let Ok((retired, in_flight)) = take_entry(children, &key, token) {
            let _ = kill_entry_async(retired.child, in_flight).await;
        }
        return Err(AppError::with_kind(
            crate::error::ErrorKind::Cancelled,
            "请求已取消（有更新的请求）",
        ));
    }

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

    let (mut child, in_flight) = take_child(children, &key, token)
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
                    let _ = kill_entry_async(child, in_flight).await;
                    Err(AppError::Message(
                        "yt-dlp 关闭输出后未退出，已终止（请重试）".into(),
                    ))
                }
            }
        }
        Ok(Err(e)) => {
            let _ = kill_entry_async(child, in_flight).await;
            Err(AppError::Message(format!("读取 yt-dlp 输出失败: {e}")))
        }
        Err(_) => {
            // Stuck past the ceiling: kill the whole tree (grandchildren
            // included) before reporting — start_kill alone only reaches
            // the direct child, and relying on kill_on_drop alone would
            // leave the tree running until this handle's drop.
            let _ = kill_entry_async(child, in_flight).await;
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
    purpose: &str,
    include_js_runtime: bool,
    is_current: Option<&(dyn Fn() -> bool + Send + Sync)>,
) -> Option<serde_json::Value> {
    let cmd = json_command(cfg, cookies_path, url, include_js_runtime);
    let output = match is_current {
        Some(is_current) => {
            run_registered_output_checked(
                children,
                purpose,
                cmd,
                SAMPLE_TIMEOUT,
                WAIT_EXIT_GRACE,
                Some(is_current),
            )
            .await
        }
        None => {
            run_registered_output(children, purpose, cmd, SAMPLE_TIMEOUT, WAIT_EXIT_GRACE).await
        }
    }
    .ok()?;
    parse_json_output(output)
}

/// [`fetch_json_for_url`] for a download run's pre-spawn probe: registered
/// under the job's own key and run token ([`Registration::Job`]), so a cancel
/// or pause landing during the probe reaps its child through `kill_download`
/// instead of leaving it registered under a key no stop path sweeps. A stop
/// landing between the probe's spawn and its registration finds no entry for
/// `kill_download`; the probe therefore checks the stop flag itself once
/// registered (the rule `download_once` follows) and kills the child it owns.
/// The resulting error is dropped: the download spawn that follows reports
/// the stop.
#[allow(clippy::too_many_arguments)]
async fn fetch_json_for_job(
    children: &DownloadChildren,
    cfg: &YtDlpConfig,
    url: &str,
    cookies_path: Option<&Path>,
    job_id: &str,
    token: u64,
    include_js_runtime: bool,
    stop_flags: &StopFlags,
) -> Option<serde_json::Value> {
    let cmd = json_command(cfg, cookies_path, url, include_js_runtime);
    let not_stopped = || stop_kind_of(stop_flags, job_id).is_none();
    let output = run_registered_output_as(
        children,
        Registration::Job { job_id, token },
        cmd,
        SAMPLE_TIMEOUT,
        WAIT_EXIT_GRACE,
        Some(&not_stopped),
    )
    .await
    .ok()?;
    parse_json_output(output)
}

/// The `-J` argv for one video, playlist entries dropped.
fn json_command(
    cfg: &YtDlpConfig,
    cookies_path: Option<&Path>,
    url: &str,
    include_js_runtime: bool,
) -> Command {
    let mut cmd = cfg_command(cfg, cookies_path, include_js_runtime);
    cmd.arg("-J").arg("--no-playlist");
    arg_url(&mut cmd, url);
    cmd
}

/// A successful run's stdout parsed as JSON; a failed or unparsable run is None.
fn parse_json_output(output: std::process::Output) -> Option<serde_json::Value> {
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
    platform: Platform,
    is_current: Option<&(dyn Fn() -> bool + Send + Sync)>,
) -> Option<Vec<FormatOption>> {
    let purpose = format!("probe:{}", platform.as_str());
    fetch_json_for_url(
        children,
        cfg,
        url,
        cookies_path,
        &purpose,
        platform == Platform::YouTube,
        is_current,
    )
    .await
    .map(|v| parse_formats(&v))
}

/// Inputs for a single yt-dlp download spawn.
pub struct DownloadRequest<'a> {
    pub cfg: &'a YtDlpConfig,
    pub platform: &'a str,
    pub job_id: &'a str,
    /// The run's registration token (the manager's runner token): the only
    /// identity under which this run may take or kill its child, and the
    /// handle a panic cleanup outside this function uses to kill the same
    /// registration. One run may spawn several children in sequence (a
    /// transport retry reuses the token); registrations are serialized and a
    /// retry starts only after the previous child is reaped, so one token
    /// never names two children at once.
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

/// How many spawns one download may take when the failure is
/// transport-classed: the first attempt plus two retries. Each spawn re-runs
/// yt-dlp's extraction and therefore asks Bilibili for a fresh playurl — a
/// new CDN node — while yt-dlp's own retries re-request the same URL and
/// cannot escape a dead edge node (0.4.8 field report: Bilibili assigned a P2P
/// node whose TLS endpoint reset every connection; roughly a third of sampled
/// nodes were broken).
/// Bilibili DASH selectors resolve through bestvideo[...] and need res,tbr
/// ordering; YouTube selectors are complete chains and keep yt-dlp defaults.
fn should_apply_format_sort(platform: Platform, selector: &str) -> bool {
    platform == Platform::Bilibili && selector.starts_with("bestvideo[")
}

const DOWNLOAD_ATTEMPTS: u32 = 3;

/// yt-dlp's same-URL retry budget per spawn. With the default 10 a dead CDN
/// node costs 1+10 connection attempts (~114s observed in the field test)
/// before the app-level retry — a fresh extraction, i.e. a new node — can
/// take over. Three keeps a doomed attempt near 40s while still absorbing
/// brief same-URL blips; a genuinely transient server recovers through the
/// re-extraction anyway.
const SAME_URL_RETRIES: u32 = 3;

/// Wait between transport-failure spawns: short against yt-dlp's own
/// minute-long same-URL retry budget, long enough to let a rate limit cool.
const RETRY_BACKOFF: std::time::Duration = std::time::Duration::from_millis(1000);

/// Slice of the retry wait between stop-flag polls, shared with the download
/// loop's pause/cancel poll arm so both cadences move together.
const RETRY_BACKOFF_SLICE: std::time::Duration = std::time::Duration::from_millis(200);

/// Markers of a transport-class failure in yt-dlp's stderr: the connection
/// itself died (reset, TLS EOF, timeout), as opposed to the request being
/// rejected (HTTP errors) or the content being unsupported. Only these earn a
/// fresh spawn: a fresh extraction resolves different CDN URLs, the one
/// recovery yt-dlp's in-process retries cannot reach.
///
/// The numeric socket markers are the load-bearing locale-independent ones
/// (CPython prints the errno/WinError number; the strerror text behind it is
/// translated on localized systems, and the app's main market is Chinese),
/// but errno values are per-OS — errno 61 is ECONNREFUSED on macOS and
/// ENODATA on Linux — so each platform carries only its own codes.
fn is_transport_failure(stderr_tail: &str) -> bool {
    const SSL_MARKERS: [&str; 5] = [
        "UNEXPECTED_EOF_WHILE_READING",
        "EOF occurred in violation of protocol",
        "SSL_ERROR_SYSCALL",
        "RemoteDisconnected",
        "IncompleteRead",
    ];
    // A node that dies mid-body (the canonical dead-node form) surfaces as
    // CPython's IncompleteRead (str: "N bytes read, M more expected") or a
    // urllib3 short-read ("Response ended prematurely", "Connection
    // broken"); the class name above never appears in the printed text.
    const SHORT_READ_MARKERS: [&str; 4] = [
        "bytes read,",
        "more expected",
        "Response ended prematurely",
        "Connection broken",
    ];
    #[cfg(target_os = "linux")]
    const SOCKET_MARKERS: [&str; 7] = [
        "[Errno 104]",
        "[Errno 110]",
        "[Errno 111]",
        // Negative getaddrinfo codes: EAI_AGAIN / EAI_NONAME on Linux.
        "[Errno -2]",
        "[Errno -3]",
        // ENETUNREACH / EHOSTUNREACH: the edge host lost its route.
        "[Errno 101]",
        "[Errno 113]",
    ];
    #[cfg(target_os = "macos")]
    const SOCKET_MARKERS: [&str; 7] = [
        "[Errno 54]",
        "[Errno 60]",
        "[Errno 61]",
        // Darwin getaddrinfo codes are positive (EAI_AGAIN=2, EAI_NONAME=8)
        // and share the errno space: [Errno 2] is also ENOENT, so a file
        // error in the terminal line would cost at most two bounded
        // respawns — accepted for a whole connection class that would
        // otherwise never retry.
        "[Errno 2]",
        "[Errno 8]",
        // ENETUNREACH / EHOSTUNREACH.
        "[Errno 51]",
        "[Errno 65]",
    ];
    #[cfg(target_os = "windows")]
    const SOCKET_MARKERS: [&str; 7] = [
        "[WinError 10053]",
        "[WinError 10054]",
        "[WinError 10060]",
        "[WinError 10061]",
        "[WinError 10051]",
        "[WinError 10065]",
        "[Errno 11001]",
    ];
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    const SOCKET_MARKERS: [&str; 0] = [];
    // English wording CPython/the OS emits on English locales; kept for them
    // in addition to the numeric forms above.
    const TEXT_MARKERS: [&str; 3] = [
        "Connection reset by peer",
        "Connection aborted",
        "timed out",
    ];

    // Only the terminal error decides: yt-dlp prints its own recoverable
    // transport warnings ("Connection reset... Retrying (3/10)") before a
    // run can end on an unrelated fatal error, and scanning the whole tail
    // would retry a deterministic failure (a terminal HTTP 403, say). A
    // non-zero exit without any `ERROR:` line (a sidecar crash) is not a
    // transport failure either: respawning it is speculative.
    let Some(terminal) = stderr_tail
        .lines()
        .rev()
        .find(|line| line.trim_start().starts_with("ERROR:"))
    else {
        return false;
    };
    SSL_MARKERS
        .iter()
        .chain(SHORT_READ_MARKERS.iter())
        .chain(SOCKET_MARKERS.iter())
        .chain(TEXT_MARKERS.iter())
        .any(|marker| terminal.contains(marker))
}

/// One failed spawn. Only `Transport` failures are worth another process:
/// a fresh extraction lands on a different CDN node.
enum AttemptError {
    /// The connection died mid-run.
    Transport(AppError),
    /// yt-dlp exited non-zero; the wrapped error carries its stderr tail.
    YtDlpFailed(AppError),
    /// Anything a fresh spawn would reproduce — local failures (unmerged
    /// streams, missing output path, I/O), stop requests, spawn I/O.
    Fatal(AppError),
}

/// Local failures default to `Fatal`: `?` on an `AppError` must never earn a
/// retry. The status check is the one place that chooses `Transport`.
impl From<AppError> for AttemptError {
    fn from(err: AppError) -> Self {
        AttemptError::Fatal(err)
    }
}

/// One spawn's inputs, fixed across retries.
#[derive(Clone, Copy)]
struct Attempt<'a> {
    cfg: &'a YtDlpConfig,
    job_id: &'a str,
    token: u64,
    url: &'a str,
    selector: &'a str,
    extract_audio: Option<&'a str>,
    format_sort: bool,
    include_js_runtime: bool,
    output_spec: &'a Path,
    output_dir: &'a Path,
    cookies_path: Option<&'a Path>,
    children: &'a DownloadChildren,
    stop_flags: &'a StopFlags,
}

/// The terminal yt-dlp error is the only one that decides — an earlier
/// recoverable line must not turn an unrelated failure into the upower hint.
/// Same last-`ERROR:` rule as `is_transport_failure`; the stored copy prefixes
/// its first line with `yt-dlp 下载失败:`, so `ERROR:` is matched inside a line.
fn terminal_error_line(message: &str) -> Option<&str> {
    message
        .lines()
        .rev()
        .find_map(|line| line.find("ERROR:").map(|i| &line[i..]))
}

/// The exact rejection a Bilibili preview-only (充电专属) response produces
/// when the selector wants an audio-only stream.
fn is_missing_bilibili_format(message: &str) -> bool {
    terminal_error_line(message)
        .map(|line| {
            line.contains("[BiliBili]") && line.contains("Requested format is not available")
        })
        .unwrap_or(false)
}

const UPOWER_EXCLUSIVE_MESSAGE: &str = "该视频为充电专属视频，当前账号未充电或没有观看权限，B 站仅提供试看片段，无法下载。请为该 UP 主充电后重试；若已充电，请重新登录。";

/// The original message when this failure is worth probing, None otherwise.
fn upower_probe_needed<'a>(err: &'a crate::error::AppError, url: &str) -> Option<&'a str> {
    let crate::error::AppError::Message(message) = err else {
        return None;
    };
    if !is_missing_bilibili_format(message)
        || crate::resolve_cache::extract_bilibili_id(url).is_none()
    {
        return None;
    }
    Some(message)
}

fn upower_hint(state: Option<crate::bilibili_view::UpowerState>) -> Option<&'static str> {
    match state {
        Some(crate::bilibili_view::UpowerState {
            exclusive: true,
            playable: false,
        }) => Some(UPOWER_EXCLUSIVE_MESSAGE),
        _ => None,
    }
}

fn upower_replacement(
    message: &str,
    job_id: &str,
    state: Option<crate::bilibili_view::UpowerState>,
) -> Option<crate::error::AppError> {
    let hint = upower_hint(state)?;
    tracing::warn!(target: "core", "download: 充电专属视频无法下载 {job_id}：{message}");
    Some(crate::error::AppError::Message(hint.into()))
}

/// Probe-agnostic core: the probe is awaited only after the message and URL
/// guards pass, so unrelated failures never touch the network.
async fn explain_format_failure_with<F>(
    err: crate::error::AppError,
    url: &str,
    job_id: &str,
    probe: F,
) -> crate::error::AppError
where
    F: std::future::Future<Output = Option<crate::bilibili_view::UpowerState>>,
{
    let Some(message) = upower_probe_needed(&err, url) else {
        return err;
    };
    let state = probe.await;
    upower_replacement(message, job_id, state).unwrap_or(err)
}

/// Read the materialized Netscape jar and build the Bilibili cookie header;
/// None when the jar is absent/unreadable or carries no usable cookies.
fn cookie_header_from_jar(path: &std::path::Path) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    let cookies = crate::cookies::parse_netscape_cookies(&text).ok()?;
    let header = crate::cookies::cookie_header_for_bilibili(&cookies);
    (!header.is_empty()).then_some(header)
}

/// Replace the raw format rejection with actionable copy when the video is
/// upower-exclusive and this session cannot play it. Every other error and
/// any probe failure keep the original text.
async fn explain_format_failure(
    err: crate::error::AppError,
    url: &str,
    job_id: &str,
    cookies_path: Option<&std::path::Path>,
) -> crate::error::AppError {
    if upower_probe_needed(&err, url).is_none() {
        return err;
    }
    let header = cookies_path.and_then(cookie_header_from_jar);
    explain_format_failure_with(
        err,
        url,
        job_id,
        crate::bilibili_view::probe_upower_state(url, header.as_deref()),
    )
    .await
}

/// Spawn yt-dlp to download a single video and stream progress from stdout/stderr.
///
/// Transport failures (the CDN node died mid-transfer) are retried with a
/// fresh spawn: yt-dlp's extraction runs again and can land on a working
/// node, which its own same-URL retries can never reach.
pub async fn download(
    req: DownloadRequest<'_>,
    on_progress: impl Fn(ProgressUpdate) + Send,
) -> AppResult<PathBuf> {
    // Every yt-dlp spawn below (the tier probe and each `download_once`) is
    // gated on the sidecar digest verdict at its spawn entry point.
    let DownloadRequest {
        cfg,
        platform,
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
    let platform = Platform::parse(platform)
        .ok_or_else(|| AppError::Message(format!("不支持的平台: {platform}")))?;
    // YouTube never carries the Bilibili cookie jar, even if a caller passed it.
    let cookies_path = if platform == Platform::YouTube {
        None
    } else {
        cookies_path
    };

    if !cfg.yt_dlp_path.exists() {
        return Err(AppError::Message(missing_yt_dlp_message()));
    }
    if platform == Platform::YouTube {
        ensure_js_runtime_ready(cfg).await?;
        if audio_format == Some("flac") {
            return Err(AppError::Message(
                "YouTube 没有 Hi-Res 无损音源，无法下载 FLAC".into(),
            ));
        }
    }

    #[cfg(not(debug_assertions))]
    {
        if cfg.ffmpeg_path.is_none() {
            return Err(AppError::Message(
                "安装包缺少下载组件（ffmpeg）。请重新安装影取。".into(),
            ));
        }
    }

    let url = canonicalize_for_ytdlp(url)?;

    let output_spec = output_dir.join(output_template);
    let mut plan = download_format_plan(platform, format_id, audio_format);
    // Audio tiers from the playurl path are `bestaudio[abr<=N]` caps derived
    // from playurl bandwidths, but yt-dlp resolves them against its own format
    // table at download time. If that table lacks a matching stream the cap
    // falls through to `bestaudio` and the user silently gets the highest tier
    // under a low-tier label. Pin the cap to the exact format id yt-dlp
    // reports whenever possible so the tier label matches reality.
    let wants_flac = audio_format == Some("flac");
    if plan.extract_audio.is_some()
        && (audio_tier_cap(format_id).is_some() || wants_flac)
        && let Some(json) = fetch_json_for_job(
            children,
            cfg,
            &url,
            cookies_path,
            job_id,
            token,
            platform == Platform::YouTube,
            stop_flags,
        )
        .await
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
    let attempt = Attempt {
        cfg,
        job_id,
        token,
        url: &url,
        selector: &plan.selector,
        extract_audio: plan.extract_audio.as_deref(),
        format_sort: should_apply_format_sort(platform, &plan.selector),
        include_js_runtime: platform == Platform::YouTube,
        output_spec: &output_spec,
        output_dir,
        cookies_path,
        children,
        stop_flags,
    };

    let mut on_progress = on_progress;
    let mut attempts = 0u32;
    loop {
        attempts += 1;
        match download_once(&attempt, &mut on_progress).await {
            Ok(path) => return Ok(path),
            Err(AttemptError::Fatal(err)) => {
                if let Some(kind) = stop_kind_of(stop_flags, job_id) {
                    return Err(stop_err(kind));
                }
                // Local failures carry their own actionable copy (e.g. the
                // unmerged/ffmpeg reinstall guidance); only yt-dlp stderr is
                // classified into YouTube copy.
                if platform == Platform::YouTube {
                    return Err(err);
                }
                return Err(explain_format_failure(err, &url, job_id, cookies_path).await);
            }
            Err(AttemptError::YtDlpFailed(err)) => {
                if let Some(kind) = stop_kind_of(stop_flags, job_id) {
                    return Err(stop_err(kind));
                }
                if platform == Platform::YouTube {
                    let raw = err.to_string();
                    tracing::warn!(
                        target: "core",
                        "download: YouTube 原始错误: {}",
                        crate::activity_log::clean_log_message(&raw)
                    );
                    return Err(AppError::Message(youtube_error_message(&raw)));
                }
                return Err(explain_format_failure(err, &url, job_id, cookies_path).await);
            }
            Err(AttemptError::Transport(err)) => {
                if attempts >= DOWNLOAD_ATTEMPTS {
                    let raw = err.to_string();
                    let err = if platform == Platform::YouTube {
                        tracing::warn!(
                            target: "core",
                            "download: YouTube 传输重试耗尽: {}",
                            crate::activity_log::clean_log_message(&raw)
                        );
                        youtube_error_message(&raw)
                    } else {
                        raw
                    };
                    return Err(AppError::Message(format!(
                        "{err}（网络连接反复中断，已自动重试 {} 次，请稍后重试）",
                        DOWNLOAD_ATTEMPTS - 1
                    )));
                }
                tracing::info!(
                    target: "core",
                    "download: 传输中断，重新解析后重试 {job_id}（第 {attempts} 次）"
                );
                wait_before_retry(stop_flags, job_id).await?;
            }
        }
    }
}

/// The retry wait between transport-failure spawns, sliced so a stop request
/// is noticed within one poll interval: a paused job must not sit out the
/// whole wait, and must never respawn after the flag lands.
async fn wait_before_retry(stop_flags: &StopFlags, job_id: &str) -> AppResult<()> {
    let deadline = tokio::time::Instant::now() + RETRY_BACKOFF;
    loop {
        if let Some(kind) = stop_kind_of(stop_flags, job_id) {
            return Err(stop_err(kind));
        }
        if tokio::time::Instant::now() >= deadline {
            return Ok(());
        }
        tokio::time::sleep(RETRY_BACKOFF_SLICE).await;
    }
}

/// One spawn of the yt-dlp download. Everything a retry reproduces exactly —
/// the selector, the output spec, the stop flags — comes from `Attempt`; the
/// per-spawn state (child, streams, stderr tail, final path) lives here. The
/// callback is borrowed mutably rather than shared: a shared borrow across
/// an await would demand `Sync`, the callback is only `Send`, and `&mut F`
/// stays `Send` whenever `F` does.
async fn download_once<F: Fn(ProgressUpdate) + Send>(
    attempt: &Attempt<'_>,
    on_progress: &mut F,
) -> Result<PathBuf, AttemptError> {
    let Attempt {
        cfg,
        job_id,
        token,
        url,
        selector,
        extract_audio,
        format_sort,
        include_js_runtime,
        output_spec,
        output_dir,
        cookies_path,
        children,
        stop_flags,
    } = *attempt;
    // Gate each spawn (retries included): the pins vouch for the shipped
    // binary, and a mismatch means whatever is on disk is not it. The verdict
    // is cached after startup, so this is a map lookup per spawn.
    crate::sidecar::ensure_digest_ok(crate::sidecar::TOOL_YT_DLP)
        .await
        .map_err(AppError::Message)?;
    let mut cmd = cfg_command(cfg, cookies_path, include_js_runtime);
    cmd.arg("-f").arg(selector);
    // Bilibili DASH selectors resolve through bestvideo[...]; sort by
    // resolution then bitrate. YouTube selectors are already exact/fallback
    // chains built in resolve and keep yt-dlp's default ordering.
    if format_sort {
        cmd.arg("--format-sort").arg("res,tbr");
    }
    if let Some(fmt) = extract_audio {
        cmd.arg("-x").arg("--audio-format").arg(fmt);
    }
    cmd.arg("-o")
        .arg(output_spec)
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
        .arg("after_move:filepath")
        // A dead node never recovers on the same URL; the app-level retry
        // re-extracts instead, so keep the doomed attempt short.
        .arg("--retries")
        .arg(SAME_URL_RETRIES.to_string())
        .arg("--fragment-retries")
        .arg(SAME_URL_RETRIES.to_string());

    arg_url(&mut cmd, url);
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
        return Err(stop_err(kind).into());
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
            _ = tokio::time::sleep(RETRY_BACKOFF_SLICE) => {
                if let Some(kind) = stop_kind_of(stop_flags, job_id) {
                    kill_registered_child(children, job_id, token).await;
                    return Err(stop_err(kind).into());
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
                        return Err(AppError::Message(format!("读取 yt-dlp 输出失败: {e}")).into());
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
                        return Err(AppError::Message(format!("读取 yt-dlp 进度失败: {e}")).into());
                    }
                }
            }
        }
    }

    let (mut child, in_flight) = take_child(children, job_id, token)?;
    let status = child
        .wait()
        .await
        .map_err(|e| AppError::Message(format!("等待 yt-dlp 结束失败: {e}")))?;
    // The child is reaped; only the kill paths need the exit teardown's wait.
    drop(in_flight);

    if !status.success() {
        let detail = stderr_tail.trim();
        let msg = if detail.is_empty() {
            "yt-dlp 下载失败".to_string()
        } else {
            format!("yt-dlp 下载失败: {detail}")
        };
        let err = AppError::Message(msg);
        // A dead connection earns a fresh spawn (new playurl, new CDN node);
        // a rejected request or a local failure would fail the same way.
        return Err(if is_transport_failure(&stderr_tail) {
            AttemptError::Transport(err)
        } else {
            AttemptError::YtDlpFailed(err)
        });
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
        )
        .into());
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
    /// Kills that took an entry off the map and have not finished yet: the
    /// exit teardown waits on this count before the process ends.
    in_flight_kills: Mutex<usize>,
    in_flight_kills_done: std::sync::Condvar,
    /// Highest request id claimed per platform (see
    /// [`Self::note_active_request`]). Metadata probes run in spawned tasks
    /// holding an `Arc<ChildRegistry>`, so they can consult this owned mirror
    /// of the platform's active claim without borrowing the caller's atomic.
    active_bilibili_request: std::sync::atomic::AtomicU64,
    active_youtube_request: std::sync::atomic::AtomicU64,
}

impl ChildRegistry {
    pub(crate) fn new() -> Self {
        Self {
            map: Mutex::new(HashMap::new()),
            sealed: std::sync::atomic::AtomicBool::new(false),
            in_flight_kills: Mutex::new(0),
            in_flight_kills_done: std::sync::Condvar::new(),
            active_bilibili_request: std::sync::atomic::AtomicU64::new(0),
            active_youtube_request: std::sync::atomic::AtomicU64::new(0),
        }
    }

    /// Record a claimed request id for `platform`; ids only move forward, so a
    /// late note from an older claim cannot lower the mirror.
    pub(crate) fn note_active_request(&self, platform: &str, request_id: u64) {
        let slot = match platform {
            "bilibili" => &self.active_bilibili_request,
            "youtube" => &self.active_youtube_request,
            _ => return,
        };
        slot.fetch_max(request_id, std::sync::atomic::Ordering::SeqCst);
    }

    /// Highest claimed request id for `platform` (0 before any claim).
    pub(crate) fn active_request(&self, platform: &str) -> u64 {
        match platform {
            "bilibili" => self
                .active_bilibili_request
                .load(std::sync::atomic::Ordering::SeqCst),
            "youtube" => self
                .active_youtube_request
                .load(std::sync::atomic::Ordering::SeqCst),
            _ => 0,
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

    /// Count a child just taken off the map whose group kill has not
    /// finished. Call while holding the map lock: the exit teardown waits
    /// for this count after sealing, and a child taken before its sweep must
    /// already be counted for that wait to cover it.
    fn note_in_flight(self: &Arc<Self>) -> InFlightKill {
        let mut count = match self.in_flight_kills.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        *count += 1;
        InFlightKill {
            registry: Arc::clone(self),
        }
    }

    /// Wait up to `timeout` for every noted in-flight kill to finish,
    /// reporting whether the count drained. Call it after the exit sweep: a
    /// kill already taken off the map stops the group first and only then
    /// sends the SIGKILL, and the process ends without waiting for the
    /// blocking pool, so a kill cut off in between would leave the group
    /// frozen forever.
    pub(crate) fn wait_for_in_flight_kills(&self, timeout: std::time::Duration) -> bool {
        let deadline = std::time::Instant::now() + timeout;
        let mut count = match self.in_flight_kills.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        while *count > 0 {
            let now = std::time::Instant::now();
            if now >= deadline {
                return false;
            }
            count = match self
                .in_flight_kills_done
                .wait_timeout(count, deadline - now)
            {
                Ok((guard, _)) => guard,
                Err(poisoned) => poisoned.into_inner().0,
            };
        }
        true
    }
}

/// Marks a child taken off the registry whose group kill is still in
/// flight until dropped. Every path that removes a child to kill or to
/// decide on killing it keeps one, so the exit teardown's bounded wait
/// covers the window between the SIGSTOP and the SIGKILL.
pub(crate) struct InFlightKill {
    registry: Arc<ChildRegistry>,
}

impl Drop for InFlightKill {
    fn drop(&mut self) {
        let mut count = match self.registry.in_flight_kills.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        *count -= 1;
        self.registry.in_flight_kills_done.notify_all();
    }
}

/// How long the exit teardown waits for in-flight kills to finish: ample
/// for the stop-settle rounds (Linux runs a second round over corpses)
/// while keeping quit bounded if a blocking task is wedged.
pub(crate) const EXIT_IN_FLIGHT_KILL_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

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
    child: tokio::process::Child,
) -> AppResult<()> {
    let mut guard = children
        .lock()
        .map_err(|e| AppError::Message(format!("download registry lock poisoned: {e}")))?;
    if children.is_sealed() {
        drop(guard);
        kill_sealed_child(child);
        return Err(AppError::Message("应用正在退出，下载已停止".into()));
    }
    guard.insert(job_id.to_string(), RegisteredChild { token, child });
    Ok(())
}

/// Run `kill` where it cannot park an async worker. A kill that blocks on the
/// OS (`blocking`: the Windows `taskkill` spawn-wait) goes to the blocking
/// pool whenever a runtime drives the calling thread — the rule
/// [`kill_entry_async`] encodes; without a runtime it runs inline, as a
/// fire-and-forget kill always does.
fn dispatch_kill(blocking: bool, kill: impl FnOnce() + Send + 'static) {
    if blocking && let Ok(runtime) = tokio::runtime::Handle::try_current() {
        runtime.spawn_blocking(kill);
    } else {
        kill();
    }
}

/// Kill a child refused by a sealed registry. The callers are synchronous and
/// the app is exiting: the process can end the moment the exit handler
/// returns and does not wait for the blocking pool, so the kill has to be
/// issued before this returns. Unix therefore sends the plain group SIGKILL
/// inline — no stop-settle round, which would open a window where the process
/// exits between the SIGSTOP and the SIGKILL and leaves the group frozen
/// forever. On Windows the `taskkill` spawn-wait is handed to the blocking
/// pool whenever a runtime is driving, instead of parking the async worker
/// that is registering.
fn kill_sealed_child(child: tokio::process::Child) {
    dispatch_kill(cfg!(windows), move || {
        let mut child = child;
        #[cfg(unix)]
        let _ = kill_child_process_tree_now(&mut child);
        #[cfg(windows)]
        let _ = kill_child_process_tree(&mut child);
    })
}

/// Registration-key prefixes owned by `platform`: its resolve/probe runs
/// plus its list fallbacks (`meta:space:` for Bilibili, `meta:list:youtube:`
/// for YouTube). A sweep only reaps its own platform's registrations so
/// Bilibili and YouTube never cancel each other.
fn platform_meta_prefixes(platform: &str) -> Vec<String> {
    let mut prefixes = vec![
        format!("meta:resolve:{platform}:"),
        format!("meta:probe:{platform}:"),
    ];
    match Platform::parse(platform) {
        Some(Platform::Bilibili) => prefixes.push("meta:space:".to_string()),
        Some(Platform::YouTube) => prefixes.push("meta:list:youtube:".to_string()),
        None => {}
    }
    prefixes
}

/// Remove and kill registered children whose key starts with one of
/// `prefixes`. When `before_seq` is set, only entries stamped with a lower
/// metadata sequence are reaped: an entry registered at or after the
/// snapshot belongs to a newer request and must survive.
async fn kill_meta_children(
    prefixes: &[String],
    children: &DownloadChildren,
    before_seq: Option<u64>,
) -> usize {
    let victims: Vec<(RegisteredChild, InFlightKill)> = {
        // Poison recovery, same rule as kill_download: a panicked writer must
        // not leave a superseded parse running.
        let mut guard = match children.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        let keys: Vec<String> = guard
            .keys()
            .filter(|k| {
                if !prefixes.iter().any(|prefix| k.starts_with(prefix)) {
                    return false;
                }
                match before_seq {
                    None => true,
                    Some(limit) => k
                        .rsplit_once(':')
                        .and_then(|(_, seq)| seq.parse::<u64>().ok())
                        .is_some_and(|seq| seq < limit),
                }
            })
            .cloned()
            .collect();
        keys.into_iter()
            .filter_map(|k| guard.remove(&k))
            .map(|entry| {
                let in_flight = children.note_in_flight();
                (entry, in_flight)
            })
            .collect()
    };
    let killed = victims.len();
    for (entry, in_flight) in victims {
        kill_entry_async(entry.child, in_flight).await;
    }
    killed
}

/// Kill in-flight resolve/probe children for `platform` (or the whole
/// `meta:*` family when `None`, used by tests), including the platform's
/// list fallbacks (`meta:space:` / `meta:list:youtube:`). Production purpose
/// strings are `resolve:<platform>`, `probe:<platform>`, plus those list
/// runs; a new resolve only sweeps its own platform's registrations so
/// Bilibili and YouTube never cancel each other. The full yt-dlp parse is
/// the most expensive call in the app, and letting a superseded request run
/// to completion burns CPU/bandwidth for a result whose consumer is already
/// gone. `before_seq` bounds the sweep to entries registered before the
/// caller's claim snapshot (see [`meta_seq_snapshot`]); token is always 0
/// for these registrations.
pub(crate) async fn kill_stale_resolves(
    children: &DownloadChildren,
    platform: Option<&str>,
    before_seq: Option<u64>,
) -> usize {
    let prefixes = match platform {
        Some(name) => platform_meta_prefixes(name),
        None => vec!["meta:".to_string()],
    };
    kill_meta_children(&prefixes, children, before_seq).await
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
        guard.remove(job_id).map(|entry| {
            let in_flight = children.note_in_flight();
            (entry, in_flight)
        })
    };
    if let Some((entry, in_flight)) = entry {
        kill_entry_async(entry.child, in_flight).await;
        return true;
    }
    false
}

/// Take back the child this run registered, with the in-flight mark the
/// exit teardown waits on until the child is waited for or killed. An entry
/// another run registered under the same job id stays put: dropping an
/// adopted child would kill it (`kill_on_drop`), tearing down a healthy
/// resumed download.
fn take_child(
    children: &DownloadChildren,
    job_id: &str,
    token: u64,
) -> AppResult<(tokio::process::Child, InFlightKill)> {
    take_entry(children, job_id, token).map(|(entry, in_flight)| (entry.child, in_flight))
}

/// [`take_child`] keeping the whole entry, for the callers that kill it
/// through [`kill_entry_async`].
fn take_entry(
    children: &DownloadChildren,
    job_id: &str,
    token: u64,
) -> AppResult<(RegisteredChild, InFlightKill)> {
    let mut guard = children
        .lock()
        .map_err(|e| AppError::Message(format!("download registry lock poisoned: {e}")))?;
    match guard.get(job_id) {
        Some(entry) if entry.token == token => {
            let entry = guard.remove(job_id).expect("the entry was just observed");
            let in_flight = children.note_in_flight();
            Ok((entry, in_flight))
        }
        _ => Err(AppError::Message("yt-dlp 进程已结束".into())),
    }
}

/// Outcome of killing a job's process tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KillOutcome {
    /// No live child was registered for the job.
    NoChild,
    /// The tree-wide kill landed: Windows `taskkill /T` succeeded, or the
    /// Unix group SIGKILL was accepted (after the stop-settle-kill rounds on
    /// the async and blocking paths, or directly for the synchronous sealed
    /// kill at exit). It separates the tree kill from the direct-child
    /// fallback; a process that keeps forking at the exact instant of the
    /// last signal can still outrace it.
    TreeKillLanded,
    /// Only the direct child could be signalled (the `start_kill` fallback);
    /// grandchildren may survive it.
    DirectChildOnly,
}

/// Kill and unregister whatever child is registered for this job. Async so the
/// blocking kill never parks the caller's thread (an async command's worker
/// during cancel/pause, or a runner's task). The registry lock is released
/// before the kill: a std mutex guard must not live across the await.
pub async fn kill_download(children: &DownloadChildren, job_id: &str) -> KillOutcome {
    let entry = {
        // Poison recovery, same rule as kill_download_blocking: a panicked
        // writer must not hide a live child behind "NoChild" — cancel treats
        // NoChild as "nothing is writing" and wipes the work dir under it.
        let mut guard = match children.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        guard.remove(job_id).map(|entry| {
            let in_flight = children.note_in_flight();
            (entry, in_flight)
        })
    };
    match entry {
        Some((entry, in_flight)) => {
            if kill_entry_async(entry.child, in_flight).await {
                KillOutcome::TreeKillLanded
            } else {
                KillOutcome::DirectChildOnly
            }
        }
        None => KillOutcome::NoChild,
    }
}

/// Blocking variant of `kill_download` for the exit teardown: it runs on the
/// main thread with no async runtime to await on, and must not leave the
/// process tree behind. The kill — on Unix the stop-settle rounds included —
/// runs inline.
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

/// Kill one taken child's whole process tree off the registry lock. The kill
/// blocks on the OS on both platforms — `taskkill` on Windows, the group
/// stop-settle on Unix — so it runs on the blocking pool instead of parking
/// an async worker; the in-flight mark is released only after the kill
/// returns, keeping the exit teardown waiting for the group SIGKILL.
/// Returns whether the group kill landed.
async fn kill_entry_async(mut child: tokio::process::Child, in_flight: InFlightKill) -> bool {
    tokio::task::spawn_blocking(move || {
        let landed = kill_child_process_tree(&mut child);
        drop(in_flight);
        landed
    })
    .await
    .unwrap_or(false)
}

/// Terminate yt-dlp and any children (e.g. ffmpeg), reporting whether the
/// tree-wide kill landed. On Windows `Child::start_kill` only kills the root
/// process and leaves downloads running in the tree.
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
            // the group kill reaches the PyInstaller second stage and ffmpeg.
            // Only a group kill that landed returns true; a failed one (e.g. a
            // sandbox denying negative-pid signals) falls through so the direct
            // child is still signalled instead of reporting a kill that never
            // landed.
            if kill_process_group(pid as i32) {
                return true;
            }
        }
    }
    let _ = child.start_kill();
    false
}

/// [`kill_child_process_tree`] for a child refused by the sealed registry:
/// the app is exiting and the process may end at any moment, so there is no
/// room for a stop-settle round (an exit between the SIGSTOP and the
/// SIGKILL would leave the group frozen forever). Unix sends the plain group
/// SIGKILL inline — the same call the exit path always made — and
/// [`kill_sealed_child`] runs it before returning. This keeps that path's
/// residual race on purpose: a fork already in flight at the signal still
/// escapes, but the refused child was just spawned and is normally not
/// forking yet, whereas a settle round here could freeze the group at exit.
#[cfg(unix)]
fn kill_child_process_tree_now(child: &mut tokio::process::Child) -> bool {
    if let Some(pid) = child.id()
        && signal_process_group(pid as i32, libc::SIGKILL)
    {
        return true;
    }
    let _ = child.start_kill();
    false
}

/// How long a SIGSTOPped group is left to settle before the group SIGKILL:
/// long enough for a fork already in flight to finish inside the stopped
/// group, short enough that cancel and pause still feel immediate.
#[cfg(unix)]
const GROUP_STOP_SETTLE: std::time::Duration = std::time::Duration::from_millis(50);

/// Signal the process group `pgid`, reporting whether the call succeeded.
#[cfg(unix)]
fn signal_process_group(pgid: i32, signal: i32) -> bool {
    // SAFETY: every kill(2) goes through here with a negative pid, which
    // targets the process group the child we spawned leads (process_group(0)
    // at spawn); it never names this process or an unrelated group.
    let result = unsafe { libc::kill(-pgid, signal) };
    result == 0
}

/// Stop and kill the process group `pgid` (the direct child leads it,
/// spawned with `process_group(0)`), reporting whether the group kill landed.
///
/// SIGKILL reaches only the members that exist when the walk runs. A member
/// that is inside `fork()` at that instant dies, and the child it is
/// creating is born after the walk, inherits the group and keeps running as
/// an orphan holding the pipes its parent left open. Freezing the group
/// with SIGSTOP first stops every member from running user code — an
/// in-flight fork finishes inside the stopped group — and the SIGKILL after
/// the settle wait covers the new member too.
///
/// A `true` return means the group SIGKILL landed. The retry is bounded at
/// one extra round, so a tree that keeps forking at the exact instant of
/// every kill can still race a round: the rounds shrink that window, they do
/// not prove the absence of descendants.
#[cfg(unix)]
fn kill_process_group(pgid: i32) -> bool {
    if !signal_process_group(pgid, libc::SIGSTOP) {
        // Nothing could be stopped (the group is gone, or the stop was
        // refused): the plain group SIGKILL is the pre-existing fallback.
        return signal_process_group(pgid, libc::SIGKILL);
    }
    std::thread::sleep(GROUP_STOP_SETTLE);
    if !signal_process_group(pgid, libc::SIGKILL) {
        // Never leave the group frozen behind a kill that did not land.
        let _ = signal_process_group(pgid, libc::SIGCONT);
        return false;
    }
    // A member forked while the SIGSTOP was being taken never saw the stop:
    // if it was itself mid-fork when the SIGKILL landed, its child missed
    // both signals. Anything still answering in the group (such a survivor,
    // or a member not yet reaped) gets one more full stop-settle-kill round.
    // On Linux unreaped corpses still answer 0, so the round usually runs
    // over corpses there and costs one more settle; only macOS answers
    // EPERM for a zombie-only group and skips it.
    if signal_process_group(pgid, 0) && signal_process_group(pgid, libc::SIGSTOP) {
        std::thread::sleep(GROUP_STOP_SETTLE);
        if !signal_process_group(pgid, libc::SIGKILL) {
            // The first kill already landed and proved the permission, so a
            // failure here is never a live member refusing the signal: the
            // members stopped above were on their way out and are corpses
            // now (macOS answers EPERM for a zombie-only group). Release any
            // stop that took and keep the landed outcome.
            let _ = signal_process_group(pgid, libc::SIGCONT);
        }
    }
    true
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
                deno_path: None,
            },
            None,
            false,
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
    fn cfg_command_passes_explicit_deno_js_runtime() {
        let deno = PathBuf::from("/bundled/deno");
        let cfg = YtDlpConfig {
            yt_dlp_path: PathBuf::from("/nonexistent/yt-dlp"),
            ffmpeg_path: None,
            deno_path: Some(deno.clone()),
        };
        let args = command_args(&cfg_command(&cfg, None, true));
        let pos = args
            .iter()
            .position(|a| a == "--js-runtimes")
            .expect("--js-runtimes must be passed");
        assert_eq!(args[pos + 1], format!("deno:{}", deno.display()));
        assert!(args.iter().all(|a| a != "--remote-components"));
    }

    #[test]
    fn cfg_command_omits_js_runtime_when_deno_is_unresolved() {
        let cfg = YtDlpConfig {
            yt_dlp_path: PathBuf::from("/nonexistent/yt-dlp"),
            ffmpeg_path: None,
            deno_path: None,
        };
        let args = command_args(&cfg_command(&cfg, None, true));
        assert!(!args.iter().any(|a| a == "--js-runtimes"));
    }

    #[cfg(unix)]
    #[test]
    fn cfg_command_preserves_non_utf8_deno_path() {
        use std::os::unix::ffi::{OsStrExt, OsStringExt};
        let raw = b"/tmp/deno-\xff".to_vec();
        let path = PathBuf::from(std::ffi::OsString::from_vec(raw.clone()));
        let cfg = YtDlpConfig {
            yt_dlp_path: PathBuf::from("/nonexistent/yt-dlp"),
            ffmpeg_path: None,
            deno_path: Some(path),
        };
        let cmd = cfg_command(&cfg, None, true);
        let mut args = cmd.as_std().get_args();
        let flag = args.by_ref().find(|a| a.as_bytes() == b"--js-runtimes");
        assert!(flag.is_some());
        let runtime = args.next().expect("runtime value");
        let mut expected = b"deno:".to_vec();
        expected.extend_from_slice(&raw);
        assert_eq!(runtime.as_bytes(), expected.as_slice());
    }

    #[test]
    fn sort_formats_breaks_equal_tbr_ties_by_format_id() {
        let make = |id: &str| FormatOption {
            format_id: id.into(),
            label: id.into(),
            height: None,
            fps: None,
            tbr: Some(128.0),
            hires: false,
        };
        let mut formats = vec![make("b"), make("a"), make("c")];
        sort_formats_by_quality(&mut formats);
        let ids: Vec<&str> = formats.iter().map(|f| f.format_id.as_str()).collect();
        assert_eq!(ids, ["a", "b", "c"]);
    }

    #[test]
    fn cfg_command_omits_js_runtime_for_bilibili_even_with_deno_configured() {
        let cfg = YtDlpConfig {
            yt_dlp_path: PathBuf::from("/nonexistent/yt-dlp"),
            ffmpeg_path: None,
            deno_path: Some(PathBuf::from("/bundled/deno")),
        };
        let args = command_args(&cfg_command(&cfg, None, false));
        assert!(!args.iter().any(|a| a == "--js-runtimes"));
    }

    #[test]
    fn cfg_command_preserves_windows_drive_colon_in_deno_runtime() {
        let deno = PathBuf::from(r"C:\Program Files\Video Fetch\deno.exe");
        let cfg = YtDlpConfig {
            yt_dlp_path: PathBuf::from("/nonexistent/yt-dlp"),
            ffmpeg_path: None,
            deno_path: Some(deno.clone()),
        };
        let args = command_args(&cfg_command(&cfg, None, true));
        let pos = args
            .iter()
            .position(|a| a == "--js-runtimes")
            .expect("--js-runtimes must be passed");
        assert_eq!(
            args[pos + 1],
            format!("deno:{}", deno.display()),
            "the runtime prefix keeps the drive colon; yt-dlp splits on the first colon only"
        );
    }

    #[tokio::test]
    async fn ensure_js_runtime_ready_rejects_missing_deno_with_actionable_message() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = YtDlpConfig {
            yt_dlp_path: PathBuf::from("/nonexistent/yt-dlp"),
            ffmpeg_path: None,
            deno_path: Some(dir.path().join("missing-deno")),
        };
        let err = ensure_js_runtime_ready(&cfg).await.unwrap_err().to_string();
        assert!(err.contains("Deno"), "got: {err}");
        assert!(
            err.contains("fetch_sidecars.py") || err.contains("重新安装"),
            "got: {err}"
        );

        let present = dir.path().join("deno");
        std::fs::write(&present, b"x").unwrap();
        let ok_cfg = YtDlpConfig {
            yt_dlp_path: PathBuf::from("/nonexistent/yt-dlp"),
            ffmpeg_path: None,
            deno_path: Some(present),
        };
        assert!(ensure_js_runtime_ready(&ok_cfg).await.is_ok());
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
    fn maps_youtube_json_sets_platform_youtube() {
        let v = serde_json::json!({
            "id": "dQw4w9WgXcQ",
            "title": "demo",
            "webpage_url": "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
            "formats": [
                {"format_id": "299", "height": 1080, "fps": 60, "vcodec": "avc1.64002A", "acodec": "none", "tbr": 3557.8, "protocol": "https"}
            ]
        });
        let meta = video_meta_from_yt_dlp_json(&v).unwrap();
        assert_eq!(meta.platform, "youtube");
        assert_eq!(meta.id, "dQw4w9WgXcQ");
        assert_eq!(meta.formats.len(), 1);
    }

    #[test]
    fn known_platform_mapping_does_not_fall_back_to_bilibili_for_missing_webpage_url() {
        let v = serde_json::json!({
            "id": "dQw4w9WgXcQ",
            "title": "demo",
            "formats": [
                {"format_id": "299", "height": 1080, "fps": 60, "vcodec": "avc1.64002A", "acodec": "none", "tbr": 3557.8, "protocol": "https"}
            ]
        });
        let meta = map_video_meta(&v, Some(Platform::YouTube)).unwrap();
        assert_eq!(meta.platform, "youtube");
        assert!(meta.formats[0].format_id.contains('+'));
        let live = serde_json::json!({
            "id": "dQw4w9WgXcQ",
            "title": "demo",
            "live_status": "is_live",
            "formats": []
        });
        let err = map_video_meta(&live, Some(Platform::YouTube))
            .unwrap_err()
            .to_string();
        assert!(err.contains("正在直播"), "got: {err}");
    }

    #[test]
    fn youtube_formats_collapse_heights_codecs_and_build_selectors() {
        let v = serde_json::json!({
            "id": "dQw4w9WgXcQ",
            "title": "demo",
            "webpage_url": "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
            "live_status": "not_live",
            "formats": [
                {"format_id": "299", "height": 1080, "fps": 60, "vcodec": "avc1.64002A", "acodec": "none", "tbr": 3557.8, "protocol": "https"},
                {"format_id": "312", "height": 1080, "fps": 60.0, "vcodec": "avc1.64002A", "acodec": "none", "tbr": 7206.0, "protocol": "m3u8_native"},
                {"format_id": "303", "height": 1080, "fps": 60, "vcodec": "vp9", "acodec": "none", "tbr": 3289.5, "protocol": "https"},
                {"format_id": "399", "height": 1080, "fps": 60, "vcodec": "av01.0.09M.08", "acodec": "none", "tbr": 1713.3, "protocol": "https"},
                {"format_id": "137", "height": 1080, "fps": 30, "vcodec": "avc1.640028", "acodec": "none", "tbr": 2500.0, "protocol": "https"},
                {"format_id": "308", "height": 1440, "fps": 60, "vcodec": "vp9", "acodec": "none", "tbr": 6579.0, "protocol": "https"},
                {"format_id": "400", "height": 1440, "fps": 60, "vcodec": "av01", "acodec": "none", "tbr": 4110.0, "protocol": "https"},
                {"format_id": "18", "height": 360, "fps": 30, "vcodec": "avc1.42001E", "acodec": "mp4a.40.2", "tbr": 500.0, "protocol": "https"},
                {"format_id": "999", "height": 720, "vcodec": "avc1", "acodec": "none", "has_drm": true, "protocol": "https"},
                {"format_id": "sb0", "height": 90, "vcodec": "none", "acodec": "none", "protocol": "mhtml"},
                {"format_id": "139", "vcodec": "none", "acodec": "mp4a.40.5", "abr": 48.8, "tbr": 48.8, "protocol": "https"},
                {"format_id": "139-drc", "vcodec": "none", "acodec": "mp4a.40.5", "abr": 48.7, "tbr": 48.7, "protocol": "https"},
                {"format_id": "251-hls", "vcodec": "none", "acodec": "opus", "abr": 128.7, "tbr": 128.7, "protocol": "m3u8_native"},
                {"format_id": "251", "vcodec": "none", "acodec": "opus", "abr": 128.7, "tbr": 128.7, "protocol": "https"},
                {"format_id": "328", "vcodec": "none", "acodec": "ec-3", "abr": 384.0, "tbr": 384.0, "protocol": "https"}
            ]
        });
        let meta = video_meta_from_yt_dlp_json(&v).unwrap();
        assert_eq!(meta.platform, "youtube");
        let labels: Vec<&str> = meta.formats.iter().map(|f| f.label.as_str()).collect();
        assert!(
            labels
                .iter()
                .any(|l| l.contains("1440p60") && l.contains("AV1"))
        );
        assert!(
            labels
                .iter()
                .any(|l| l.contains("1440p60") && l.contains("VP9"))
        );
        assert!(
            labels
                .iter()
                .any(|l| l.contains("1080p60") && l.contains("AVC"))
        );
        assert!(
            labels
                .iter()
                .any(|l| l.contains("1080p60") && l.contains("AV1"))
        );
        assert!(
            !labels.iter().any(|l| l.contains("720p")),
            "DRM must be filtered"
        );
        assert!(
            !labels.iter().any(|l| l.contains("90p")),
            "storyboards must be filtered"
        );
        let avc = meta
            .formats
            .iter()
            .find(|f| f.label.contains("1080p60") && f.label.contains("AVC"))
            .unwrap();
        assert_eq!(
            avc.format_id,
            "299+bestaudio[ext=m4a]/299+bestaudio/bestvideo[height<=1080]+bestaudio[ext=m4a]/bestvideo[height<=1080]+bestaudio/best[height<=1080]"
        );
        let progressive = meta
            .formats
            .iter()
            .find(|f| f.label.contains("360p"))
            .unwrap();
        assert_eq!(progressive.format_id, "18/best[height<=360]");
        assert!(!progressive.format_id.contains("18+bestaudio"));
        assert!(
            meta.formats.iter().all(|f| !f.format_id.starts_with("312")),
            "HLS duplicate must lose to the direct https stream"
        );
        assert_eq!(
            meta.audio_formats
                .iter()
                .map(|f| f.format_id.as_str())
                .collect::<Vec<_>>(),
            ["251", "139"]
        );
        assert!(meta.audio_formats.iter().all(|f| !f.hires));
    }

    #[test]
    fn youtube_hdr_variant_wins_tie_without_being_silently_dropped() {
        let v = serde_json::json!({
            "id": "dQw4w9WgXcQ",
            "title": "hdr",
            "webpage_url": "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
            "formats": [
                {"format_id": "399", "height": 1080, "fps": 60, "vcodec": "av01", "acodec": "none", "tbr": 1713.0, "dynamic_range": "SDR", "protocol": "https"},
                {"format_id": "700", "height": 1080, "fps": 60, "vcodec": "av01", "acodec": "none", "tbr": 1500.0, "dynamic_range": "HDR10", "protocol": "https"}
            ]
        });
        let meta = video_meta_from_yt_dlp_json(&v).unwrap();
        assert_eq!(meta.formats.len(), 1);
        assert_eq!(meta.formats[0].height, Some(1080));
        assert!(meta.formats[0].label.contains("HDR10"));
        assert!(meta.formats[0].format_id.starts_with("700+"));
    }

    #[test]
    fn bilibili_only_selectors_get_format_sort_override() {
        assert!(should_apply_format_sort(
            Platform::Bilibili,
            "bestvideo[height<=1080]+bestaudio/best"
        ));
        assert!(!should_apply_format_sort(
            Platform::YouTube,
            "bestvideo[height<=1080]+bestaudio/best"
        ));
        assert!(!should_apply_format_sort(
            Platform::Bilibili,
            "80+bestaudio"
        ));
        assert!(!should_apply_format_sort(
            Platform::YouTube,
            "299+bestaudio[ext=m4a]/299+bestaudio/best"
        ));
    }

    #[test]
    fn youtube_live_status_container_vods_are_handled() {
        for (status, is_live, needle) in [
            ("is_live", true, "正在直播"),
            ("is_live", false, "正在直播"),
            ("is_upcoming", false, "尚未开始首播"),
            ("post_live", false, "回放尚未生成"),
        ] {
            let v = serde_json::json!({
                "id": "dQw4w9WgXcQ",
                "title": "demo",
                "webpage_url": "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
                "live_status": status,
                "is_live": is_live,
                "formats": []
            });
            let err = video_meta_from_yt_dlp_json(&v).unwrap_err().to_string();
            assert!(err.contains(needle), "status {status}/{is_live}: {err}");
        }
        let upcoming = serde_json::json!({
            "id": "dQw4w9WgXcQ",
            "title": "soon",
            "webpage_url": "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
            "live_status": "not_live",
            "is_upcoming": true,
            "formats": []
        });
        let err = video_meta_from_yt_dlp_json(&upcoming)
            .unwrap_err()
            .to_string();
        assert!(err.contains("尚未开始首播"), "got: {err}");

        let empty_replay = serde_json::json!({
            "id": "dQw4w9WgXcQ",
            "title": "replay",
            "webpage_url": "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
            "live_status": "was_live",
            "was_live": true,
            "formats": []
        });
        let err = video_meta_from_yt_dlp_json(&empty_replay)
            .unwrap_err()
            .to_string();
        assert!(err.contains("回放"), "got: {err}");

        let vod = serde_json::json!({
            "id": "dQw4w9WgXcQ",
            "title": "replay",
            "webpage_url": "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
            "live_status": "was_live",
            "was_live": true,
            "formats": [
                {"format_id": "299", "height": 1080, "fps": 60, "vcodec": "avc1.64002A", "acodec": "none", "tbr": 3557.8, "protocol": "https"}
            ]
        });
        assert!(video_meta_from_yt_dlp_json(&vod).is_ok());
    }

    #[test]
    fn youtube_failure_messages_map_to_actionable_chinese() {
        for (raw, expected) in [
            ("ERROR: Sign in to confirm your age", "年龄限制"),
            ("ERROR: Sign in to confirm you're not a bot", "PO Token"),
            (
                "ERROR: Video unavailable. This video is not available in your country",
                "地区",
            ),
            (
                "ERROR: Requested format is not available",
                "未找到可用的下载格式",
            ),
            (
                "ERROR: No supported JavaScript runtime could be found",
                "Deno",
            ),
            ("ERROR: HTTP Error 429: Too Many Requests", "过于频繁"),
            ("ERROR: This video is private", "私享视频"),
            (
                "ERROR: This live event will begin in 2 hours",
                "尚未开始首播",
            ),
            (
                "ERROR: The uploader has not made this video available in your country",
                "地区",
            ),
            (
                "ERROR: This live event has ended. Video unavailable",
                "不可用",
            ),
            ("ERROR: This playlist is private", "播放列表"),
            ("ERROR: Playlist is not available", "播放列表"),
            ("ERROR: This channel does not exist", "频道"),
            ("ERROR: This channel does not have a streams tab", "频道"),
            ("ERROR: This channel does not have a playlists tab", "频道"),
            ("ERROR: Unable to find selected tab", "频道"),
            ("ERROR: Unable to recognize tab page", "频道"),
            (
                "ERROR: The channel/playlist does not exist and the URL redirected to youtube.com home page",
                "频道或播放列表",
            ),
            (
                "ERROR: This channel is not available in your country",
                "地区",
            ),
            ("ERROR: This video is a live stream", "直播"),
            ("ERROR: This live stream has ended.", "不可用"),
        ] {
            let mapped = explain_youtube_failure(raw).expect("should map");
            assert!(mapped.contains(expected), "raw={raw} mapped={mapped}");
        }
        assert!(explain_youtube_failure("ERROR: some brand new failure").is_none());
        assert!(
            explain_youtube_failure("ERROR: network error fetching playlist metadata").is_none(),
            "a stray 'playlist' word in an unrelated error must not claim playlist-only support"
        );
        let generic =
            youtube_error_message("ERROR: some brand new failure https://secret.example/x");
        assert!(generic.contains("YouTube"), "got: {generic}");
        assert!(!generic.contains("ERROR:"));
        assert!(!generic.contains("secret.example"));
    }

    /// R1-4 / R1-6: list-specific failures must land on the channel guidance
    /// and the shared missing-channel-or-playlist copy, not the generic
    /// retryable list failure or the playlist-only copy.
    #[test]
    fn youtube_list_errors_distinguish_missing_tab_and_missing_collection() {
        for raw in [
            "ERROR: This channel does not have a playlists tab",
            "ERROR: Unable to recognize tab page",
        ] {
            let mapped = youtube_list_error_message(raw);
            assert!(mapped.contains("频道"), "raw={raw} mapped={mapped}");
            assert!(
                !mapped.contains("列表获取失败"),
                "raw={raw} mapped={mapped}"
            );
        }
        let no_tab = youtube_error_message("ERROR: Unable to recognize tab page");
        assert!(no_tab.contains("频道"), "got: {no_tab}");
        assert!(!no_tab.contains("处理失败"), "got: {no_tab}");

        let missing = youtube_list_error_message(
            "ERROR: The channel/playlist does not exist and the URL redirected to youtube.com home page",
        );
        assert!(missing.contains("频道或播放列表"), "got: {missing}");
        assert!(
            !missing.contains("播放列表不可访问"),
            "a missing channel must not get playlist-only copy: {missing}"
        );
        let missing_short =
            explain_youtube_failure("ERROR: The channel/playlist does not exist").unwrap();
        assert!(
            missing_short.contains("频道或播放列表"),
            "got: {missing_short}"
        );

        let playlist = youtube_list_error_message("ERROR: This playlist is private");
        assert!(playlist.contains("播放列表"), "got: {playlist}");
    }

    #[tokio::test]
    async fn download_rejects_youtube_without_deno_or_with_flac_before_spawning() {
        let dir = tempfile::tempdir().unwrap();
        let ytdlp = dir.path().join("yt-dlp");
        let deno = dir.path().join("deno");
        std::fs::write(&ytdlp, b"x").unwrap();
        let children: DownloadChildren = Arc::new(ChildRegistry::new());
        let stop_flags: StopFlags = Arc::new(Mutex::new(HashMap::new()));
        let output_dir = dir.path().join("out");
        std::fs::create_dir_all(&output_dir).unwrap();
        let cfg_missing = YtDlpConfig {
            yt_dlp_path: ytdlp.clone(),
            ffmpeg_path: None,
            deno_path: None,
        };
        let missing = download(
            DownloadRequest {
                cfg: &cfg_missing,
                platform: "youtube",
                job_id: "job",
                token: 1,
                url: "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
                format_id: "299+bestaudio[ext=m4a]/299+bestaudio/best",
                audio_format: None,
                output_template: "%(title)s.%(ext)s",
                output_dir: &output_dir,
                cookies_path: None,
                children: &children,
                stop_flags: &stop_flags,
            },
            |_| {},
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(missing.contains("Deno"), "got: {missing}");

        std::fs::write(&deno, b"x").unwrap();
        let cfg_flac = YtDlpConfig {
            yt_dlp_path: ytdlp,
            ffmpeg_path: None,
            deno_path: Some(deno),
        };
        let flac = download(
            DownloadRequest {
                cfg: &cfg_flac,
                platform: "youtube",
                job_id: "job",
                token: 1,
                url: "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
                format_id: "251",
                audio_format: Some("flac"),
                output_template: "%(title)s.%(ext)s",
                output_dir: &output_dir,
                cookies_path: None,
                children: &children,
                stop_flags: &stop_flags,
            },
            |_| {},
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(flac.contains("没有 Hi-Res"), "got: {flac}");
    }

    #[test]
    fn youtube_batch_selectors_are_fixed_and_pass_through_the_plan() {
        for (tier, expected_prefix, height) in [
            (
                "bestvideo+bestaudio/best",
                "bestvideo[height>1080]+bestaudio[ext=m4a]/",
                None,
            ),
            ("vh1080", "bestvideo[height<=1080][ext=mp4]+", Some(1080)),
            ("vh720", "bestvideo[height<=720][ext=mp4]+", Some(720)),
            ("vh480", "bestvideo[height<=480][ext=mp4]+", Some(480)),
        ] {
            let selector = youtube_batch_format_selector(tier).unwrap();
            assert!(selector.starts_with(expected_prefix), "{tier}: {selector}");
            if let Some(height) = height {
                assert!(selector.contains(&format!("best[height<={height}]")));
            }
            let plan = download_format_plan(Platform::YouTube, &selector, None);
            assert_eq!(plan.selector, selector);
            assert!(plan.extract_audio.is_none());
            assert!(!should_apply_format_sort(Platform::YouTube, &selector));
        }
        // Height first: a VP9-only 1440p/2160p upload must resolve above the
        // 1080p AVC stream. The mp4-first alternative is kept for <=1080p,
        // where the vh tiers' container preference also applies.
        assert_eq!(
            youtube_batch_format_selector("bestvideo+bestaudio/best").as_deref(),
            Some(YOUTUBE_BATCH_TOP_TIER_SELECTOR)
        );
        assert!(YOUTUBE_BATCH_TOP_TIER_SELECTOR.starts_with(
            "bestvideo[height>1080]+bestaudio[ext=m4a]/bestvideo[height>1080]+bestaudio/"
        ));
        assert!(
            YOUTUBE_BATCH_TOP_TIER_SELECTOR
                .contains("/bestvideo[ext=mp4]+bestaudio[ext=m4a]/bestvideo+bestaudio/best")
        );
        assert_eq!(
            youtube_batch_format_selector("vh1080").as_deref(),
            Some(
                "bestvideo[height<=1080][ext=mp4]+bestaudio[ext=m4a]/bestvideo[height<=1080]+bestaudio[ext=m4a]/bestvideo[height<=1080]+bestaudio/best[height<=1080]"
            )
        );
        assert_eq!(
            youtube_batch_format_selector("vh720").as_deref(),
            Some(
                "bestvideo[height<=720][ext=mp4]+bestaudio[ext=m4a]/bestvideo[height<=720]+bestaudio[ext=m4a]/bestvideo[height<=720]+bestaudio/best[height<=720]"
            )
        );
        assert_eq!(
            youtube_batch_format_selector("vh480").as_deref(),
            Some(
                "bestvideo[height<=480][ext=mp4]+bestaudio[ext=m4a]/bestvideo[height<=480]+bestaudio[ext=m4a]/bestvideo[height<=480]+bestaudio/best[height<=480]"
            )
        );
        assert_eq!(
            youtube_batch_format_selector("bestaudio").as_deref(),
            Some("bestaudio")
        );
        assert!(youtube_batch_format_selector("worstvideo").is_none());
        assert!(youtube_batch_format_selector("--exec rm").is_none());
    }

    /// C4: the uncapped m4a tier asks yt-dlp for the native AAC stream first
    /// (itag 140, ext m4a), which `-x --audio-format m4a` only remuxes; plain
    /// `bestaudio` ranks Opus above it and gets transcoded. The mp3 tier, an
    /// exact stream id and Bilibili keep their selectors.
    #[test]
    fn uncapped_m4a_tier_prefers_the_native_aac_stream_on_youtube_only() {
        for (platform, format_id, audio_format, expected, extract) in [
            (
                Platform::YouTube,
                "bestaudio",
                Some("m4a"),
                "bestaudio[ext=m4a]/bestaudio",
                Some("m4a"),
            ),
            (
                Platform::YouTube,
                "bestaudio",
                Some("mp3"),
                "bestaudio",
                Some("mp3"),
            ),
            // Legacy audio rows stored `audio_format = None` and meant m4a.
            (
                Platform::YouTube,
                "bestaudio",
                None,
                "bestaudio[ext=m4a]/bestaudio",
                Some("m4a"),
            ),
            (
                Platform::Bilibili,
                "bestaudio",
                Some("m4a"),
                "bestaudio",
                Some("m4a"),
            ),
            (
                Platform::YouTube,
                "251",
                Some("m4a"),
                "251/bestaudio",
                Some("m4a"),
            ),
            (
                Platform::YouTube,
                "bestaudio[abr<=64]",
                Some("m4a"),
                "bestaudio[abr<=64]/bestaudio",
                Some("m4a"),
            ),
        ] {
            let plan = download_format_plan(platform, format_id, audio_format);
            assert_eq!(
                plan.selector, expected,
                "{platform:?} {format_id} {audio_format:?}"
            );
            assert_eq!(
                plan.extract_audio.as_deref(),
                extract,
                "{platform:?} {format_id} {audio_format:?}"
            );
        }
    }

    /// The fetched sidecar for `base`, located the way build.rs requires it.
    #[cfg(unix)]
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

    /// One YouTube video-only stream as `-J` reports it.
    #[cfg(unix)]
    fn yt_video(id: u32, ext: &str, height: u32, vcodec: &str, hdr: bool) -> serde_json::Value {
        let mut format = serde_json::json!({
            "format_id": id.to_string(),
            "ext": ext,
            "height": height,
            "fps": 30,
            "vcodec": vcodec,
            "acodec": "none",
            "tbr": height as f64 * 2.0,
            "vbr": height as f64 * 1.9,
            "url": format!("https://example.invalid/{id}"),
            "protocol": "https",
            "filesize": 10_000_000,
        });
        if hdr {
            format["dynamic_range"] = serde_json::json!("HDR12");
        }
        format
    }

    /// One YouTube audio-only stream as `-J` reports it.
    #[cfg(unix)]
    fn yt_audio(id: u32, ext: &str, acodec: &str, abr: f64) -> serde_json::Value {
        serde_json::json!({
            "format_id": id.to_string(),
            "ext": ext,
            "vcodec": "none",
            "acodec": acodec,
            "abr": abr,
            "tbr": abr,
            "url": format!("https://example.invalid/{id}"),
            "protocol": "https",
            "filesize": 3_000_000,
        })
    }

    /// The AVC ladder plus the AAC (140) and Opus (251/250/249) streams that
    /// nearly every upload carries.
    #[cfg(unix)]
    fn yt_avc_upload() -> Vec<serde_json::Value> {
        vec![
            yt_video(137, "mp4", 1080, "avc1.640028", false),
            yt_video(136, "mp4", 720, "avc1.4d401f", false),
            yt_video(135, "mp4", 480, "avc1.4d401e", false),
            yt_video(134, "mp4", 360, "avc1.4d401e", false),
            yt_audio(140, "m4a", "mp4a.40.2", 130.0),
            yt_audio(251, "webm", "opus", 160.0),
            yt_audio(250, "webm", "opus", 70.0),
            yt_audio(249, "webm", "opus", 50.0),
        ]
    }

    /// The VP9 ladder of a pre-AV1 upload: webm only above 1080p.
    #[cfg(unix)]
    fn yt_vp9_ladder() -> Vec<serde_json::Value> {
        vec![
            yt_video(315, "webm", 2160, "vp09.00.51.08", false),
            yt_video(308, "webm", 1440, "vp09.00.51.08", false),
            yt_video(271, "webm", 1440, "vp09.00.40.08", false),
            yt_video(248, "webm", 1080, "vp09.00.40.08", false),
        ]
    }

    /// The AV1 ladder: mp4 container at every height.
    #[cfg(unix)]
    fn yt_av1_ladder() -> Vec<serde_json::Value> {
        vec![
            yt_video(403, "mp4", 2160, "av01.0.13M.08", false),
            yt_video(402, "mp4", 1440, "av01.0.13M.08", false),
            yt_video(401, "mp4", 1080, "av01.0.08M.08", false),
        ]
    }

    /// The HDR VP9 ladder.
    #[cfg(unix)]
    fn yt_hdr_ladder() -> Vec<serde_json::Value> {
        vec![
            yt_video(340, "webm", 2160, "vp09.02.51.08", true),
            yt_video(337, "webm", 1440, "vp09.02.51.08", true),
        ]
    }

    /// The `video+audio` ids the pinned yt-dlp picks for `formats` under
    /// `selector`, evaluated offline through `--load-info-json`: format
    /// selection runs before the simulated download skips everything else.
    #[cfg(unix)]
    async fn ytdlp_selects(
        ytdlp: &Path,
        dir: &Path,
        name: &str,
        formats: &[serde_json::Value],
        selector: &str,
    ) -> String {
        let info_path = dir.join(format!("{name}.json"));
        std::fs::write(
            &info_path,
            serde_json::json!({
                "id": name,
                "title": name,
                "extractor": "youtube",
                "webpage_url": format!("https://www.youtube.com/watch?v={name}"),
                "formats": formats,
            })
            .to_string(),
        )
        .unwrap();
        let mut cmd = base_command(ytdlp, None);
        cmd.arg("--load-info-json")
            .arg(&info_path)
            .arg("-f")
            .arg(selector)
            .arg("--simulate")
            .arg("--encoding")
            .arg("utf-8")
            .arg("-O")
            .arg("%(format_id)s");
        let output = cmd.output().await.unwrap();
        assert!(
            output.status.success(),
            "{name}: yt-dlp --load-info-json failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    /// N22: the top batch tier is height first and container second, resolved
    /// by the real pinned yt-dlp against each format list. A mp4-first order
    /// answers 137+140 (1080p AVC) for every row above 1080p, which is the
    /// outcome this pins out.
    #[cfg(unix)]
    #[tokio::test]
    async fn top_batch_tier_resolves_to_the_best_height_whatever_the_container() {
        let ytdlp = fetched_sidecar("yt-dlp");
        let dir = tempfile::tempdir().unwrap();
        let mut vp9 = yt_avc_upload();
        vp9.extend(yt_vp9_ladder());
        let mut av1 = yt_avc_upload();
        av1.extend(yt_vp9_ladder());
        av1.extend(yt_av1_ladder());
        let mut hdr = yt_avc_upload();
        hdr.extend(yt_vp9_ladder());
        hdr.extend(yt_hdr_ladder());
        // No AAC stream at all: the m4a-only alternative cannot match, and the
        // 2160p video must still win with whatever audio there is.
        let mut opus_only = yt_vp9_ladder();
        opus_only.extend(yt_avc_upload().into_iter().filter(|f| f["ext"] != "m4a"));
        let cases: Vec<(&str, Vec<serde_json::Value>, &str)> = vec![
            ("avc_only", yt_avc_upload(), "137+140"),
            ("vp9_only_4k", vp9, "315+140"),
            ("av1_4k", av1, "403+140"),
            ("hdr_4k", hdr, "340+140"),
            ("vp9_4k_without_aac", opus_only, "315+251"),
        ];
        let mut runs = Vec::new();
        for (name, formats, expected) in cases {
            let ytdlp = ytdlp.clone();
            let work = dir.path().to_path_buf();
            runs.push(tokio::spawn(async move {
                let picked = ytdlp_selects(
                    &ytdlp,
                    &work,
                    name,
                    &formats,
                    YOUTUBE_BATCH_TOP_TIER_SELECTOR,
                )
                .await;
                (name, picked, expected)
            }));
        }
        for run in runs {
            let (name, picked, expected) = run.await.unwrap();
            assert_eq!(picked, expected, "{name}");
        }
    }

    /// C4: against the real pinned yt-dlp, the m4a tier's selector picks the
    /// native AAC stream (itag 140) that `-x --audio-format m4a` only remuxes,
    /// while the unchanged mp3-tier selector `bestaudio` ranks Opus above it
    /// (itag 251).
    #[cfg(unix)]
    #[tokio::test]
    async fn m4a_tier_selects_the_native_aac_stream_with_the_pinned_ytdlp() {
        let ytdlp = fetched_sidecar("yt-dlp");
        let dir = tempfile::tempdir().unwrap();
        let formats = yt_avc_upload();
        let m4a = download_format_plan(Platform::YouTube, "bestaudio", Some("m4a")).selector;
        let mp3 = download_format_plan(Platform::YouTube, "bestaudio", Some("mp3")).selector;
        for (selector, expected) in [(m4a.as_str(), "140"), (mp3.as_str(), "251")] {
            assert_eq!(
                ytdlp_selects(&ytdlp, dir.path(), "audio", &formats, selector).await,
                expected,
                "{selector}"
            );
        }
    }

    /// C5: every yt-dlp spawn entry point passes the digest gate before the
    /// binary runs — the metadata runner (resolve, probes, list fallbacks) and
    /// the download spawn alike — and the Deno gate refuses a YouTube runtime
    /// the same way. The refusal is a Fatal attempt error: a fresh spawn
    /// reproduces it, so it is never retried as a transport failure. The
    /// failed verdict is a thread-local stand-in, so the parallel tests that
    /// spawn through the gate never see it.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_failed_digest_verdict_refuses_every_ytdlp_spawn() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("spawned");
        let ytdlp = dir.path().join("yt-dlp");
        std::fs::write(
            &ytdlp,
            format!("#!/bin/sh\n: > '{}'\nexit 0\n", marker.display()),
        )
        .unwrap();
        std::fs::set_permissions(&ytdlp, std::fs::Permissions::from_mode(0o755)).unwrap();
        let children: DownloadChildren = Arc::new(ChildRegistry::new());
        let stop_flags: StopFlags = Arc::new(Mutex::new(HashMap::new()));
        let output_dir = dir.path().join("out");
        std::fs::create_dir_all(&output_dir).unwrap();
        let cfg = YtDlpConfig {
            yt_dlp_path: ytdlp.clone(),
            ffmpeg_path: None,
            deno_path: Some(ytdlp.clone()),
        };
        crate::sidecar::override_verdict_for_test(
            crate::sidecar::TOOL_YT_DLP,
            Some(Err("篡改".into())),
        );

        let gated = run_registered_output(
            &children,
            "test",
            Command::new(&ytdlp),
            std::time::Duration::from_secs(5),
            WAIT_EXIT_GRACE,
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(
            gated.contains("篡改"),
            "the metadata spawn must be refused: {gated}"
        );
        assert!(!marker.exists(), "a gated binary must never run");

        let gated = download(
            DownloadRequest {
                cfg: &cfg,
                platform: "bilibili",
                job_id: "job",
                token: 1,
                url: "https://www.bilibili.com/video/BV1xx411c7mD",
                format_id: "80",
                audio_format: None,
                output_template: "%(title)s.%(ext)s",
                output_dir: &output_dir,
                cookies_path: None,
                children: &children,
                stop_flags: &stop_flags,
            },
            |_| {},
        )
        .await
        .unwrap_err()
        .to_string();
        // The refusal is Fatal — the verdict is a local fact a fresh spawn
        // reproduces — so `download` surfaces it verbatim: no transport
        // retry, hence no retry suffix on the error.
        assert_eq!(
            gated, "篡改",
            "the download spawn must be refused verbatim, without a retry suffix"
        );
        assert!(!marker.exists(), "a gated binary must never run");
        assert!(children.lock().unwrap().is_empty());
        let refused = download_once(
            &Attempt {
                cfg: &cfg,
                job_id: "job",
                token: 1,
                url: "https://www.bilibili.com/video/BV1xx411c7mD",
                selector: "80",
                extract_audio: None,
                format_sort: false,
                include_js_runtime: false,
                output_spec: &output_dir.join("%(title)s.%(ext)s"),
                output_dir: &output_dir,
                cookies_path: None,
                children: &children,
                stop_flags: &stop_flags,
            },
            &mut |_| {},
        )
        .await
        .expect_err("the gate must refuse the spawn");
        assert!(
            matches!(refused, AttemptError::Fatal(err) if err.to_string() == "篡改"),
            "a gate refusal must be Fatal, never a transport failure worth a retry"
        );

        crate::sidecar::override_verdict_for_test(
            crate::sidecar::TOOL_DENO,
            Some(Err("篡改".into())),
        );
        let gated = ensure_js_runtime_ready(&cfg).await.unwrap_err().to_string();
        assert!(gated.contains("篡改"), "the Deno gate must refuse: {gated}");
    }

    #[test]
    fn youtube_download_plan_keeps_complete_selectors_and_exact_audio() {
        let selector = "299+bestaudio[ext=m4a]/299+bestaudio/bestvideo[height<=1080]+bestaudio[ext=m4a]/bestvideo[height<=1080]+bestaudio/best[height<=1080]";
        let video = download_format_plan(Platform::YouTube, selector, None);
        assert_eq!(video.selector, selector);
        assert!(video.extract_audio.is_none());

        let progressive = download_format_plan(Platform::YouTube, "18/best[height<=360]", None);
        assert_eq!(progressive.selector, "18/best[height<=360]");
        assert!(!progressive.selector.contains("18+bestaudio"));

        let audio = download_format_plan(Platform::YouTube, "251", Some("m4a"));
        assert_eq!(audio.selector, "251/bestaudio");
        assert_eq!(audio.extract_audio.as_deref(), Some("m4a"));

        // Persisted rows from an earlier build may carry a bare numeric video
        // id; keep the audio merge fallback for that legacy shape.
        let legacy = download_format_plan(Platform::YouTube, "299", None);
        assert_eq!(legacy.selector, "299+bestaudio/bestvideo+bestaudio/best");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn youtube_pause_error_is_not_remapped_to_youtube_failure() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("fake-yt-dlp");
        std::fs::write(
            &script,
            "#!/bin/sh\necho $$ > \"$(dirname \"$0\")/child.pid\"\nsleep 30\n",
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let deno = dir.path().join("deno");
        std::fs::write(&deno, b"x").unwrap();
        let output_dir = dir.path().join("out");
        std::fs::create_dir_all(&output_dir).unwrap();
        let children: DownloadChildren = Arc::new(ChildRegistry::new());
        let stop_flags: StopFlags = Arc::new(Mutex::new(HashMap::new()));
        let flags = Arc::clone(&stop_flags);
        let cfg = YtDlpConfig {
            yt_dlp_path: script,
            ffmpeg_path: None,
            deno_path: Some(deno),
        };
        let handle = tokio::spawn(async move {
            download(
                DownloadRequest {
                    cfg: &cfg,
                    platform: "youtube",
                    job_id: "job-yt-stop",
                    token: 1,
                    url: "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
                    format_id: "251",
                    audio_format: Some("m4a"),
                    output_template: "%(title)s.%(ext)s",
                    output_dir: &output_dir,
                    cookies_path: None,
                    children: &children,
                    stop_flags: &stop_flags,
                },
                |_| {},
            )
            .await
        });
        let pid_file = dir.path().join("child.pid");
        for _ in 0..200 {
            if pid_file.exists() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(pid_file.exists(), "fake yt-dlp should have started");
        flags
            .lock()
            .unwrap()
            .insert("job-yt-stop".to_string(), StopKind::Pause);
        let err = tokio::time::timeout(std::time::Duration::from_secs(5), handle)
            .await
            .expect("download must stop promptly")
            .expect("join download task")
            .expect_err("paused download returns Err")
            .to_string();
        assert!(err.contains("用户暂停下载"), "got: {err}");
        assert!(!err.contains("YouTube 视频处理失败"), "got: {err}");
    }

    /// R1-3: local fatal errors on the YouTube download path keep their own
    /// actionable copy; only yt-dlp stderr failures go through
    /// `youtube_error_message`.
    #[cfg(unix)]
    #[tokio::test]
    async fn youtube_download_keeps_local_errors_and_maps_stderr_failures() {
        use std::os::unix::fs::PermissionsExt;

        async fn run(dir: &std::path::Path, script_body: &str) -> String {
            let script = dir.join("fake-yt-dlp");
            let deno = dir.join("deno");
            std::fs::write(&deno, b"x").unwrap();
            std::fs::write(&script, script_body).unwrap();
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
            let output_dir = dir.join("out");
            std::fs::create_dir_all(&output_dir).unwrap();
            let children: DownloadChildren = Arc::new(ChildRegistry::new());
            let stop_flags: StopFlags = Arc::new(Mutex::new(HashMap::new()));
            let cfg = YtDlpConfig {
                yt_dlp_path: script,
                ffmpeg_path: None,
                deno_path: Some(deno),
            };
            download(
                DownloadRequest {
                    cfg: &cfg,
                    platform: "youtube",
                    job_id: "job-yt-local",
                    token: 1,
                    url: "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
                    format_id: "299+bestaudio[ext=m4a]/299+bestaudio/best",
                    audio_format: None,
                    output_template: "%(title)s.%(ext)s",
                    output_dir: &output_dir,
                    cookies_path: None,
                    children: &children,
                    stop_flags: &stop_flags,
                },
                |_| {},
            )
            .await
            .unwrap_err()
            .to_string()
        }

        let dir = tempfile::tempdir().unwrap();
        let unmerged = run(
            dir.path(),
            "#!/bin/sh\n\
             o=\"\"\n\
             prev=\"\"\n\
             for a in \"$@\"; do\n\
               if [ \"$prev\" = \"-o\" ]; then o=\"$a\"; fi\n\
               prev=\"$a\"\n\
             done\n\
             printf '%s\\n' \"$(dirname \"$o\")/Title.f299.mp4\"\n",
        )
        .await;
        assert!(
            unmerged.contains("未合成"),
            "local unmerged copy lost: {unmerged}"
        );
        assert!(
            unmerged.contains("重新安装影取"),
            "local unmerged copy lost: {unmerged}"
        );
        assert!(
            !unmerged.contains("YouTube 视频处理失败"),
            "local error was remapped: {unmerged}"
        );

        let missing = run(dir.path(), "#!/bin/sh\nexit 0\n").await;
        assert!(
            missing.contains("未返回输出路径"),
            "local missing-path copy lost: {missing}"
        );
        assert!(
            !missing.contains("YouTube 视频处理失败"),
            "local error was remapped: {missing}"
        );

        let stderr = run(
            dir.path(),
            "#!/bin/sh\necho 'ERROR: Video unavailable' >&2\nexit 1\n",
        )
        .await;
        assert!(
            stderr.contains("不可用"),
            "stderr failure must still map: {stderr}"
        );
        assert!(
            !stderr.contains("ERROR:"),
            "raw stderr must not leak: {stderr}"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn resolve_meta_youtube_passes_no_playlist_and_explicit_runtime() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("fake-yt-dlp");
        let args_file = dir.path().join("args.txt");
        let deno = dir.path().join("deno");
        std::fs::write(&deno, b"x").unwrap();
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"{}\"\n\
                 printf '%s' '{{\"id\":\"dQw4w9WgXcQ\",\"title\":\"demo\",\
                 \"webpage_url\":\"https://www.youtube.com/watch?v=dQw4w9WgXcQ\",\
                 \"live_status\":\"not_live\",\"formats\":[{{\"format_id\":\"299\",\"height\":1080,\"fps\":60,\"vcodec\":\"avc1.64002A\",\"acodec\":\"none\",\"tbr\":3557.8,\"protocol\":\"https\"}}]}}'\n",
                args_file.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

        let cookies = dir.path().join("cookies.txt");
        std::fs::write(&cookies, b"SESSDATA=abc\n").unwrap();
        let children: DownloadChildren = Arc::new(ChildRegistry::new());
        let cfg = YtDlpConfig {
            yt_dlp_path: script,
            ffmpeg_path: None,
            deno_path: Some(deno.clone()),
        };
        let meta = resolve_meta(
            &children,
            &cfg,
            "https://youtu.be/dQw4w9WgXcQ?t=42&list=PL1",
            Some(cookies.as_path()),
            Platform::YouTube,
            &|| true,
        )
        .await
        .unwrap();
        assert_eq!(meta.platform, "youtube");
        let recorded = std::fs::read_to_string(&args_file).unwrap();
        let args: Vec<&str> = recorded.lines().collect();
        assert!(args.contains(&"-J"));
        assert!(args.contains(&"--no-playlist"));
        let js_pos = args.iter().position(|a| *a == "--js-runtimes").unwrap();
        assert_eq!(args[js_pos + 1], format!("deno:{}", deno.display()));
        assert!(args.contains(&"https://www.youtube.com/watch?v=dQw4w9WgXcQ"));
        assert!(!args.contains(&"--cookies"));

        let missing = YtDlpConfig {
            yt_dlp_path: cfg.yt_dlp_path.clone(),
            ffmpeg_path: None,
            deno_path: None,
        };
        let err = resolve_meta(
            &children,
            &missing,
            "https://youtu.be/dQw4w9WgXcQ",
            None,
            Platform::YouTube,
            &|| true,
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(err.contains("Deno"), "got: {err}");
    }

    /// SW-2: the YouTube resolve path awaits the Deno digest gate before
    /// spawning; a request superseded meanwhile must return Cancelled and
    /// never spawn yt-dlp.
    #[cfg(unix)]
    #[tokio::test]
    async fn superseded_youtube_resolve_does_not_spawn_ytdlp() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("fake-yt-dlp");
        let marker = dir.path().join("spawned");
        let deno = dir.path().join("deno");
        std::fs::write(&deno, b"x").unwrap();
        std::fs::write(
            &script,
            format!("#!/bin/sh\n: > \"{}\"\n", marker.display()),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

        let children: DownloadChildren = Arc::new(ChildRegistry::new());
        let cfg = YtDlpConfig {
            yt_dlp_path: script,
            ffmpeg_path: None,
            deno_path: Some(deno),
        };
        let err = resolve_meta(
            &children,
            &cfg,
            "https://youtu.be/dQw4w9WgXcQ",
            None,
            Platform::YouTube,
            &|| false,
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
            "a superseded resolve must be cancelled, got: {err:?}"
        );
        assert!(
            !marker.exists(),
            "a superseded YouTube resolve must not spawn yt-dlp"
        );
    }

    /// SW-2 sibling: a multi-P Bilibili resolve superseded between the `-J`
    /// result and the probe fan-out must not spawn stale probe children.
    #[cfg(unix)]
    #[tokio::test]
    async fn superseded_bilibili_resolve_does_not_fan_out_probes() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("fake-yt-dlp");
        let calls = dir.path().join("calls");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\necho x >> \"{}\"\n\
                 printf '%s' '{{\"id\":\"BV1xx411c7mD\",\"title\":\"collection\",\
                 \"webpage_url\":\"https://www.bilibili.com/video/BV1xx411c7mD\",\
                 \"formats\":[],\"entries\":[\
                 {{\"id\":\"BV1xx411c7mD\",\"title\":\"P1\",\"playlist_index\":1}},\
                 {{\"id\":\"BV1xx411c7mD\",\"title\":\"P2\",\"playlist_index\":2}}\
                 ]}}'\n",
                calls.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

        let children: DownloadChildren = Arc::new(ChildRegistry::new());
        let cfg = YtDlpConfig {
            yt_dlp_path: script,
            ffmpeg_path: None,
            deno_path: None,
        };
        let checks = std::sync::atomic::AtomicUsize::new(0);
        // Calls 1-2 are the pre-spawn check and the post-registration guard;
        // the third lands after the `-J` result and supersedes the fan-out.
        let is_current = || checks.fetch_add(1, std::sync::atomic::Ordering::SeqCst) < 2;
        let err = resolve_meta(
            &children,
            &cfg,
            "https://www.bilibili.com/video/BV1xx411c7mD",
            None,
            Platform::Bilibili,
            &is_current,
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
            "a superseded multi-P resolve must be cancelled, got: {err:?}"
        );
        let invocations = std::fs::read_to_string(&calls).unwrap().lines().count();
        assert_eq!(
            invocations, 1,
            "the stale multi-P resolve must not fan out probe children"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn resolve_meta_bilibili_keeps_playlist_entries_and_needs_no_deno() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("fake-yt-dlp");
        let args_file = dir.path().join("args.txt");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"{}\"\n\
                 printf '%s' '{{\"id\":\"BV1xx411c7mD\",\"title\":\"demo\",\
                 \"webpage_url\":\"https://www.bilibili.com/video/BV1xx411c7mD\",\"formats\":[]}}'\n",
                args_file.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

        let deno = dir.path().join("deno");
        std::fs::write(&deno, b"x").unwrap();
        let children: DownloadChildren = Arc::new(ChildRegistry::new());
        let cfg = YtDlpConfig {
            yt_dlp_path: script,
            ffmpeg_path: None,
            deno_path: Some(deno),
        };
        let meta = resolve_meta(
            &children,
            &cfg,
            "https://www.bilibili.com/video/BV1xx411c7mD?p=2",
            None,
            Platform::Bilibili,
            &|| true,
        )
        .await
        .unwrap();
        assert_eq!(meta.platform, "bilibili");
        let recorded = std::fs::read_to_string(&args_file).unwrap();
        let args: Vec<&str> = recorded.lines().collect();
        assert!(args.contains(&"-J"));
        assert!(
            !args.contains(&"--no-playlist"),
            "Bilibili multi-P relies on playlist entries from -J"
        );
        assert!(!args.contains(&"--js-runtimes"));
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
        let m4a = download_format_plan(Platform::Bilibili, "bestaudio", Some("m4a"));
        assert_eq!(m4a.selector, "bestaudio");
        assert_eq!(m4a.extract_audio.as_deref(), Some("m4a"));
        assert!(!m4a.selector.contains("bestvideo"));

        let capped = download_format_plan(Platform::Bilibili, "bestaudio[abr<=192]", Some("mp3"));
        assert_eq!(capped.selector, "bestaudio[abr<=192]/bestaudio");
        assert_eq!(capped.extract_audio.as_deref(), Some("mp3"));

        let legacy_m4a = download_format_plan(Platform::Bilibili, "bestaudio", None);
        assert_eq!(legacy_m4a.selector, "bestaudio");
        assert_eq!(legacy_m4a.extract_audio.as_deref(), Some("m4a"));

        let video = download_format_plan(Platform::Bilibili, "80", None);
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
            batch_id: None,
            platform: "bilibili".into(),
            updated_at: None,
            package: None,
        };
        let downloader = Arc::new(crate::download::YtDlpDownloader::new(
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
            .err()
            .expect("a superseded token must not take the child")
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

        let (mut mine, _in_flight) = take_child(&children, JOB_ID, OWNER).unwrap();
        let _ = mine.kill().await;
        assert!(children.lock().unwrap().is_empty());
    }

    /// DR-1: multi-P probe tasks check the registry's active-request mirror
    /// against the request id captured when the resolve entered (not a re-read
    /// of the mirror after an await) before spawning, and pass the guard into
    /// the child output runner.
    #[test]
    fn probe_fanout_uses_the_entry_request_snapshot_and_guards_probe_children() {
        let src = include_str!("ytdlp.rs").replace("\r\n", "\n");
        let resolve = src
            .split("pub async fn resolve_meta(")
            .nth(1)
            .expect("resolve_meta present");
        let snap_pos = resolve
            .find("let probe_request = children.active_request(platform.as_str());")
            .expect("the entry snapshot must exist");
        let runtime_pos = resolve
            .find("ensure_js_runtime_ready(cfg).await?")
            .expect("the runtime gate must exist");
        assert!(
            snap_pos < runtime_pos,
            "the probe request id must be captured before any awaited gate"
        );
        let enrich = src
            .split("async fn enrich_multi_page_formats_by_sampling(")
            .nth(1)
            .expect("enrich fn present")
            .split("\n}\n")
            .next()
            .expect("enrich body");
        assert!(enrich.contains("expected_request: u64,"));
        assert!(
            enrich.matches("if kids.active_request(guard_platform) != expected_request {\n                return Some(Vec::new());").count() >= 1
                && enrich.contains("result.is_none() && kids.active_request(guard_platform) != expected_request"),
            "skipped or superseded probes must report empty success, not a failed probe"
        );
        assert!(enrich.contains("Some(&is_current)"));
        assert!(
            !enrich.contains("children.active_request("),
            "the fan-out must not re-read the mirror as its own request id"
        );
        let fetch = src
            .split("async fn fetch_json_for_url(")
            .nth(1)
            .expect("fetch_json_for_url present")
            .split("\n}\n")
            .next()
            .expect("fetch_json_for_url body");
        assert!(fetch.contains("run_registered_output_checked("));
        assert!(fetch.contains("Some(is_current)"));
    }

    /// RR-1/RR-2: the registry mirrors the highest claimed request id per
    /// platform monotonically; probes check this owned value from spawned
    /// tasks, and a late note from an older claim cannot lower it.
    #[test]
    fn registry_active_request_is_monotonic_per_platform() {
        let children = ChildRegistry::new();
        assert_eq!(children.active_request("bilibili"), 0);
        assert_eq!(children.active_request("youtube"), 0);
        children.note_active_request("youtube", 5);
        children.note_active_request("youtube", 9);
        children.note_active_request("youtube", 3);
        assert_eq!(children.active_request("youtube"), 9);
        assert_eq!(children.active_request("bilibili"), 0);
        children.note_active_request("bilibili", 4);
        assert_eq!(children.active_request("bilibili"), 4);
        assert_eq!(children.active_request("youtube"), 9);
        assert_eq!(children.active_request("other"), 0);
    }

    /// RR-1: a metadata child registered after its request was superseded
    /// is retired immediately instead of running to completion.
    #[cfg(unix)]
    #[tokio::test]
    async fn checked_output_retires_a_child_superseded_at_registration() {
        let children: DownloadChildren = Arc::new(ChildRegistry::new());
        let mut cmd = tokio::process::Command::new("sleep");
        cmd.arg("30");
        let started = std::time::Instant::now();
        let superseded = || false;
        let err = run_registered_output_checked(
            &children,
            "test",
            cmd,
            std::time::Duration::from_secs(30),
            WAIT_EXIT_GRACE,
            Some(&superseded),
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
            "a stale registration must be cancelled, got: {err:?}"
        );
        assert!(
            started.elapsed() < std::time::Duration::from_secs(5),
            "the retired child must not wait out the 30s timeout"
        );
        assert!(
            children.lock().unwrap().is_empty(),
            "the retired child must leave the registry"
        );
    }

    #[test]
    fn resolve_meta_checks_the_claim_after_the_runtime_gate_and_guards_the_child() {
        let src = include_str!("ytdlp.rs").replace("\r\n", "\n");
        let body = src
            .split("pub async fn resolve_meta(")
            .nth(1)
            .expect("resolve_meta present")
            .split("\n}\n")
            .next()
            .expect("resolve_meta body");
        let runtime_pos = body
            .find("ensure_js_runtime_ready(cfg).await?")
            .expect("the YouTube runtime gate must be awaited");
        let claim_pos = body
            .find("if !is_current()")
            .expect("the post-gate claim check must run");
        let spawn_pos = body
            .find("run_registered_output_checked(")
            .expect("the yt-dlp spawn must exist");
        assert!(
            runtime_pos < claim_pos && claim_pos < spawn_pos,
            "the claim must be re-checked after the awaited runtime gate and before spawning"
        );
        assert!(
            body.contains("Some(is_current)"),
            "the spawned child must carry the claim guard for the post-registration check"
        );
        let enrich_pos = body
            .find("enrich_multi_page_formats_by_sampling(")
            .expect("the multi-P enrich call must exist");
        assert!(
            body[enrich_pos..].contains("if !is_current()"),
            "a superseded probe fan-out must not return Ok"
        );
    }

    /// B18: a group kill that lands reports the tree kill landed.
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
        // group liveness (`pgrep -g`). Wait for the grandchild to exist so a
        // sweep that lands before the shell's fork cannot pass vacuously.
        let ready_dir = tempfile::tempdir().unwrap();
        let ready_file = ready_dir.path().join("grandchild-ready");
        let resolve_child = tokio::process::Command::new("sh")
            .args([
                "-c",
                &format!(
                    "sleep 30 & printf ready > '{}'; wait $!",
                    ready_file.display()
                ),
            ])
            .process_group(0)
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let pgid = resolve_child.id().expect("pid");
        let ready_deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !ready_file.exists() {
            assert!(
                std::time::Instant::now() < ready_deadline,
                "the background grandchild never started"
            );
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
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

        let killed = kill_stale_resolves(&children, None, None).await;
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
        // on macOS. Polling keeps a loaded parallel test run from flaking
        // while an unkilled grandchild still misses the deadline.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let group_alive = tokio::process::Command::new("pgrep")
                .args(["-g", &pgid.to_string()])
                .output()
                .await
                .unwrap();
            if group_alive.stdout.is_empty() {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the superseded resolve's whole process group must be dead — a drop-only kill would leave the grandchild alive; pgrep -g {pgid} found: {}",
                String::from_utf8_lossy(&group_alive.stdout)
            );
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn kill_stale_resolves_is_scoped_to_one_platform() {
        let children: DownloadChildren = Arc::new(ChildRegistry::new());
        let spawn = || {
            tokio::process::Command::new("sleep")
                .arg("30")
                .kill_on_drop(true)
                .spawn()
                .unwrap()
        };
        for key in [
            "meta:resolve:bilibili:1",
            "meta:probe:bilibili:1",
            "meta:space:1",
            "meta:resolve:youtube:1",
            "meta:probe:youtube:1",
            "meta:list:youtube:1",
            "job-1",
        ] {
            register_child(&children, key, 7, spawn()).expect("registration");
        }

        let killed = kill_stale_resolves(&children, Some("bilibili"), None).await;
        assert_eq!(
            killed, 3,
            "only Bilibili's resolve/probe/space children are swept"
        );
        let remaining: Vec<String> = children.lock().unwrap().keys().cloned().collect();
        assert!(remaining.contains(&"meta:resolve:youtube:1".to_string()));
        assert!(remaining.contains(&"meta:probe:youtube:1".to_string()));
        assert!(remaining.contains(&"meta:list:youtube:1".to_string()));
        assert!(remaining.contains(&"job-1".to_string()));
        assert!(
            !remaining
                .iter()
                .any(|k| k.contains("bilibili") || k.starts_with("meta:space:"))
        );

        let killed = kill_stale_resolves(&children, Some("youtube"), None).await;
        assert_eq!(
            killed, 3,
            "YouTube's resolve/probe/list children are swept, never a job registration"
        );
        let remaining: Vec<String> = children.lock().unwrap().keys().cloned().collect();
        assert_eq!(remaining, ["job-1"]);
        kill_download(&children, "job-1").await;
    }

    /// C7: the download-time tier probe registers under the job's own key and
    /// run token, so a cancel or pause landing during the probe reaps its
    /// child through `kill_download` — the per-platform request sweeps leave
    /// it alone — and the abandoned run reports the reclaimed child instead
    /// of leaving it registered and unreaped.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_job_registered_probe_is_reaped_by_kill_download() {
        let children: DownloadChildren = Arc::new(ChildRegistry::new());
        let kids: DownloadChildren = Arc::clone(&children);
        let run = tokio::spawn(async move {
            let mut cmd = Command::new("sleep");
            cmd.arg("30");
            run_registered_output_as(
                &kids,
                Registration::Job {
                    job_id: "job-7",
                    token: 7,
                },
                cmd,
                std::time::Duration::from_secs(30),
                WAIT_EXIT_GRACE,
                None,
            )
            .await
        });
        let mut pid = None;
        for _ in 0..200 {
            if let Some(entry) = children.lock().unwrap().get("job-7") {
                assert_eq!(entry.token, 7, "the probe registers under the run token");
                pid = entry.child.id();
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        let pid = pid.expect("the probe must register under the job key");

        assert_eq!(
            kill_stale_resolves(&children, Some("bilibili"), None).await,
            0,
            "a request sweep must never reap a job registration"
        );
        assert!(children.lock().unwrap().contains_key("job-7"));

        assert_eq!(
            kill_download(&children, "job-7").await,
            KillOutcome::TreeKillLanded,
            "the job's stop path must reach the probe"
        );
        let err = run.await.unwrap().unwrap_err().to_string();
        assert!(err.contains("已被回收"), "got: {err}");
        assert!(children.lock().unwrap().is_empty());
        assert_pid_dead(pid).await;
    }

    /// C7, end to end: a cancel landing while `download` is still inside its
    /// pre-spawn tier probe reaches the probe through the job's stop path and
    /// the abandoned run finishes instead of waiting out the probe.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_cancel_during_the_tier_probe_reaps_the_probe_child() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let ytdlp = dir.path().join("yt-dlp");
        std::fs::write(
            &ytdlp,
            "#!/bin/sh\ncase \" $* \" in\n  *' -J '*) sleep 30 ;;\n  *) exit 0 ;;\nesac\n",
        )
        .unwrap();
        std::fs::set_permissions(&ytdlp, std::fs::Permissions::from_mode(0o755)).unwrap();
        let children: DownloadChildren = Arc::new(ChildRegistry::new());
        let kids: DownloadChildren = Arc::clone(&children);
        let stop_flags: StopFlags = Arc::new(Mutex::new(HashMap::new()));
        let flags: StopFlags = Arc::clone(&stop_flags);
        let output_dir = dir.path().join("out");
        std::fs::create_dir_all(&output_dir).unwrap();
        let cfg = YtDlpConfig {
            yt_dlp_path: ytdlp,
            ffmpeg_path: None,
            deno_path: None,
        };
        let job_id = "job-probe";
        let run = tokio::spawn(async move {
            download(
                DownloadRequest {
                    cfg: &cfg,
                    platform: "bilibili",
                    job_id,
                    token: 3,
                    url: "https://www.bilibili.com/video/BV1xx411c7mD",
                    format_id: "bestaudio[abr<=64]",
                    audio_format: Some("m4a"),
                    output_template: "%(title)s.%(ext)s",
                    output_dir: &output_dir,
                    cookies_path: None,
                    children: &kids,
                    stop_flags: &flags,
                },
                |_| {},
            )
            .await
        });
        // The tier probe is the only `-J` run, and it never returns.
        let mut pid = None;
        for _ in 0..200 {
            if let Some(entry) = children.lock().unwrap().get(job_id) {
                assert_eq!(entry.token, 3);
                pid = entry.child.id();
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        let pid = pid.expect("the tier probe must register under the job id");

        assert_eq!(
            kill_download(&children, job_id).await,
            KillOutcome::TreeKillLanded,
            "a cancel must reach the probe child"
        );
        assert_pid_dead(pid).await;
        // No stop flag was raised, so the run goes on to the download spawn,
        // which the fake ends at once without a path.
        let err = run.await.unwrap().unwrap_err().to_string();
        assert!(err.contains("未返回输出路径"), "got: {err}");
        assert!(children.lock().unwrap().is_empty());
    }

    /// A stop landing while the tier probe is between its spawn and its
    /// registration finds no entry for `kill_download` to reap; the probe must
    /// notice the flag itself once registered and kill its own child instead
    /// of running the probe out under a stopped job. The flag is raised before
    /// the run starts: it stands for a landing anywhere in that window, which
    /// no test can time.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_stop_landing_before_the_probe_registers_still_reaps_it() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("probe.pid");
        let finished = dir.path().join("probe-finished");
        let ytdlp = dir.path().join("yt-dlp");
        // The probe records its pid and then sits out a span far longer than
        // a stopped run may take; the download spawn ends at once.
        std::fs::write(
            &ytdlp,
            format!(
                "#!/bin/sh\ncase \" $* \" in\n  *' -J '*) echo $$ > '{}'; sleep 6; : > '{}' ;;\n  *) exit 1 ;;\nesac\n",
                pid_file.display(),
                finished.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&ytdlp, std::fs::Permissions::from_mode(0o755)).unwrap();
        let children: DownloadChildren = Arc::new(ChildRegistry::new());
        let stop_flags: StopFlags = Arc::new(Mutex::new(HashMap::new()));
        stop_flags
            .lock()
            .unwrap()
            .insert("job-probe".to_string(), StopKind::Cancel);
        let output_dir = dir.path().join("out");
        std::fs::create_dir_all(&output_dir).unwrap();
        let cfg = YtDlpConfig {
            yt_dlp_path: ytdlp,
            ffmpeg_path: None,
            deno_path: None,
        };
        let err = tokio::time::timeout(
            std::time::Duration::from_secs(4),
            download(
                DownloadRequest {
                    cfg: &cfg,
                    platform: "bilibili",
                    job_id: "job-probe",
                    token: 3,
                    url: "https://www.bilibili.com/video/BV1xx411c7mD",
                    format_id: "bestaudio[abr<=64]",
                    audio_format: Some("m4a"),
                    output_template: "%(title)s.%(ext)s",
                    output_dir: &output_dir,
                    cookies_path: None,
                    children: &children,
                    stop_flags: &stop_flags,
                },
                |_| {},
            ),
        )
        .await
        .expect("a stopped run must not sit out the probe")
        .unwrap_err()
        .to_string();
        assert_eq!(err, stop_message(StopKind::Cancel));
        assert!(
            !finished.exists(),
            "the probe must be killed once registered, not run to completion"
        );
        // The kill can land before the shell writes its pid; a pid that was
        // written must belong to a dead process.
        if let Ok(text) = std::fs::read_to_string(&pid_file) {
            assert_pid_dead(text.trim().parse().unwrap()).await;
        }
        assert!(children.lock().unwrap().is_empty());
    }

    /// RT-3: a claim-time sweep is bounded by the metadata sequence snapshot,
    /// so a newer request's child (registered at or after the snapshot)
    /// survives an older claim resuming late.
    #[cfg(unix)]
    #[tokio::test]
    async fn kill_stale_resolves_spares_children_registered_after_the_snapshot() {
        let children: DownloadChildren = Arc::new(ChildRegistry::new());
        let spawn = || {
            tokio::process::Command::new("sleep")
                .arg("30")
                .kill_on_drop(true)
                .spawn()
                .unwrap()
        };
        for key in [
            "meta:resolve:youtube:5",
            "meta:probe:youtube:6",
            "meta:list:youtube:7",
            "meta:resolve:youtube:8",
            "meta:resolve:youtube:not-a-seq",
        ] {
            register_child(&children, key, 0, spawn()).expect("registration");
        }

        let killed = kill_stale_resolves(&children, Some("youtube"), Some(8)).await;
        assert_eq!(
            killed, 3,
            "only entries stamped below the snapshot are reaped"
        );
        let remaining: Vec<String> = children.lock().unwrap().keys().cloned().collect();
        assert!(remaining.contains(&"meta:resolve:youtube:8".to_string()));
        assert!(
            remaining.contains(&"meta:resolve:youtube:not-a-seq".to_string()),
            "an entry without a parseable sequence has no ownership proof"
        );
        assert!(
            !remaining
                .iter()
                .any(|k| k.ends_with(":5") || k.ends_with(":6") || k.ends_with(":7"))
        );
    }

    /// R1-5: a YouTube claim sweep reaps older list extractions together
    /// with resolve/probe children, bounded by the snapshot sequence; a
    /// newer list child and other platforms stay put.
    #[cfg(unix)]
    #[tokio::test]
    async fn kill_stale_resolves_reaps_older_youtube_list_children() {
        let children: DownloadChildren = Arc::new(ChildRegistry::new());
        let spawn = || {
            tokio::process::Command::new("sleep")
                .arg("30")
                .kill_on_drop(true)
                .spawn()
                .unwrap()
        };
        for key in [
            "meta:list:youtube:4",
            "meta:list:youtube:9",
            "meta:resolve:youtube:4",
            "meta:list:bilibili:4",
        ] {
            register_child(&children, key, 0, spawn()).expect("registration");
        }

        let killed = kill_stale_resolves(&children, Some("youtube"), Some(8)).await;
        assert_eq!(
            killed, 2,
            "older YouTube list and resolve children are reaped"
        );
        let remaining: Vec<String> = children.lock().unwrap().keys().cloned().collect();
        assert!(remaining.contains(&"meta:list:youtube:9".to_string()));
        assert!(remaining.contains(&"meta:list:bilibili:4".to_string()));
        assert!(!remaining.contains(&"meta:list:youtube:4".to_string()));
        assert!(!remaining.contains(&"meta:resolve:youtube:4".to_string()));
    }

    /// B18: a group kill that lands reports the tree kill landed.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_group_kill_reports_the_tree_kill_landed() {
        let mut child = tokio::process::Command::new("sleep")
            .arg("30")
            .process_group(0)
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        assert!(
            kill_child_process_tree(&mut child),
            "a landed group kill must report the tree kill as landed"
        );
        let _ = child.wait().await.unwrap();
    }

    /// A group SIGKILL reaches only the members that exist when the walk
    /// runs: a member inside `fork()` when the signal is taken dies while
    /// the child it is creating is born after the walk and keeps running as
    /// an orphan. The fake yt-dlp keeps forking children that inherit its
    /// stdout and outlive the assertion deadline; it holds a large heap so
    /// each fork lasts long enough for the race to be hit within a few
    /// rounds, and it is Python because a shell forks too quickly for the
    /// in-flight window to be hit reliably. Every kill must close the stdout
    /// pipe promptly — an escaped child holds the write end open for its
    /// whole lifetime.
    ///
    /// Value: protects=the SIGSTOP-settle-SIGKILL rounds in
    /// kill_process_group; fails_when=the group is killed without being
    /// stopped first (a child forked at the kill escapes and holds the pipe
    /// open past the deadline; dropping the settle wait while the retry round
    /// remains is not independently pinned here because that round kills its
    /// survivor), or the fake stops completing forks (an empty process group
    /// passes every kill assertion); why_new=the unix kill was a single
    /// fire-and-forget SIGKILL and no test killed a child that was forking;
    /// seam=none
    #[cfg(unix)]
    #[tokio::test]
    async fn a_group_kill_closes_the_pipes_of_a_child_that_keeps_forking() {
        use std::os::unix::fs::PermissionsExt;
        use tokio::io::AsyncReadExt as _;

        fn fork_count(path: &std::path::Path) -> Option<u32> {
            std::fs::read_to_string(path)
                .ok()
                .and_then(|text| text.trim().parse().ok())
        }

        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("fake-yt-dlp");
        let ready = dir.path().join("ready");
        std::fs::write(
            &script,
            concat!(
                "#!/usr/bin/env python3\n",
                "import os, sys\n",
                "pad = bytearray(128 * 1024 * 1024)\n",
                "for i in range(0, len(pad), 4096):\n",
                "    pad[i] = 1\n",
                "n = 0\n",
                "while True:\n",
                "    pid = os.fork()\n",
                "    if pid == 0:\n",
                "        os.execvp('sleep', ['sleep', '6'])\n",
                "    n += 1\n",
                "    with open(sys.argv[1] + '.tmp', 'w') as f:\n",
                "        f.write(str(n))\n",
                "    os.replace(sys.argv[1] + '.tmp', sys.argv[1])\n",
                "    os.waitpid(-1, os.WNOHANG)\n",
            ),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

        const ROUNDS: usize = 12;
        for round in 0..ROUNDS {
            let _ = std::fs::remove_file(&ready);
            let children: DownloadChildren = Arc::new(ChildRegistry::new());
            let mut cmd = tokio::process::Command::new(&script);
            cmd.arg(&ready);
            cmd.stdout(Stdio::piped());
            cmd.stderr(Stdio::null());
            cmd.kill_on_drop(true);
            cmd.process_group(0);
            let mut child = cmd.spawn().unwrap();
            let mut stdout = child.stdout.take().expect("piped stdout");
            register_child(&children, "job-fork-race", 1, child).expect("registration");

            let ready_deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(15);
            let forks = loop {
                if let Some(n) = fork_count(&ready)
                    && n >= 2
                {
                    break n;
                }
                assert!(
                    tokio::time::Instant::now() < ready_deadline,
                    "round {round}: the fake yt-dlp reported fewer than two completed forks (python3 on PATH? process limit?)"
                );
                tokio::time::sleep(std::time::Duration::from_millis(2)).await;
            };
            // Require the loop to make progress before the kill: the kill
            // lands mid-fork instead of during interpreter startup, and a
            // fake that died on a failed fork fails the round instead of
            // passing it with an empty process group. Polled so a loaded
            // runner cannot starve the fake past a fixed sleep.
            let progress_deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
            loop {
                let later = fork_count(&ready).unwrap_or(0);
                if later > forks {
                    break;
                }
                assert!(
                    tokio::time::Instant::now() < progress_deadline,
                    "round {round}: the fake yt-dlp stopped completing forks before the kill ({forks})"
                );
                tokio::time::sleep(std::time::Duration::from_millis(2)).await;
            }

            assert_eq!(
                kill_download(&children, "job-fork-race").await,
                KillOutcome::TreeKillLanded,
                "round {round}: the group kill must land"
            );
            let closed = tokio::time::timeout(std::time::Duration::from_millis(1500), async {
                let mut buf = [0u8; 256];
                loop {
                    match stdout.read(&mut buf).await {
                        Ok(0) => break,
                        Ok(_) => {}
                        Err(_) => break,
                    }
                }
            })
            .await;
            assert!(
                closed.is_ok(),
                "round {round}: a child forked during the kill escaped and kept the stdout pipe open"
            );
        }
    }

    /// A kill that took its child off the registry keeps an in-flight mark
    /// until the group SIGKILL landed. The exit teardown waits on that mark
    /// before the process ends: the app exits without waiting for the
    /// blocking pool, and a kill cut off between its SIGSTOP and its SIGKILL
    /// would leave the group frozen forever.
    ///
    /// Value: protects=the in-flight mark noted under the registry lock on
    /// the take-for-kill paths and the wait in wait_for_in_flight_kills;
    /// fails_when=the mark drops before the group SIGKILL landed or is never
    /// counted (the wait returns with the child still alive); why_new=the
    /// stop-settle wait widened the take-then-kill window from one syscall
    /// to tens of milliseconds; seam=none
    #[cfg(unix)]
    #[tokio::test]
    async fn an_in_flight_kill_keeps_the_exit_wait_until_its_sigkill_landed() {
        let children: DownloadChildren = Arc::new(ChildRegistry::new());
        let mut cmd = tokio::process::Command::new("sleep");
        cmd.arg("30");
        cmd.process_group(0);
        cmd.kill_on_drop(true);
        let child = cmd.spawn().unwrap();
        let pid = child.id().expect("pid");
        register_child(&children, "job-in-flight", 1, child).expect("registration");

        let killing = tokio::spawn({
            let children = Arc::clone(&children);
            async move { kill_download(&children, "job-in-flight").await }
        });
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        while !children.lock().unwrap().is_empty() {
            assert!(
                tokio::time::Instant::now() < deadline,
                "the kill never took the child off the registry"
            );
            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        }
        assert!(
            children.wait_for_in_flight_kills(std::time::Duration::from_secs(5)),
            "the in-flight kill must finish within the wait bound"
        );
        // The wait returned only after the kill completed, so the group
        // SIGKILL landed before the mark dropped: the child is already dead
        // even though the kill task has not been awaited.
        let state = tokio::process::Command::new("ps")
            .args(["-o", "stat=", "-p", &pid.to_string()])
            .output()
            .await
            .unwrap();
        let stat = String::from_utf8_lossy(&state.stdout).trim().to_string();
        assert!(
            stat.is_empty() || stat.starts_with('Z'),
            "the wait returned before the group SIGKILL landed; child stat: {stat:?}"
        );
        assert_eq!(killing.await.unwrap(), KillOutcome::TreeKillLanded);
    }

    /// A child taken off the registry for a wait-or-kill decision counts as
    /// in flight until the taken pair is released, so the exit teardown's
    /// wait covers the paths that take the child before deciding to kill it.
    ///
    /// Value: protects=the in-flight mark in take_entry/take_child;
    /// fails_when=a taken child is not counted (the exit wait drains while
    /// it is still held); why_new=the metadata runner takes the child before
    /// its grace wait and only then kills the tree; seam=none
    #[cfg(unix)]
    #[tokio::test]
    async fn taking_a_child_keeps_the_in_flight_mark_until_released() {
        let children: DownloadChildren = Arc::new(ChildRegistry::new());
        let mut cmd = tokio::process::Command::new("sleep");
        cmd.arg("30");
        cmd.process_group(0);
        cmd.kill_on_drop(true);
        let child = cmd.spawn().unwrap();
        register_child(&children, "job-taken", 1, child).expect("registration");

        let (mut child, in_flight) = take_child(&children, "job-taken", 1).unwrap();
        assert!(
            !children.wait_for_in_flight_kills(std::time::Duration::from_millis(20)),
            "a taken child must still count as in flight"
        );
        drop(in_flight);
        assert!(
            children.wait_for_in_flight_kills(std::time::Duration::from_millis(20)),
            "releasing the mark must let the exit wait drain"
        );
        let _ = child.kill().await;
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
            "with no pid there is no group kill to land; only start_kill remains"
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
    /// Value: protects=the sealed check in register_child and the inline
    /// sealed kill; fails_when=a late registration is inserted after the
    /// sweep (the child survives the exit, or the map keeps an entry nothing
    /// will reap), or its kill is dispatched instead of issued before the
    /// call returns (the direct child is still running or stopped); why_new=
    /// the post-0.4.2 review found the spawn→register window and the app
    /// exits without waiting for the blocking pool; seam=none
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
        let pid = child.id().expect("pid");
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
        // The kill must be issued before register_child returns: the process
        // ends once the exit handler returns and never waits for the blocking
        // pool, so a dispatched kill or a stop-settle round there could be
        // lost or leave the group frozen. By now the direct child must be
        // dead (a zombie or reaped), never running or stopped.
        let state = tokio::process::Command::new("ps")
            .args(["-o", "stat=", "-p", &pid.to_string()])
            .output()
            .await
            .unwrap();
        let stat = String::from_utf8_lossy(&state.stdout).trim().to_string();
        assert!(
            stat.is_empty() || stat.starts_with('Z'),
            "the sealed kill must land before register_child returns; child stat: {stat:?}"
        );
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

    /// A kill that blocks on the OS leaves the async worker whenever a runtime
    /// drives the calling thread: the Windows sealed-registry kill is a
    /// `taskkill` spawn-wait that must not park the worker that is registering
    /// (the rule `kill_entry_async` encodes). A fire-and-forget kill — the
    /// Unix group SIGKILL — runs inline either way.
    #[tokio::test]
    async fn a_blocking_kill_runs_on_the_blocking_pool_under_a_runtime() {
        fn killer_of(blocking: bool) -> std::thread::ThreadId {
            let (tx, rx) = std::sync::mpsc::channel();
            dispatch_kill(blocking, move || {
                let _ = tx.send(std::thread::current().id());
            });
            rx.recv_timeout(std::time::Duration::from_secs(5))
                .expect("the kill must run")
        }
        assert_ne!(
            killer_of(true),
            std::thread::current().id(),
            "a blocking kill must not run on the async worker that is registering"
        );
        assert_eq!(
            killer_of(false),
            std::thread::current().id(),
            "a fire-and-forget kill runs inline"
        );
    }

    /// Without a runtime there is no blocking pool to hand the kill to; it
    /// must still run, inline, or a child refused by the sealed registry
    /// would outlive the exit teardown.
    #[test]
    fn a_blocking_kill_runs_inline_without_a_runtime() {
        let (tx, rx) = std::sync::mpsc::channel();
        dispatch_kill(true, move || {
            let _ = tx.send(std::thread::current().id());
        });
        assert_eq!(
            rx.recv_timeout(std::time::Duration::from_secs(5))
                .expect("the kill must run"),
            std::thread::current().id()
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
            batch_id: None,
            platform: "bilibili".into(),
            updated_at: None,
            package: None,
        };
        let downloader = crate::download::YtDlpDownloader::new(
            YtDlpConfig {
                yt_dlp_path: script.to_path_buf(),
                ffmpeg_path: None,
                deno_path: None,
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

    /// The 0.4.8 field report carried this exact line: Bilibili's playurl had
    /// assigned a P2P edge node (`*.edge.mountaintoys.cn`) that reset every
    /// TLS connection, and yt-dlp burned its ten same-URL retries on the dead
    /// node before giving up. Only connection-level markers may trigger the
    /// app-level retry — an HTTP 403 or an unsupported URL would fail
    /// identically on a fresh spawn and must not burn two more processes.
    ///
    /// Value: protects=the transport classifier behind the retry loop;
    /// fails_when=the marker list stops matching a real connection failure
    /// (retry never fires) or starts matching content errors (every doomed
    /// job costs three spawns); why_new=no app-level retry existed;
    /// seam=none
    #[test]
    fn transport_failures_are_classified_for_retry() {
        // One line per marker, each carrying exactly that marker and no
        // other: deleting any single entry from the marker lists must fail
        // this test on the platform that owns it.
        let mut transport_lines: Vec<&str> = vec![
            "ERROR: [SSL: UNEXPECTED_EOF_WHILE_READING] unexpected eof",
            "ERROR: [SSL: BAD_LENGTH] EOF occurred in violation of protocol",
            "ERROR: [SSL: SSL_ERROR_SYSCALL] unexpected eof",
            "ERROR: RemoteDisconnected('Remote end closed connection without response')",
            "ERROR: IncompleteRead",
            "ERROR: [download] Got error: 12345 bytes read, stream aborted",
            "ERROR: 67890 more expected",
            "ERROR: Response ended prematurely",
            "ERROR: Connection broken: ConnectionError('reset')",
            "ERROR: ('Connection reset by peer', OSError(54, 'ignored'))",
            "ERROR: ('Connection aborted.', OSError(9, 'ignored'))",
            "ERROR: The read operation timed out",
        ];
        #[cfg(target_os = "linux")]
        transport_lines.extend([
            "ERROR: [Errno 104] io failure",
            "ERROR: [Errno 110] io failure",
            "ERROR: [Errno 111] io failure",
            "ERROR: [Errno -2] io failure",
            "ERROR: [Errno -3] io failure",
            "ERROR: [Errno 101] io failure",
            "ERROR: [Errno 113] io failure",
        ]);
        #[cfg(target_os = "macos")]
        transport_lines.extend([
            "ERROR: [Errno 54] io failure",
            "ERROR: [Errno 60] io failure",
            "ERROR: [Errno 61] io failure",
            "ERROR: [Errno 2] io failure",
            "ERROR: [Errno 8] io failure",
            "ERROR: [Errno 51] io failure",
            "ERROR: [Errno 65] io failure",
        ]);
        #[cfg(target_os = "windows")]
        transport_lines.extend([
            "ERROR: [WinError 10053] io failure",
            "ERROR: [WinError 10054] io failure",
            "ERROR: [WinError 10060] io failure",
            "ERROR: [WinError 10061] io failure",
            "ERROR: [WinError 10051] io failure",
            "ERROR: [WinError 10065] io failure",
            "ERROR: [Errno 11001] io failure",
        ]);
        for line in &transport_lines {
            assert!(is_transport_failure(line), "marker lost for: {line}");
        }

        // The reported line, verbatim (0.4.8 field report).
        assert!(is_transport_failure(
            "ERROR: \r[download] Got error: [SSL: UNEXPECTED_EOF_WHILE_READING] EOF occurred in violation of protocol (_ssl.c:1082). Giving up after 10 retries"
        ));
        // A localized Windows failure: the number survives translation.
        #[cfg(target_os = "windows")]
        assert!(is_transport_failure(
            "ERROR: Got error: [WinError 10054] 远程主机强迫关闭了一个现有的连接。"
        ));

        // Only the terminal ERROR line decides: a transport WARNING that
        // yt-dlp itself recovered from must not turn a later fatal HTTP
        // error into two extra spawns.
        assert!(!is_transport_failure(
            "WARNING: [download] Got error: [Errno 104] Connection reset by peer. Retrying (1/10)...\nERROR: [download] HTTP Error 403: Forbidden"
        ));
        // ...while a terminal transport ERROR stays a retry even when an
        // earlier line was a rejection.
        assert!(is_transport_failure(
            "ERROR: [download] HTTP Error 403: Forbidden\nERROR: [download] Got error: [SSL: UNEXPECTED_EOF_WHILE_READING] EOF occurred in violation of protocol. Giving up after 10 retries"
        ));
        // A non-zero exit with no ERROR line at all (a sidecar crash) is not
        // transport: respawning it is speculative.
        assert!(!is_transport_failure(
            "WARNING: [download] Got error: [SSL: UNEXPECTED_EOF_WHILE_READING] EOF occurred in violation of protocol. Retrying (1/10)...\nTraceback (most recent call last):\n  ..."
        ));

        assert!(!is_transport_failure(
            "ERROR: [bilibili] 4: HTTP Error 403: Forbidden"
        ));
        assert!(!is_transport_failure(
            "ERROR: Unsupported URL: https://example.com/x"
        ));
        assert!(!is_transport_failure(
            "ERROR: ffmpeg is not installed. The streams will not be merged"
        ));
        assert!(!is_transport_failure(
            "ERROR: 该视频没有 Hi-Res 无损音源，无法下载 FLAC"
        ));
        assert!(!is_transport_failure(""));
    }

    /// Drives the real `ytdlp::download` path against a fake yt-dlp in
    /// `dir`, returning the outcome and how many spawns the fake recorded
    /// (one `spawn-<n>.done` marker per invocation — sequential by
    /// construction, since each retry awaits the previous spawn).
    #[cfg(any(unix, windows))]
    async fn drive_fake_download(
        dir: &std::path::Path,
        script: &std::path::Path,
    ) -> (Result<PathBuf, String>, usize) {
        let work_root = dir.join("work");
        let children: DownloadChildren = Arc::new(ChildRegistry::new());
        let stop_flags: StopFlags = Arc::new(Mutex::new(HashMap::new()));

        let job = crate::models::DownloadJob {
            uploader: String::new(),
            id: "job-retry".into(),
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
            batch_id: None,
            platform: "bilibili".into(),
            updated_at: None,
            package: None,
        };
        let downloader = crate::download::YtDlpDownloader::new(
            YtDlpConfig {
                yt_dlp_path: script.to_path_buf(),
                ffmpeg_path: None,
                deno_path: None,
            },
            work_root,
            None,
            children,
            stop_flags,
        );
        use crate::download::Downloader as _;
        let result = downloader.run(&job, 1, Box::new(|_| {})).await;
        let spawns = fake_spawns(dir);
        (result, spawns)
    }

    #[cfg(any(unix, windows))]
    fn fake_spawns(dir: &std::path::Path) -> usize {
        std::fs::read_dir(dir)
            .unwrap()
            .filter_map(|entry| entry.ok())
            .filter(|entry| entry.file_name().to_string_lossy().starts_with("spawn-"))
            .count()
    }

    /// Shared body of the transport-retry regressions: a fake yt-dlp that
    /// fails transport-classed on its first two spawns and then succeeds must
    /// make the app re-extract and try a fresh process, not inherit yt-dlp's
    /// same-URL retry policy (the dead-node mode from the 0.4.8 field report:
    /// Bilibili assigned a P2P edge node whose TLS endpoint reset every
    /// connection, and all ten in-process retries hit the same broken URL).
    ///
    /// Value: protects=the retry loop and its fresh-spawn semantics;
    /// fails_when=transport failures return without respawning (spawns stays
    /// 1 and the job fails); why_new=no app-level retry existed; seam=none
    #[cfg(any(unix, windows))]
    async fn assert_transport_failure_is_retried_with_a_fresh_spawn(
        dir: &std::path::Path,
        script: &std::path::Path,
    ) {
        let (result, spawns) = drive_fake_download(dir, script).await;
        let path = result.expect("a transport failure must be retried with a fresh extraction");
        assert!(
            path.exists(),
            "the fake's success output must be a real file"
        );
        assert_eq!(
            spawns, 3,
            "two transport failures then a success must take three spawns"
        );
        // The shortened same-URL retry budget must reach every spawned
        // yt-dlp as an exact argv pair: the default 10 is what made a dead
        // node cost ~2 minutes before the app-level retry could take over.
        // Every recorded spawn line must carry "… --retries 3
        // --fragment-retries 3 …" on token boundaries — a run that only
        // passes the flags on its first spawn, a fragment budget that
        // drifted (e.g. 30), or a retyped SAME_URL_RETRIES constant must
        // not slip through. Pinned on the unix fake (the Windows fake does
        // not record argv); the flag construction itself is shared by both
        // platforms.
        #[cfg(unix)]
        {
            let recorded = std::fs::read_to_string(dir.join("args.txt")).unwrap_or_default();
            let spawn_lines: Vec<&str> = recorded.lines().collect();
            assert_eq!(
                spawn_lines.len(),
                spawns,
                "one recorded argv line per spawn: {recorded}"
            );
            // Literal, not SAME_URL_RETRIES: the CHANGELOG promises 3, and a
            // test that derives its expectation from the constant under test
            // cannot notice the constant drifting.
            let budget = "3";
            for line in spawn_lines {
                let args: Vec<&str> = line.split_whitespace().collect();
                let exact = args.windows(4).any(|w| {
                    w[0] == "--retries"
                        && w[1] == budget
                        && w[2] == "--fragment-retries"
                        && w[3] == budget
                });
                assert!(
                    exact,
                    "every spawn must carry --retries {budget} --fragment-retries {budget}: {line}"
                );
            }
            // The delivered path must be the fake's real product inside the
            // job's work dir, not the script itself echoing its own path: a
            // regression in stdout-path selection must not pass this test.
            assert!(
                path.file_name()
                    .is_some_and(|name| name == "fake-product.mp4"),
                "the delivered path must be the fake's product: {}",
                path.display()
            );
            assert!(
                path.starts_with(dir.join("work")),
                "the product must live under the job's work dir: {}",
                path.display()
            );
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_transport_failure_is_retried_with_a_fresh_spawn() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("fake-yt-dlp");
        std::fs::write(
            &script,
            "#!/bin/sh\n\
             d=$(dirname \"$0\")\n\
             n=0\n\
             while [ -e \"$d/spawn-$n.done\" ]; do n=$((n+1)); done\n\
             : > \"$d/spawn-$n.done\"\n\
             printf '%s\\n' \"$*\" >> \"$d/args.txt\"\n\
             if [ \"$n\" -lt 2 ]; then\n\
               printf 'ERROR: \\r[download] Got error: [SSL: UNEXPECTED_EOF_WHILE_READING] EOF occurred in violation of protocol (_ssl.c:1082). Giving up after 10 retries\\n' >&2\n\
               exit 1\n\
             fi\n\
             o=\"\"\n\
             prev=\"\"\n\
             for a in \"$@\"; do\n\
               if [ \"$prev\" = \"-o\" ]; then o=\"$a\"; fi\n\
               prev=\"$a\"\n\
             done\n\
             out=\"$(dirname \"$o\")/fake-product.mp4\"\n\
             : > \"$out\"\n\
             printf '%s\\n' \"$out\"\n",
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

        assert_transport_failure_is_retried_with_a_fresh_spawn(dir.path(), &script).await;
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn a_transport_failure_is_retried_with_a_fresh_spawn() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("fake-yt-dlp.bat");
        std::fs::write(
            &script,
            "@echo off\r\n\
             set \"d=%~dp0\"\r\n\
             set /a n=0\r\n\
             :probe\r\n\
             if exist \"%d%spawn-%n%.done\" (\r\n\
               set /a n+=1\r\n\
               goto probe\r\n\
             )\r\n\
             echo x> \"%d%spawn-%n%.done\"\r\n\
             if %n% LSS 2 (\r\n\
               echo ERROR: [download] Got error: [WinError 10054] An existing connection was forcibly closed by the remote host 1>&2\r\n\
               exit /b 1\r\n\
             )\r\n\
             echo %~f0\r\n\
             exit /b 0\r\n",
        )
        .unwrap();

        assert_transport_failure_is_retried_with_a_fresh_spawn(dir.path(), &script).await;
    }

    /// Shared body of the no-retry regression: a failure the classifier must
    /// not treat as transport (an HTTP 403 here) ends the job after one
    /// spawn. Respawn-and-re-resolve cannot fix a rejected request, and the
    /// extra processes would just delay the failure the user needs to see.
    ///
    /// Value: protects=the classifier's negative side; fails_when=every
    /// failure is retried (spawns grows to the budget); why_new=no app-level
    /// retry existed; seam=none
    #[cfg(any(unix, windows))]
    async fn assert_non_transport_failure_is_not_retried(
        dir: &std::path::Path,
        script: &std::path::Path,
    ) {
        let (result, spawns) = drive_fake_download(dir, script).await;
        let err = result.expect_err("an HTTP error is not a transport failure");
        assert!(err.contains("HTTP Error 403"), "unexpected error: {err}");
        assert_eq!(spawns, 1, "a non-transport failure must not respawn");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_non_transport_failure_is_not_retried() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("fake-yt-dlp");
        std::fs::write(
            &script,
            "#!/bin/sh\n\
             d=$(dirname \"$0\")\n\
             n=0\n\
             while [ -e \"$d/spawn-$n.done\" ]; do n=$((n+1)); done\n\
             : > \"$d/spawn-$n.done\"\n\
             printf 'ERROR: [bilibili] Unable to download JSON metadata: HTTP Error 403: Forbidden\\n' >&2\n\
             exit 1\n",
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

        assert_non_transport_failure_is_not_retried(dir.path(), &script).await;
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn a_non_transport_failure_is_not_retried() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("fake-yt-dlp.bat");
        std::fs::write(
            &script,
            "@echo off\r\n\
             set \"d=%~dp0\"\r\n\
             set /a n=0\r\n\
             :probe\r\n\
             if exist \"%d%spawn-%n%.done\" (\r\n\
               set /a n+=1\r\n\
               goto probe\r\n\
             )\r\n\
             echo x> \"%d%spawn-%n%.done\"\r\n\
             echo ERROR: [bilibili] Unable to download JSON metadata: HTTP Error 403: Forbidden 1>&2\r\n\
             exit /b 1\r\n",
        )
        .unwrap();

        assert_non_transport_failure_is_not_retried(dir.path(), &script).await;
    }

    /// Shared body of the retry-exhaustion regression: a node that never
    /// recovers ends the job after the full budget, the raw SSL cause
    /// survives in the message (diagnosis), and the message says the
    /// automatic retries were exhausted (the user's cue to retry later).
    ///
    /// Value: protects=the retry budget bound and the exhaustion hint;
    /// fails_when=the loop retries without bound (the run hangs), or the
    /// failure ships without saying what happened; why_new=no app-level
    /// retry existed; seam=none
    #[cfg(any(unix, windows))]
    async fn assert_exhausted_transport_retries_fail_with_a_hint(
        dir: &std::path::Path,
        script: &std::path::Path,
    ) {
        let (result, spawns) = drive_fake_download(dir, script).await;
        let err = result.expect_err("a node that never recovers must fail the job");
        assert!(
            err.contains("UNEXPECTED_EOF_WHILE_READING"),
            "the raw cause must survive into the error: {err}"
        );
        assert!(
            err.contains(&format!("已自动重试 {} 次", spawns - 1)),
            "the message's retry count must match the respawns: {err}"
        );
        assert_eq!(spawns, 3, "the retry budget is three spawns");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn exhausted_transport_retries_fail_with_a_hint() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("fake-yt-dlp");
        std::fs::write(
            &script,
            "#!/bin/sh\n\
             d=$(dirname \"$0\")\n\
             n=0\n\
             while [ -e \"$d/spawn-$n.done\" ]; do n=$((n+1)); done\n\
             : > \"$d/spawn-$n.done\"\n\
             printf 'ERROR: [download] Got error: [SSL: UNEXPECTED_EOF_WHILE_READING] EOF occurred in violation of protocol (_ssl.c:1082). Giving up after 10 retries\\n' >&2\n\
             exit 1\n",
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

        assert_exhausted_transport_retries_fail_with_a_hint(dir.path(), &script).await;
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn exhausted_transport_retries_fail_with_a_hint() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("fake-yt-dlp.bat");
        std::fs::write(
            &script,
            "@echo off\r\n\
             set \"d=%~dp0\"\r\n\
             set /a n=0\r\n\
             :probe\r\n\
             if exist \"%d%spawn-%n%.done\" (\r\n\
               set /a n+=1\r\n\
               goto probe\r\n\
             )\r\n\
             echo x> \"%d%spawn-%n%.done\"\r\n\
             echo ERROR: [download] Got error: [SSL: UNEXPECTED_EOF_WHILE_READING] EOF occurred in violation of protocol 1>&2\r\n\
             exit /b 1\r\n",
        )
        .unwrap();

        assert_exhausted_transport_retries_fail_with_a_hint(dir.path(), &script).await;
    }

    /// A stop that lands between transport retries must end the run as that
    /// stop kind says, not race the next spawn. The flag is set once the
    /// first child has provably exited (its pid no longer resolves), so the
    /// stop is seen by the retry wait; deleting the fake makes any
    /// unauthorized respawn fail to exec — a spawn error instead of the stop
    /// error, which pins the no-respawn rule deterministically.
    ///
    /// Value: protects=the stop checks around the retry wait for both stop
    /// kinds; fails_when=the retry wait ignores the flag and respawns a job
    /// the user stopped; why_new=no retry wait existed; seam=none
    #[cfg(unix)]
    async fn assert_stop_between_transport_retries(
        stop: StopKind,
        expected_message: &str,
        job_id: &str,
    ) {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("fake-yt-dlp");
        std::fs::write(
            &script,
            "#!/bin/sh\n\
             d=$(dirname \"$0\")\n\
             echo $$ > \"$d/child.pid\"\n\
             n=0\n\
             while [ -e \"$d/spawn-$n.done\" ]; do n=$((n+1)); done\n\
             : > \"$d/spawn-$n.done\"\n\
             printf 'ERROR: [download] Got error: [SSL: UNEXPECTED_EOF_WHILE_READING] EOF occurred in violation of protocol (_ssl.c:1082). Giving up after 10 retries\\n' >&2\n\
             exit 1\n",
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

        let work_root = dir.path().join("work");
        let children: DownloadChildren = Arc::new(ChildRegistry::new());
        let stop_flags: StopFlags = Arc::new(Mutex::new(HashMap::new()));

        let job = crate::models::DownloadJob {
            uploader: String::new(),
            id: job_id.into(),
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
            batch_id: None,
            platform: "bilibili".into(),
            updated_at: None,
            package: None,
        };
        let downloader = crate::download::YtDlpDownloader::new(
            YtDlpConfig {
                yt_dlp_path: script.clone(),
                ffmpeg_path: None,
                deno_path: None,
            },
            work_root,
            None,
            children,
            Arc::clone(&stop_flags),
        );

        let handle = tokio::spawn(async move {
            use crate::download::Downloader as _;
            downloader.run(&job, 1, Box::new(|_| {})).await
        });

        // Wait until the first child has exited and been reaped: the pid
        // stops resolving only after the run's wait() returned, so the stop
        // below necessarily lands after the attempt, inside the retry wait.
        let pid_file = dir.path().join("child.pid");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            assert!(
                std::time::Instant::now() < deadline,
                "the fake yt-dlp never exited"
            );
            if let Ok(text) = std::fs::read_to_string(&pid_file)
                && let Ok(pid) = text.trim().parse::<i32>()
                && unsafe { libc::kill(pid, 0) } != 0
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }

        std::fs::remove_file(&script).unwrap();
        stop_flags.lock().unwrap().insert(job_id.to_string(), stop);

        let err = tokio::time::timeout(std::time::Duration::from_secs(10), handle)
            .await
            .expect("the retry wait must react to the stop flag")
            .expect("join the download task")
            .expect_err("a stopped download returns Err");
        assert!(err.contains(expected_message), "unexpected error: {err}");
        assert_eq!(
            fake_spawns(dir.path()),
            1,
            "a stopped run must not respawn the downloader"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_pause_between_transport_retries_ends_paused_without_another_spawn() {
        assert_stop_between_transport_retries(StopKind::Pause, "用户暂停下载", "job-retry-pause")
            .await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_cancel_between_transport_retries_ends_cancelled_without_another_spawn() {
        assert_stop_between_transport_retries(StopKind::Cancel, "用户取消下载", "job-retry-cancel")
            .await;
    }

    /// Shared body of the no-retry-on-local-failure regression: a spawn that
    /// exits zero without printing a path is a `?`-propagated AppError
    /// (AttemptError::Fatal through the From impl), never transport — it
    /// must fail the job on the first spawn, unwrapped by the retry hint.
    ///
    /// Value: protects=the From<AppError> Fatal default (local errors never
    /// retry); fails_when=the conversion yields Transport, respawning twice
    /// and burying the cause in the exhaustion hint; why_new=no test drove a
    /// `?`-propagated failure through the retry loop; seam=none
    #[cfg(any(unix, windows))]
    async fn assert_missing_final_path_is_not_retried(
        dir: &std::path::Path,
        script: &std::path::Path,
    ) {
        let (result, spawns) = drive_fake_download(dir, script).await;
        let err = result.expect_err("a missing final path must fail the job");
        assert!(err.contains("未返回输出路径"), "unexpected error: {err}");
        assert!(
            !err.contains("自动重试"),
            "a Fatal error must not be wrapped in the retry hint: {err}"
        );
        assert_eq!(spawns, 1, "a Fatal error must not respawn");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_missing_final_path_is_not_retried() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("fake-yt-dlp");
        std::fs::write(
            &script,
            "#!/bin/sh\n\
             d=$(dirname \"$0\")\n\
             n=0\n\
             while [ -e \"$d/spawn-$n.done\" ]; do n=$((n+1)); done\n\
             : > \"$d/spawn-$n.done\"\n\
             exit 0\n",
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

        assert_missing_final_path_is_not_retried(dir.path(), &script).await;
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn a_missing_final_path_is_not_retried() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("fake-yt-dlp.bat");
        std::fs::write(
            &script,
            "@echo off\r\n\
             set \"d=%~dp0\"\r\n\
             set /a n=0\r\n\
             :probe\r\n\
             if exist \"%d%spawn-%n%.done\" (\r\n\
               set /a n+=1\r\n\
               goto probe\r\n\
             )\r\n\
             echo x> \"%d%spawn-%n%.done\"\r\n\
             exit /b 0\r\n",
        )
        .unwrap();

        assert_missing_final_path_is_not_retried(dir.path(), &script).await;
    }

    /// The retry wait is sliced so a stop is honored within one poll
    /// interval, not after the whole wait. Virtual time makes the latency
    /// contract deterministic: a single-sleep implementation would notice
    /// the stop only at the 1s deadline.
    ///
    /// Value: protects=wait_before_retry's sliced stop poll; fails_when=the
    /// wait becomes one sleep with a single post-hoc check (a pause is
    /// noticed up to a second late); why_new=no test observed the wait's
    /// latency contract; seam=none
    #[tokio::test(start_paused = true)]
    async fn wait_before_retry_honors_a_stop_within_one_poll_slice() {
        let stop_flags: StopFlags = Arc::new(Mutex::new(HashMap::new()));
        let flags = Arc::clone(&stop_flags);
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            flags
                .lock()
                .unwrap()
                .insert("job-wait".to_string(), StopKind::Pause);
        });
        let start = tokio::time::Instant::now();
        let err = wait_before_retry(&stop_flags, "job-wait")
            .await
            .expect_err("a stop inside the wait must surface as Err");
        let noticed_after = start.elapsed();
        assert!(
            err.to_string().contains("用户暂停下载"),
            "unexpected error: {err}"
        );
        assert!(
            noticed_after < std::time::Duration::from_millis(600),
            "the stop must be noticed within one poll slice, took {noticed_after:?}"
        );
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
            KillOutcome::TreeKillLanded,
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
            kill_stale_resolves(&children, None, None).await,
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

    /// The real rejection from a 充电专属 preview-only response: the selector
    /// wants an audio-only stream but Bilibili offered only preview durl.
    #[test]
    fn detects_the_bilibili_missing_format_rejection() {
        let real = "yt-dlp 下载失败: ERROR: [BiliBili] BV14aCizuEh6: Requested format is not available. Use --list-formats for a list of available formats";
        assert!(is_missing_bilibili_format(real));

        let transport = "yt-dlp 下载失败: ERROR: [BiliBili] Unable to download JSON metadata: HTTPSConnectionPool(host='api.bilibili.com', port=443): Max retries exceeded (Caused by SSLError(SSLEOFError(8, '[SSL: UNEXPECTED_EOF_WHILE_READING] EOF occurred in violation of protocol')))";
        assert!(!is_missing_bilibili_format(transport));

        let resolve = "yt-dlp 下载失败: ERROR: [BiliBili] Unable to extract initial state";
        assert!(!is_missing_bilibili_format(resolve));

        let generic = "yt-dlp 下载失败: ffmpeg exited with code 1";
        assert!(!is_missing_bilibili_format(generic));

        // Only the terminal ERROR line decides: an earlier recoverable line
        // must not rewrite a different failure, same rule as the transport
        // classifier.
        let earlier = "yt-dlp 下载失败: ERROR: [BiliBili] BV1: Requested format is not available\nERROR: HTTP Error 403: Forbidden";
        assert!(!is_missing_bilibili_format(earlier));

        let other_extractor =
            "yt-dlp 下载失败: ERROR: [SomeExtractor] BV1: Requested format is not available";
        assert!(!is_missing_bilibili_format(other_extractor));
    }

    #[test]
    fn upower_hint_maps_only_unplayable_exclusive_videos() {
        use crate::bilibili_view::UpowerState;
        let state = |exclusive, playable| {
            Some(UpowerState {
                exclusive,
                playable,
            })
        };
        assert_eq!(
            upower_hint(state(true, false)),
            Some(UPOWER_EXCLUSIVE_MESSAGE)
        );
        assert_eq!(upower_hint(state(true, true)), None);
        assert_eq!(upower_hint(state(false, false)), None);
        assert_eq!(upower_hint(state(false, true)), None);
        assert_eq!(upower_hint(None), None);
    }

    #[test]
    fn cookie_header_from_jar_keeps_only_live_bilibili_cookies() {
        let dir = tempfile::tempdir().unwrap();
        let jar = dir.path().join("cookies.txt");
        let text = "# Netscape HTTP Cookie File\n\
            .bilibili.com\tTRUE\t/\tFALSE\t0\tSESSDATA\tabc123\n\
            .bilibili.com\tTRUE\t/\tFALSE\t1\tbuvid3\texpired\n\
            example.com\tFALSE\t/\tFALSE\t0\tsid\tforeign\n";
        std::fs::write(&jar, text).unwrap();
        assert_eq!(
            cookie_header_from_jar(&jar).as_deref(),
            Some("SESSDATA=abc123")
        );

        assert_eq!(
            cookie_header_from_jar(&dir.path().join("missing.txt")),
            None
        );
    }

    /// Guards run before the probe is awaited, so unrelated failures never
    /// touch the network: the probe body sets a flag only when polled.
    #[tokio::test]
    async fn explain_format_failure_never_probes_unrelated_errors() {
        use crate::bilibili_view::UpowerState;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        let polled = Arc::new(AtomicBool::new(false));
        let flag = polled.clone();
        let probe = async move {
            flag.store(true, Ordering::SeqCst);
            Some(UpowerState {
                exclusive: true,
                playable: false,
            })
        };
        let unrelated = "yt-dlp 下载失败: ffmpeg exited with code 1";
        let err = explain_format_failure_with(
            AppError::Message(unrelated.into()),
            "https://www.bilibili.com/video/BV14aCizuEh6",
            "job-1",
            probe,
        )
        .await;
        assert!(matches!(&err, AppError::Message(m) if m.as_str() == unrelated));
        assert!(
            !polled.load(Ordering::SeqCst),
            "the probe must not be polled"
        );
    }

    #[tokio::test]
    async fn explain_format_failure_never_probes_non_bilibili_urls() {
        use crate::bilibili_view::UpowerState;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        let polled = Arc::new(AtomicBool::new(false));
        let flag = polled.clone();
        let probe = async move {
            flag.store(true, Ordering::SeqCst);
            Some(UpowerState {
                exclusive: true,
                playable: false,
            })
        };
        let matching = "yt-dlp 下载失败: ERROR: [BiliBili] BV14aCizuEh6: Requested format is not available. Use --list-formats for a list of available formats";
        let err = explain_format_failure_with(
            AppError::Message(matching.into()),
            "https://example.com/watch?v=abc123",
            "job-2",
            probe,
        )
        .await;
        assert!(matches!(&err, AppError::Message(m) if m.as_str() == matching));
        assert!(
            !polled.load(Ordering::SeqCst),
            "the probe must not be polled"
        );
    }

    /// Pins the composition: only a probe reporting an unplayable exclusive
    /// video replaces the error; every other state keeps it verbatim.
    #[tokio::test]
    async fn explain_format_failure_replaces_only_unplayable_exclusive_videos() {
        use crate::bilibili_view::UpowerState;
        let matching = "yt-dlp 下载失败: ERROR: [BiliBili] BV14aCizuEh6: Requested format is not available. Use --list-formats for a list of available formats";
        let url = "https://www.bilibili.com/video/BV14aCizuEh6";
        let state = |exclusive, playable| {
            std::future::ready(Some(UpowerState {
                exclusive,
                playable,
            }))
        };

        let err = explain_format_failure_with(
            AppError::Message(matching.into()),
            url,
            "job-3",
            state(true, false),
        )
        .await;
        assert!(
            matches!(&err, AppError::Message(m) if m.as_str() == UPOWER_EXCLUSIVE_MESSAGE),
            "an unplayable exclusive video must get the charge hint"
        );

        for (exclusive, playable) in [(true, true), (false, false), (false, true)] {
            let err = explain_format_failure_with(
                AppError::Message(matching.into()),
                url,
                "job-4",
                state(exclusive, playable),
            )
            .await;
            assert!(
                matches!(&err, AppError::Message(m) if m.as_str() == matching),
                "state ({exclusive}, {playable}) must keep the original error"
            );
        }

        let err = explain_format_failure_with(
            AppError::Message(matching.into()),
            url,
            "job-5",
            std::future::ready(None),
        )
        .await;
        assert!(matches!(&err, AppError::Message(m) if m.as_str() == matching));
    }
}
