//! Bilibili offline package: subtitles, danmaku ASS, cover and Jellyfin NFO
//! written beside a downloaded video.
//!
//! [`generate`] is called by the download runner after a Bilibili video lands
//! (the artifacts go into the job's work dir and ride the relocation), and by
//! the backfill command for already-downloaded videos (the artifacts go
//! straight to the save dir). An artifact never overwrites an existing file,
//! and every outcome (done / skipped / failed plus a user-facing message) is
//! recorded in the [`OfflinePackage`] manifest persisted on the job row.

use std::collections::HashSet;
use std::fmt::Write as _;
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::Value;

use crate::models::{OfflinePackage, PackageArtifact, PackageArtifactKind, PackageArtifactStatus};

const REFERER: &str = "https://www.bilibili.com/";
/// Cover downloads larger than this are refused (real covers are ~50 KB).
const MAX_COVER_BYTES: u64 = 10 * 1024 * 1024;
/// Upper bound for the danmaku XML, compressed and inflated (real files are
/// a few hundred KB; the cap stops a decompression bomb).
const MAX_DANMAKU_BYTES: usize = 32 * 1024 * 1024;
/// Subtitles are the one artifact that needs the logged-in session; a
/// retried attempt re-reads the track list because the `subtitle_url`
/// auth_key expires.
const SUBTITLE_ATTEMPTS: u32 = 3;
const SUBTITLE_RETRY_DELAYS_SECS: [u64; 2] = [2, 4];

/// Inputs for one offline-package generation.
pub struct PackageRequest {
    /// API origin, `https://api.bilibili.com` in production (tests point it
    /// at a local server).
    pub api_base: String,
    /// Directory the artifacts are written into (the video's directory).
    pub dir: PathBuf,
    /// The video file's stem — every artifact name is derived from it.
    pub stem: String,
    pub bvid: String,
    pub page_index: u32,
    pub title: String,
    pub uploader: String,
    pub duration_secs: Option<u64>,
    pub webpage_url: String,
    /// Cover fallback when the view API yields none.
    pub thumbnail_url: Option<String>,
    /// `name=value; …` cookie header; None when not logged in (subtitles are
    /// the only artifact that needs it).
    pub cookie_header: Option<String>,
}

impl PackageRequest {
    /// The production API origin.
    pub const API_BASE: &'static str = "https://api.bilibili.com";
}

/// Generate the package for one Bilibili video page. Never fails as a whole:
/// every artifact records its own outcome.
pub async fn generate(client: &reqwest::Client, req: &PackageRequest) -> OfflinePackage {
    let view = fetch_view(client, req).await;
    let view_ref = view.as_ref().ok();
    let subtitle = build_subtitle(client, req, view_ref).await;
    let danmaku = build_danmaku(client, req, view_ref).await;
    let cover = build_cover(client, req, view_ref).await;
    let nfo = build_nfo(req, view_ref, cover.file.as_deref());
    OfflinePackage {
        artifacts: vec![subtitle, danmaku, cover.artifact, nfo],
        generated_at: Some(chrono::Utc::now().format("%Y-%m-%d %H:%M:%S").to_string()),
    }
}

/// The fields the package needs from the Bilibili view API. The job row has
/// no cid, so the view answer is also how the page's cid is recovered.
struct ViewInfo {
    cid: Option<u64>,
    desc: String,
    pubdate: Option<i64>,
    tname: String,
    owner_name: String,
    pic: Option<String>,
}

async fn fetch_view(client: &reqwest::Client, req: &PackageRequest) -> Result<ViewInfo, String> {
    let url = format!("{}/x/web-interface/view?bvid={}", req.api_base, req.bvid);
    let mut builder = client
        .get(&url)
        .header("User-Agent", crate::bilibili_view::USER_AGENT)
        .header("Referer", REFERER);
    if let Some(cookie) = req.cookie_header.as_deref() {
        builder = builder.header("Cookie", cookie);
    }
    let body: Value = builder
        .send()
        .await
        .map_err(|e| format!("view API 请求失败: {e}"))?
        .json()
        .await
        .map_err(|e| format!("view API JSON 解析失败: {e}"))?;
    let code = body.get("code").and_then(Value::as_i64).unwrap_or(-1);
    if code != 0 {
        return Err(format!("view API 返回 code {code}"));
    }
    let data = body
        .get("data")
        .ok_or_else(|| "view API 无 data".to_string())?;
    let cid = data
        .get("pages")
        .and_then(Value::as_array)
        .and_then(|pages| pages.get(req.page_index.saturating_sub(1) as usize))
        .and_then(|page| page.get("cid"))
        .and_then(Value::as_u64);
    Ok(ViewInfo {
        cid,
        desc: data
            .get("desc")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        pubdate: data.get("pubdate").and_then(Value::as_i64),
        tname: data
            .get("tname")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        owner_name: data
            .pointer("/owner/name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        pic: data
            .get("pic")
            .and_then(Value::as_str)
            .map(crate::space::normalize_cover),
    })
}

struct SubtitleTrack {
    lan: String,
    url: String,
}

enum SubtitleError {
    /// player/v2 answered -101 with the stored cookie: the session is dead.
    AuthExpired,
    /// Anything worth another attempt with a fresh track list.
    Retry(String),
}

async fn build_subtitle(
    client: &reqwest::Client,
    req: &PackageRequest,
    view: Option<&ViewInfo>,
) -> PackageArtifact {
    let kind = PackageArtifactKind::Subtitle;
    if req.cookie_header.is_none() {
        return skipped(kind, "未登录，未下载字幕");
    }
    let Some(view) = view else {
        return failed(kind, "无法获取视频信息（view API）");
    };
    let Some(cid) = view.cid else {
        return failed(kind, "无法定位视频分 P（cid 缺失）");
    };
    let mut last_err = String::new();
    let mut partial: Option<PackageArtifact> = None;
    for attempt in 0..SUBTITLE_ATTEMPTS {
        if attempt > 0 {
            let delay = SUBTITLE_RETRY_DELAYS_SECS[(attempt - 1) as usize];
            tokio::time::sleep(Duration::from_secs(delay)).await;
        }
        match fetch_subtitle_tracks(client, req, cid).await {
            Err(SubtitleError::AuthExpired) => return skipped(kind, "登录已失效，未下载字幕"),
            Err(SubtitleError::Retry(err)) => last_err = err,
            Ok(tracks) if tracks.is_empty() => return skipped(kind, "该视频没有字幕"),
            Ok(tracks) => match write_subtitle_tracks(client, req, &tracks).await {
                Ok(artifact) if artifact.message.is_none() => return artifact,
                // A partial failure gets the same retry as a total one: the
                // missing track may just have hit a stale auth_key or a 429.
                // Keep the partial artifact as the fallback result.
                Ok(artifact) => partial = Some(artifact),
                Err(err) => last_err = err,
            },
        }
    }
    partial.unwrap_or_else(|| failed(kind, format!("字幕下载失败: {last_err}")))
}

async fn fetch_subtitle_tracks(
    client: &reqwest::Client,
    req: &PackageRequest,
    cid: u64,
) -> Result<Vec<SubtitleTrack>, SubtitleError> {
    let url = format!("{}/x/player/v2?bvid={}&cid={cid}", req.api_base, req.bvid);
    let mut builder = client
        .get(&url)
        .header("User-Agent", crate::bilibili_view::USER_AGENT)
        .header("Referer", REFERER);
    if let Some(cookie) = req.cookie_header.as_deref() {
        builder = builder.header("Cookie", cookie);
    }
    let body: Value = builder
        .send()
        .await
        .map_err(|e| SubtitleError::Retry(format!("player/v2 请求失败: {e}")))?
        .json()
        .await
        .map_err(|e| SubtitleError::Retry(format!("player/v2 JSON 解析失败: {e}")))?;
    let code = body.get("code").and_then(Value::as_i64).unwrap_or(-1);
    if code == -101 {
        return Err(SubtitleError::AuthExpired);
    }
    if code != 0 {
        return Err(SubtitleError::Retry(format!("player/v2 返回 code {code}")));
    }
    let subtitles = body
        .pointer("/data/subtitle/subtitles")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let tracks: Vec<SubtitleTrack> = subtitles
        .iter()
        .filter_map(|track| {
            let url = track
                .get("subtitle_url")
                .and_then(Value::as_str)
                .unwrap_or("");
            if url.is_empty() {
                return None;
            }
            Some(SubtitleTrack {
                lan: track
                    .get("lan")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                url: normalize_subtitle_url(url),
            })
        })
        .collect();
    // A non-empty track list with no usable URL is the rate-limit "fake
    // empty" shape: retry instead of reporting that the video has no
    // subtitles.
    if !subtitles.is_empty() && tracks.is_empty() {
        return Err(SubtitleError::Retry("字幕列表缺少下载地址".into()));
    }
    Ok(tracks)
}

/// Bilibili's `subtitle_url` is protocol-relative (`//aisubtitle…`).
fn normalize_subtitle_url(url: &str) -> String {
    if let Some(rest) = url.strip_prefix("//") {
        format!("https://{rest}")
    } else {
        url.to_string()
    }
}

async fn write_subtitle_tracks(
    client: &reqwest::Client,
    req: &PackageRequest,
    tracks: &[SubtitleTrack],
) -> Result<PackageArtifact, String> {
    let kind = PackageArtifactKind::Subtitle;
    let mut files = Vec::new();
    let mut failures = Vec::new();
    let mut used: HashSet<String> = HashSet::new();
    for track in tracks {
        let desired = format!("{}.{}.srt", req.stem, sanitize_lan(&track.lan));
        let name = unique_name(&mut used, &desired);
        if req.dir.join(&name).is_file() {
            // An earlier attempt (or a previous backfill) already wrote this
            // track: keep it instead of fetching again.
            files.push(name);
            continue;
        }
        let srt = match fetch_subtitle_srt(client, &track.url).await {
            Ok(srt) => srt,
            Err(err) => {
                failures.push(format!("{}: {err}", display_lan(&track.lan)));
                continue;
            }
        };
        match write_new_file(&req.dir, &name, srt.as_bytes()) {
            Ok(_) => files.push(name),
            Err(err) => failures.push(format!("{name}: {err}")),
        }
    }
    if files.is_empty() {
        return Err(failures.join("；"));
    }
    let message = if failures.is_empty() {
        None
    } else {
        Some(format!("部分字幕轨失败: {}", failures.join("；")))
    };
    Ok(PackageArtifact {
        kind,
        status: PackageArtifactStatus::Done,
        files,
        message,
    })
}

/// The CDN host serves the subtitle JSON by its time-limited auth_key URL;
/// the login cookie never goes here.
async fn fetch_subtitle_srt(client: &reqwest::Client, url: &str) -> Result<String, String> {
    let body: Value = client
        .get(url)
        .header("User-Agent", crate::bilibili_view::USER_AGENT)
        .header("Referer", REFERER)
        .send()
        .await
        .map_err(|e| format!("字幕请求失败: {e}"))?
        .json()
        .await
        .map_err(|e| format!("字幕 JSON 解析失败: {e}"))?;
    subtitle_json_to_srt(&body)
}

/// Convert a Bilibili subtitle JSON document (`{"body":[{"from":…,"to":…,
/// "content":"…"}]}`) into SubRip text. An empty body is an error so the
/// caller retries: Bilibili's rate limit answers with a "fake empty" body.
fn subtitle_json_to_srt(body: &Value) -> Result<String, String> {
    let cues = body
        .get("body")
        .and_then(Value::as_array)
        .ok_or_else(|| "字幕 JSON 缺少 body".to_string())?;
    let mut out = String::new();
    let mut index = 0u32;
    for cue in cues {
        let (Some(from), Some(to)) = (
            cue.get("from").and_then(Value::as_f64),
            cue.get("to").and_then(Value::as_f64),
        ) else {
            continue;
        };
        let content = cue.get("content").and_then(Value::as_str).unwrap_or("");
        // Blank lines delimit SRT cues: uploader-supplied text containing one
        // could inject an extra cue, so only non-empty trimmed lines survive.
        let text: String = content
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .collect::<Vec<_>>()
            .join("\n");
        if text.is_empty() {
            continue;
        }
        index += 1;
        out.push_str(&format!(
            "{index}\n{} --> {}\n{text}\n\n",
            srt_time(from),
            srt_time(to)
        ));
    }
    if index == 0 {
        return Err("字幕内容为空".into());
    }
    Ok(out)
}

/// SRT timestamp `HH:MM:SS,mmm`.
fn srt_time(secs: f64) -> String {
    let total_ms = (secs.max(0.0) * 1000.0).round() as u64;
    let ms = total_ms % 1000;
    let s = (total_ms / 1000) % 60;
    let m = (total_ms / 60_000) % 60;
    let h = total_ms / 3_600_000;
    format!("{h:02}:{m:02}:{s:02},{ms:03}")
}

/// A language tag safe as a file-name segment (`zh-Hans`, `ai-zh`, …
/// survive; anything else is dropped; empty falls back to `und`).
fn sanitize_lan(lan: &str) -> String {
    let cleaned: String = lan
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric() || *ch == '-' || *ch == '_')
        .collect();
    if cleaned.is_empty() {
        "und".to_string()
    } else {
        cleaned
    }
}

fn display_lan(lan: &str) -> String {
    if lan.is_empty() {
        "字幕".to_string()
    } else {
        lan.to_string()
    }
}

/// `desired`, or `…-2`, `…-3` (before the extension) when an earlier track
/// already took the name.
fn unique_name(used: &mut HashSet<String>, desired: &str) -> String {
    if used.insert(desired.to_string()) {
        return desired.to_string();
    }
    let mut nth = 2u32;
    loop {
        let candidate = match desired.rsplit_once('.') {
            Some((stem, ext)) => format!("{stem}-{nth}.{ext}"),
            None => format!("{desired}-{nth}"),
        };
        if used.insert(candidate.clone()) {
            return candidate;
        }
        nth += 1;
    }
}

async fn build_danmaku(
    client: &reqwest::Client,
    req: &PackageRequest,
    view: Option<&ViewInfo>,
) -> PackageArtifact {
    let kind = PackageArtifactKind::Danmaku;
    let Some(view) = view else {
        return failed(kind, "无法获取视频信息（view API）");
    };
    let Some(cid) = view.cid else {
        return failed(kind, "无法定位视频分 P（cid 缺失）");
    };
    let url = format!("{}/x/v1/dm/list.so?oid={cid}", req.api_base);
    let resp = match client
        .get(&url)
        .header("User-Agent", crate::bilibili_view::USER_AGENT)
        .header("Referer", REFERER)
        .send()
        .await
    {
        Ok(resp) => resp,
        Err(e) => return failed(kind, format!("弹幕请求失败: {e}")),
    };
    if !resp.status().is_success() {
        return failed(kind, format!("弹幕请求失败: HTTP {}", resp.status()));
    }
    let content_encoding = resp
        .headers()
        .get(reqwest::header::CONTENT_ENCODING)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .to_string();
    let raw = match read_body_limited(resp, MAX_DANMAKU_BYTES as u64, "弹幕响应").await {
        Ok(bytes) => bytes,
        Err(e) => return failed(kind, e),
    };
    let bytes = match decode_danmaku_body(&content_encoding, raw) {
        Ok(bytes) => bytes,
        Err(e) => return failed(kind, e),
    };
    let (ass, count) = match crate::danmaku::xml_to_ass(&bytes, &req.stem) {
        Ok(parsed) => parsed,
        Err(e) => return failed(kind, format!("弹幕转换失败: {e}")),
    };
    if count == 0 {
        return skipped(kind, "该视频没有弹幕");
    }
    let name = format!("{}.danmaku.ass", req.stem);
    write_single(kind, &req.dir, &name, ass.as_bytes())
}

/// The danmaku endpoint answers `Content-Encoding: deflate` with a raw
/// deflate body even when the request carried no Accept-Encoding (the shared
/// reqwest client has no decompression feature). Inflate when the header or
/// the bytes demand it; a body that already starts with `<` (after an
/// optional UTF-8 BOM) is used as is. Inflating stops at
/// [`MAX_DANMAKU_BYTES`]: a tiny stream must not expand without bound.
fn decode_danmaku_body(content_encoding: &str, raw: Vec<u8>) -> Result<Vec<u8>, String> {
    let raw = match raw.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        Some(rest) => rest.to_vec(),
        None => raw,
    };
    let looks_plain = raw
        .iter()
        .copied()
        .find(|byte| !byte.is_ascii_whitespace())
        .is_some_and(|byte| byte == b'<');
    let declared_deflate = content_encoding.eq_ignore_ascii_case("deflate");
    if looks_plain && !declared_deflate {
        return Ok(raw);
    }
    let inflated = {
        let mut out = Vec::new();
        let mut limited =
            flate2::read::DeflateDecoder::new(raw.as_slice()).take(MAX_DANMAKU_BYTES as u64 + 1);
        limited.read_to_end(&mut out).map(|_| out)
    };
    match inflated {
        Ok(out) if out.len() <= MAX_DANMAKU_BYTES => Ok(out),
        Ok(_) => Err("弹幕解压后过大".to_string()),
        Err(_) if looks_plain => Ok(raw),
        Err(e) => Err(format!("弹幕解压失败: {e}")),
    }
}

/// Read a response body up to `max` bytes: a chunked response without a
/// Content-Length must not be buffered unbounded.
async fn read_body_limited(
    mut resp: reqwest::Response,
    max: u64,
    what: &str,
) -> Result<Vec<u8>, String> {
    let mut out: Vec<u8> = Vec::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| format!("{what}读取失败: {e}"))?
    {
        if out.len() as u64 + chunk.len() as u64 > max {
            return Err(format!("{what}过大"));
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

struct CoverOutcome {
    artifact: PackageArtifact,
    /// The written cover's file name (the NFO's `<thumb>` points at it).
    file: Option<String>,
}

async fn build_cover(
    client: &reqwest::Client,
    req: &PackageRequest,
    view: Option<&ViewInfo>,
) -> CoverOutcome {
    let kind = PackageArtifactKind::Cover;
    let url = view
        .and_then(|info| info.pic.clone())
        .or_else(|| req.thumbnail_url.clone());
    let Some(url) = url else {
        return CoverOutcome {
            artifact: skipped(kind, "没有封面地址"),
            file: None,
        };
    };
    let resp = match client
        .get(&url)
        .header("User-Agent", crate::bilibili_view::USER_AGENT)
        .header("Referer", REFERER)
        .send()
        .await
    {
        Ok(resp) => resp,
        Err(e) => {
            return CoverOutcome {
                artifact: failed(kind, format!("封面请求失败: {e}")),
                file: None,
            };
        }
    };
    if !resp.status().is_success() {
        return CoverOutcome {
            artifact: failed(kind, format!("封面请求失败: HTTP {}", resp.status())),
            file: None,
        };
    }
    if resp
        .content_length()
        .is_some_and(|len| len > MAX_COVER_BYTES)
    {
        return CoverOutcome {
            artifact: failed(kind, "封面文件过大"),
            file: None,
        };
    }
    let content_type = resp
        .headers()
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .to_string();
    let bytes = match read_body_limited(resp, MAX_COVER_BYTES, "封面").await {
        Ok(bytes) => bytes,
        Err(e) => {
            return CoverOutcome {
                artifact: failed(kind, e),
                file: None,
            };
        }
    };
    let name = format!(
        "{}-poster.{}",
        req.stem,
        image_extension(&content_type, &bytes)
    );
    let artifact = write_single(kind, &req.dir, &name, &bytes);
    let file = (artifact.status == PackageArtifactStatus::Done).then_some(name);
    CoverOutcome { artifact, file }
}

/// Image extension from the Content-Type, else the magic bytes; unknown
/// lands on `jpg` (Bilibili covers are jpg/png/webp).
fn image_extension(content_type: &str, bytes: &[u8]) -> &'static str {
    let ct = content_type.to_ascii_lowercase();
    if ct.contains("png") {
        return "png";
    }
    if ct.contains("webp") {
        return "webp";
    }
    if bytes.starts_with(&[0x89, b'P', b'N', b'G']) {
        return "png";
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return "webp";
    }
    "jpg"
}

fn build_nfo(
    req: &PackageRequest,
    view: Option<&ViewInfo>,
    thumb: Option<&str>,
) -> PackageArtifact {
    let kind = PackageArtifactKind::Nfo;
    let name = format!("{}.nfo", req.stem);
    let nfo = render_nfo(req, view, thumb);
    write_single(kind, &req.dir, &name, nfo.as_bytes())
}

fn push_nfo_field(out: &mut String, tag: &str, value: &str) {
    let value = value.trim();
    if !value.is_empty() {
        let _ = writeln!(out, "  <{tag}>{}</{tag}>", xml_escape(value));
    }
}

/// Jellyfin local NFO: one `<movie>` root per video (multi-P pages are not
/// seasons/episodes), the uploader as the studio, the bvid as the uniqueid.
fn render_nfo(req: &PackageRequest, view: Option<&ViewInfo>, thumb: Option<&str>) -> String {
    let mut out =
        String::from("<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<movie>\n");
    push_nfo_field(&mut out, "title", &req.title);
    if let Some(view) = view {
        push_nfo_field(&mut out, "plot", &view.desc);
        if let Some(pubdate) = view.pubdate.filter(|d| *d > 0)
            && let Some(date) = chrono::DateTime::from_timestamp(pubdate, 0)
        {
            let local = date.with_timezone(&chrono::Local);
            push_nfo_field(&mut out, "premiered", &local.format("%Y-%m-%d").to_string());
            push_nfo_field(&mut out, "year", &local.format("%Y").to_string());
        }
    }
    if let Some(secs) = req.duration_secs.filter(|s| *s > 0) {
        push_nfo_field(&mut out, "runtime", &secs.div_ceil(60).to_string());
    }
    if !req.bvid.is_empty() {
        let _ = writeln!(
            out,
            "  <uniqueid type=\"bilibili\" default=\"true\">{}</uniqueid>",
            xml_escape(&req.bvid)
        );
    }
    push_nfo_field(&mut out, "website", &req.webpage_url);
    let uploader = view
        .map(|info| info.owner_name.as_str())
        .filter(|name| !name.is_empty())
        .unwrap_or(req.uploader.as_str());
    push_nfo_field(&mut out, "studio", uploader);
    if let Some(view) = view {
        push_nfo_field(&mut out, "tag", &view.tname);
    }
    if let Some(thumb) = thumb {
        push_nfo_field(&mut out, "thumb", thumb);
    }
    out.push_str("</movie>\n");
    out
}

/// XML text escaping plus the code points XML 1.0 forbids (C0 controls,
/// U+FFFE, U+FFFF).
fn xml_escape(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c if !is_xml10_char(c) => out.push(' '),
            c => out.push(c),
        }
    }
    out
}

/// The XML 1.0 `Char` production: `#x9 | #xA | #xD | [#x20-#xD7FF] |
/// [#xE000-#xFFFD] | [#x10000-#x10FFFF]`.
fn is_xml10_char(ch: char) -> bool {
    matches!(
        ch as u32,
        0x9 | 0xA | 0xD | 0x20..=0xD7FF | 0xE000..=0xFFFD | 0x10000..=0x10FFFF
    )
}

/// Write `bytes` to `dir/name` only when nothing is there yet: `Ok(true)` =
/// written, `Ok(false)` = a file already occupies the name (kept as is).
fn write_new_file(dir: &Path, name: &str, bytes: &[u8]) -> Result<bool, String> {
    let path = dir.join(name);
    let mut file = match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
    {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            if path.is_file() {
                return Ok(false);
            }
            return Err(format!("目标已存在且不是普通文件: {name}"));
        }
        Err(e) => return Err(format!("创建文件失败: {e}")),
    };
    if let Err(e) = file.write_all(bytes) {
        drop(file);
        let _ = std::fs::remove_file(&path);
        return Err(format!("写入文件失败: {e}"));
    }
    Ok(true)
}

/// Write one artifact file and grade the result; an existing file is kept
/// (never overwritten) and still counts as present.
fn write_single(
    kind: PackageArtifactKind,
    dir: &Path,
    name: &str,
    bytes: &[u8],
) -> PackageArtifact {
    match write_new_file(dir, name, bytes) {
        Ok(true) => done(kind, vec![name.to_string()]),
        Ok(false) => PackageArtifact {
            kind,
            status: PackageArtifactStatus::Done,
            files: vec![name.to_string()],
            message: Some("已存在，未覆盖".into()),
        },
        Err(err) => failed(kind, err),
    }
}

fn done(kind: PackageArtifactKind, files: Vec<String>) -> PackageArtifact {
    PackageArtifact {
        kind,
        status: PackageArtifactStatus::Done,
        files,
        message: None,
    }
}

fn skipped(kind: PackageArtifactKind, message: impl Into<String>) -> PackageArtifact {
    PackageArtifact {
        kind,
        status: PackageArtifactStatus::Skipped,
        files: Vec::new(),
        message: Some(message.into()),
    }
}

fn failed(kind: PackageArtifactKind, message: impl Into<String>) -> PackageArtifact {
    PackageArtifact {
        kind,
        status: PackageArtifactStatus::Failed,
        files: Vec::new(),
        message: Some(message.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};

    #[test]
    fn subtitle_json_converts_to_srt() {
        let body = serde_json::json!({"body": [
            {"from": 1.2, "to": 3.45, "content": " 你好 "},
            {"from": 4.0, "to": 5.0, "content": "   "},
            {"from": 6.0, "to": 7.5, "content": "line"}
        ]});
        let srt = subtitle_json_to_srt(&body).unwrap();
        assert_eq!(
            srt,
            "1\n00:00:01,200 --> 00:00:03,450\n你好\n\n2\n00:00:06,000 --> 00:00:07,500\nline\n\n"
        );
        assert!(subtitle_json_to_srt(&serde_json::json!({"body": []})).is_err());
        // A blank line inside the text must not inject a second SRT cue.
        let injected = serde_json::json!({"body": [{
            "from": 0.0, "to": 1.0,
            "content": "a\n\n99\n00:00:00,000 --> 00:00:01,000\nb"
        }]});
        let srt = subtitle_json_to_srt(&injected).unwrap();
        assert_eq!(
            srt,
            "1\n00:00:00,000 --> 00:00:01,000\na\n99\n00:00:00,000 --> 00:00:01,000\nb\n\n"
        );
        assert_eq!(srt.matches("\n\n").count(), 1);
    }

    #[test]
    fn srt_time_formats_milliseconds() {
        assert_eq!(srt_time(0.0), "00:00:00,000");
        assert_eq!(srt_time(3661.5), "01:01:01,500");
        assert_eq!(srt_time(-2.0), "00:00:00,000");
    }

    #[test]
    fn danmaku_bodies_decode_from_raw_deflate_or_plain_xml() {
        let xml = b"<?xml version=\"1.0\"?><i><d p=\"1,1,25,1,0,0,0,0\">a</d></i>";
        // What the endpoint sends: Content-Encoding: deflate, raw deflate body.
        let mut encoder =
            flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(xml).unwrap();
        let deflated = encoder.finish().unwrap();
        assert_eq!(
            decode_danmaku_body("deflate", deflated.clone()).unwrap(),
            xml
        );
        // Already-plain bodies pass through.
        assert_eq!(decode_danmaku_body("", xml.to_vec()).unwrap(), xml);
        // A deflate body without the header is still inflated.
        assert_eq!(decode_danmaku_body("", deflated).unwrap(), xml);
        assert!(decode_danmaku_body("deflate", b"not deflate".to_vec()).is_err());
        // A UTF-8 BOM does not hide a plain body.
        let mut bommed = vec![0xEF, 0xBB, 0xBF];
        bommed.extend_from_slice(xml);
        assert_eq!(decode_danmaku_body("", bommed).unwrap(), xml);
    }

    #[test]
    fn xml_escape_handles_markup_and_controls() {
        assert_eq!(xml_escape("a < b & \"c\""), "a &lt; b &amp; &quot;c&quot;");
        assert_eq!(xml_escape("a\u{1}b"), "a b");
        assert_eq!(xml_escape("a\u{FFFE}b\u{FFFF}c"), "a b c");
    }

    #[test]
    fn language_tags_and_duplicate_names() {
        assert_eq!(sanitize_lan("zh-Hans"), "zh-Hans");
        assert_eq!(sanitize_lan("ai-zh"), "ai-zh");
        assert_eq!(sanitize_lan("../x"), "x");
        assert_eq!(sanitize_lan(""), "und");
        let mut used = HashSet::new();
        assert_eq!(unique_name(&mut used, "a.zh.srt"), "a.zh.srt");
        assert_eq!(unique_name(&mut used, "a.zh.srt"), "a.zh-2.srt");
        assert_eq!(unique_name(&mut used, "a.zh.srt"), "a.zh-3.srt");
    }

    #[test]
    fn existing_artifact_files_are_not_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.nfo"), "user data").unwrap();
        assert!(!write_new_file(dir.path(), "a.nfo", b"new").unwrap());
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.nfo")).unwrap(),
            "user data"
        );
        assert!(write_new_file(dir.path(), "b.nfo", b"new").unwrap());
        assert_eq!(
            std::fs::read_to_string(dir.path().join("b.nfo")).unwrap(),
            "new"
        );
        // A directory squatting on the artifact name is not an existing file.
        std::fs::create_dir(dir.path().join("c.nfo")).unwrap();
        assert!(write_new_file(dir.path(), "c.nfo", b"x").is_err());
    }

    #[test]
    fn nfo_renders_fields_and_escapes_xml() {
        let req = test_request(None);
        let view = ViewInfo {
            cid: Some(4242),
            desc: "a < b & c".into(),
            pubdate: None,
            tname: "知识".into(),
            owner_name: "view 里的 UP 主".into(),
            pic: None,
        };
        let nfo = render_nfo(&req, Some(&view), Some("x-poster.jpg"));
        assert!(nfo.starts_with("<?xml version=\"1.0\""));
        assert!(nfo.contains("<title>示例 &amp; 标题</title>"), "{nfo}");
        assert!(nfo.contains("<plot>a &lt; b &amp; c</plot>"), "{nfo}");
        assert!(nfo.contains("<runtime>5</runtime>"), "{nfo}");
        assert!(
            nfo.contains("<uniqueid type=\"bilibili\" default=\"true\">BV1xx411c7mD</uniqueid>"),
            "{nfo}"
        );
        assert!(nfo.contains("<studio>view 里的 UP 主</studio>"), "{nfo}");
        assert!(nfo.contains("<tag>知识</tag>"), "{nfo}");
        assert!(nfo.contains("<thumb>x-poster.jpg</thumb>"), "{nfo}");
        assert!(nfo.ends_with("</movie>\n"));
    }

    struct Seen {
        url: String,
        cookie: Option<String>,
    }

    struct PackageTestServer {
        base: String,
        seen: Arc<Mutex<Vec<Seen>>>,
        stop: Arc<AtomicBool>,
        handle: Option<std::thread::JoinHandle<()>>,
    }

    impl PackageTestServer {
        /// Routes match by URL prefix; `{base}` inside a body is replaced by
        /// the server's own origin so scripted URLs can point back at it.
        fn start(routes: Vec<(&'static str, &'static str, String)>) -> Self {
            let server = tiny_http::Server::http("127.0.0.1:0").expect("bind test server");
            let addr = server.server_addr().to_ip().expect("ip addr");
            let base = format!("http://{addr}");
            let base_in = base.clone();
            let seen = Arc::new(Mutex::new(Vec::new()));
            let seen_in = Arc::clone(&seen);
            let stop = Arc::new(AtomicBool::new(false));
            let stop_in = Arc::clone(&stop);
            let handle = std::thread::spawn(move || {
                while !stop_in.load(Ordering::Acquire) {
                    let request = match server.recv_timeout(Duration::from_millis(50)) {
                        Ok(Some(request)) => request,
                        Ok(None) => continue,
                        Err(_) => break,
                    };
                    let url = request.url().to_string();
                    let cookie = request
                        .headers()
                        .iter()
                        .find(|header| header.field.equiv("Cookie"))
                        .map(|header| header.value.as_str().to_string());
                    seen_in.lock().unwrap().push(Seen {
                        url: url.clone(),
                        cookie,
                    });
                    let matched = routes.iter().find(|(prefix, _, _)| url.starts_with(prefix));
                    let (status, content_type, body) = match matched {
                        Some((_, content_type, body)) => {
                            (200, *content_type, body.replace("{base}", &base_in))
                        }
                        None => (404, "application/json", "{\"code\":-404}".to_string()),
                    };
                    let mut response =
                        tiny_http::Response::from_string(body).with_status_code(status);
                    if let Ok(header) = tiny_http::Header::from_bytes("Content-Type", content_type)
                    {
                        response.add_header(header);
                    }
                    let _ = request.respond(response);
                }
            });
            Self {
                base,
                seen,
                stop,
                handle: Some(handle),
            }
        }

        fn requests(&self) -> Vec<Seen> {
            self.seen
                .lock()
                .unwrap()
                .iter()
                .map(|s| Seen {
                    url: s.url.clone(),
                    cookie: s.cookie.clone(),
                })
                .collect()
        }
    }

    impl Drop for PackageTestServer {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Release);
            if let Some(handle) = self.handle.take() {
                let _ = handle.join();
            }
        }
    }

    fn test_request(cookie: Option<&str>) -> PackageRequest {
        PackageRequest {
            api_base: "http://127.0.0.1:1".into(),
            dir: PathBuf::new(),
            stem: "示例视频".into(),
            bvid: "BV1xx411c7mD".into(),
            page_index: 1,
            title: "示例 & 标题".into(),
            uploader: "UP主".into(),
            duration_secs: Some(300),
            webpage_url: "https://www.bilibili.com/video/BV1xx411c7mD".into(),
            thumbnail_url: None,
            cookie_header: cookie.map(str::to_string),
        }
    }

    fn view_body() -> String {
        serde_json::json!({
            "code": 0,
            "data": {
                "pages": [{"cid": 4242}],
                "desc": "这是简介",
                "pubdate": 1700000000,
                "tname": "知识",
                "owner": {"name": "view 里的 UP 主"}
            }
        })
        .to_string()
    }

    fn danmaku_xml() -> String {
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?><i><d p=\"1.0,1,25,16777215,0,0,0,0\">hi</d></i>"
            .to_string()
    }

    fn routes_with_subtitles() -> Vec<(&'static str, &'static str, String)> {
        vec![
            ("/x/web-interface/view", "application/json", view_body()),
            (
                "/x/player/v2",
                "application/json",
                serde_json::json!({
                    "code": 0,
                    "data": {"subtitle": {"subtitles": [
                        {"lan": "zh-Hans", "subtitle_url": "{base}/sub.json"}
                    ]}}
                })
                .to_string(),
            ),
            (
                "/sub.json",
                "application/json",
                serde_json::json!({"body": [{"from": 1.0, "to": 2.0, "content": "你好"}]})
                    .to_string(),
            ),
            ("/x/v1/dm/list.so", "text/xml", danmaku_xml()),
            ("/cover.jpg", "image/jpeg", "not-a-real-jpeg".to_string()),
        ]
    }

    fn request_for(server: &PackageTestServer, dir: &Path, cookie: Option<&str>) -> PackageRequest {
        let mut req = test_request(cookie);
        req.api_base = server.base.clone();
        req.dir = dir.to_path_buf();
        req.thumbnail_url = Some(format!("{}/cover.jpg", server.base));
        req
    }

    #[tokio::test]
    async fn generate_writes_all_artifacts_and_scopes_the_cookie() {
        let dir = tempfile::tempdir().unwrap();
        let server = PackageTestServer::start(routes_with_subtitles());
        let req = request_for(&server, dir.path(), Some("SESSDATA=abc"));
        let client = crate::test_http_client();

        let package = generate(&client, &req).await;
        assert_eq!(package.artifacts.len(), 4, "{package:?}");
        let subtitle = &package.artifacts[0];
        assert_eq!(subtitle.kind, PackageArtifactKind::Subtitle);
        assert_eq!(subtitle.status, PackageArtifactStatus::Done, "{subtitle:?}");
        assert_eq!(subtitle.files, vec!["示例视频.zh-Hans.srt".to_string()]);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("示例视频.zh-Hans.srt")).unwrap(),
            "1\n00:00:01,000 --> 00:00:02,000\n你好\n\n"
        );
        let danmaku = &package.artifacts[1];
        assert_eq!(danmaku.status, PackageArtifactStatus::Done, "{danmaku:?}");
        assert_eq!(danmaku.files, vec!["示例视频.danmaku.ass".to_string()]);
        let ass = std::fs::read_to_string(dir.path().join("示例视频.danmaku.ass")).unwrap();
        assert!(ass.contains("Dialogue:"), "{ass}");
        let cover = &package.artifacts[2];
        assert_eq!(cover.status, PackageArtifactStatus::Done, "{cover:?}");
        assert_eq!(cover.files, vec!["示例视频-poster.jpg".to_string()]);
        let nfo = &package.artifacts[3];
        assert_eq!(nfo.status, PackageArtifactStatus::Done, "{nfo:?}");
        let nfo_text = std::fs::read_to_string(dir.path().join("示例视频.nfo")).unwrap();
        assert!(nfo_text.contains("<plot>这是简介</plot>"), "{nfo_text}");
        assert!(nfo_text.contains("<studio>view 里的 UP 主</studio>"));
        assert!(nfo_text.contains("<thumb>示例视频-poster.jpg</thumb>"));

        let seen = server.requests();
        let asset: Vec<&Seen> = seen
            .iter()
            .filter(|s| {
                s.url.starts_with("/sub.json")
                    || s.url.starts_with("/cover.jpg")
                    || s.url.starts_with("/x/v1/dm/list.so")
            })
            .collect();
        assert_eq!(
            asset.len(),
            3,
            "{:?}",
            seen.iter().map(|s| &s.url).collect::<Vec<_>>()
        );
        assert!(
            asset.iter().all(|s| s.cookie.is_none()),
            "asset requests must not carry the login cookie"
        );
        let player = seen
            .iter()
            .find(|s| s.url.starts_with("/x/player/v2"))
            .expect("player/v2 called");
        assert_eq!(player.cookie.as_deref(), Some("SESSDATA=abc"));
        let view = seen
            .iter()
            .find(|s| s.url.starts_with("/x/web-interface/view"))
            .expect("view called");
        assert_eq!(view.cookie.as_deref(), Some("SESSDATA=abc"));
    }

    #[tokio::test]
    async fn generate_skips_subtitles_when_logged_out() {
        let dir = tempfile::tempdir().unwrap();
        let server = PackageTestServer::start(routes_with_subtitles());
        let req = request_for(&server, dir.path(), None);
        let client = crate::test_http_client();

        let package = generate(&client, &req).await;
        let subtitle = &package.artifacts[0];
        assert_eq!(subtitle.status, PackageArtifactStatus::Skipped);
        assert_eq!(subtitle.message.as_deref(), Some("未登录，未下载字幕"));
        assert_eq!(package.artifacts[1].status, PackageArtifactStatus::Done);
        assert_eq!(package.artifacts[2].status, PackageArtifactStatus::Done);
        assert_eq!(package.artifacts[3].status, PackageArtifactStatus::Done);

        let seen = server.requests();
        assert!(
            seen.iter().all(|s| !s.url.starts_with("/x/player/v2")),
            "logged-out generation must not call player/v2"
        );
        assert!(seen.iter().all(|s| s.cookie.is_none()));
    }

    #[tokio::test(start_paused = true)]
    async fn subtitle_errors_retry_three_times_then_fail() {
        let dir = tempfile::tempdir().unwrap();
        let server = PackageTestServer::start(vec![
            ("/x/web-interface/view", "application/json", view_body()),
            (
                "/x/player/v2",
                "application/json",
                "{\"code\":-500,\"message\":\"busy\"}".to_string(),
            ),
        ]);
        let req = request_for(&server, dir.path(), Some("SESSDATA=abc"));
        let client = crate::test_http_client();

        let package = generate(&client, &req).await;
        let subtitle = &package.artifacts[0];
        assert_eq!(
            subtitle.status,
            PackageArtifactStatus::Failed,
            "{subtitle:?}"
        );
        let message = subtitle.message.as_deref().unwrap_or("");
        assert!(message.contains("player/v2 返回 code -500"), "{message}");
        let attempts = server
            .requests()
            .iter()
            .filter(|s| s.url.starts_with("/x/player/v2"))
            .count();
        assert_eq!(attempts, 3);
    }
}
