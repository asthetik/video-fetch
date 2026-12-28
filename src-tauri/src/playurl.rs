use crate::error::{AppError, AppResult};
use crate::models::FormatOption;
use crate::wbi::{self, WbiKeys};
use serde_json::Value;
use std::collections::{HashMap, HashSet};

pub const PLAYURL_URL: &str = "https://api.bilibili.com/x/player/wbi/playurl";

// 4048 = DASH | HDR | 4K | Dolby audio | Dolby Vision | 8K | AV1, i.e. every
// available DASH stream so the quality list matches yt-dlp instead of missing
// AV1 variants when fnval=16 is used.
const FNV_ALL_DASH: &str = "4048";

const BASE64_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// xorshift64* stream for the fingerprint fields, seeded from the clock, the
/// pid and a per-process counter so concurrent requests get distinct values.
/// The output only has to mimic the web client's jitter, not be unpredictable.
struct Rng(u64);

impl Rng {
    fn from_clock() -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0);
        let seed = nanos
            ^ ((u64::from(std::process::id())) << 32)
            ^ SEQ
                .fetch_add(1, Ordering::Relaxed)
                .wrapping_mul(0x9E37_79B9_7F4A_7C15);
        Self(if seed == 0 {
            0x9E37_79B9_7F4A_7C15
        } else {
            seed
        })
    }

    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    /// Uniform-enough value in `0..upper`.
    fn below(&mut self, upper: u64) -> u64 {
        self.next() % upper
    }
}

fn base64_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = (u32::from(chunk[0]) << 16)
            | (u32::from(chunk.get(1).copied().unwrap_or(0)) << 8)
            | u32::from(chunk.get(2).copied().unwrap_or(0));
        out.push(char::from(BASE64_ALPHABET[((n >> 18) & 0x3f) as usize]));
        out.push(char::from(BASE64_ALPHABET[((n >> 12) & 0x3f) as usize]));
        out.push(if chunk.len() > 1 {
            char::from(BASE64_ALPHABET[((n >> 6) & 0x3f) as usize])
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            char::from(BASE64_ALPHABET[(n & 0x3f) as usize])
        } else {
            '='
        });
    }
    out
}

fn random_printable(rng: &mut Rng, len: u64) -> String {
    (0..len)
        .map(|_| char::from(0x20 + rng.below(0x7f - 0x20) as u8))
        .collect()
}

/// Browser-fingerprint query params the Bilibili web client sends with playurl.
/// A guest response carries 1080p streams only when all four `dm_*` fields and
/// `try_look=1` are present; missing any one of them caps the response at
/// 480p. Values mirror yt-dlp's `_dm_params` and are randomized per request.
fn dm_fingerprint_params() -> Vec<(String, String)> {
    dm_fingerprint_params_with(&mut Rng::from_clock())
}

/// Deterministic core of `dm_fingerprint_params`; tests pin it with a fixed
/// seed.
fn dm_fingerprint_params_with(rng: &mut Rng) -> Vec<(String, String)> {
    // Screen sizes and weights copied from the web fingerprint script.
    const DIMENSIONS: [(u64, u64, u64); 7] = [
        (1920, 1080, 18),
        (1366, 768, 18),
        (1536, 864, 17),
        (1280, 720, 8),
        (2560, 1440, 7),
        (1440, 900, 5),
        (1600, 900, 5),
    ];
    let total_weight: u64 = DIMENSIONS.iter().map(|(_, _, weight)| weight).sum();
    let mut pick = rng.below(total_weight);
    let mut screen = (1920, 1080);
    for (width, height, weight) in DIMENSIONS {
        if pick < weight {
            screen = (width, height);
            break;
        }
        pick -= weight;
    }
    let wh_rnd = rng.below(114);
    let scroll_top = rng.below(101);
    let of_rnd = rng.below(514);
    let img_len = 16 + rng.below(49);
    let img = base64_encode(random_printable(rng, img_len).as_bytes());
    let cover_len = 32 + rng.below(97);
    let cover = base64_encode(random_printable(rng, cover_len).as_bytes());
    vec![
        ("dm_img_list".into(), "[]".into()),
        ("dm_img_str".into(), img[..img.len() - 2].to_string()),
        (
            "dm_cover_img_str".into(),
            cover[..cover.len() - 2].to_string(),
        ),
        (
            "dm_img_inter".into(),
            format!(
                r#"{{"ds":[],"wh":[{},{},{}],"of":[{},{},{}]}}"#,
                2 * screen.0 + 2 * screen.1 + 3 * wh_rnd,
                4 * screen.0 - screen.1 + wh_rnd,
                wh_rnd,
                3 * scroll_top + of_rnd,
                4 * scroll_top + 2 * of_rnd,
                of_rnd
            ),
        ),
    ]
}

#[derive(Debug, Clone)]
struct DashVariant {
    height: u32,
    codec: String,
    codec_prefix: String,
    fps: u32,
    tbr_kbps: u32,
    qn: i64,
}

/// support_formats carries qn -> display text only; heights live in dash.video.
fn labels_by_qn(data: &Value) -> HashMap<i64, String> {
    let mut label_by_qn: HashMap<i64, String> = HashMap::new();
    if let Some(formats) = data.get("support_formats").and_then(Value::as_array) {
        for f in formats {
            let Some(qn) = f.get("quality").and_then(Value::as_i64) else {
                continue;
            };
            if let Some(desc) = f
                .get("new_description")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                label_by_qn.insert(qn, desc.to_string());
            }
        }
    }
    label_by_qn
}

fn collect_variants(data: &Value) -> AppResult<Vec<DashVariant>> {
    // Build one option per DASH video variant, straight from the response data.
    let mut variants: Vec<DashVariant> = Vec::new();
    let mut seen: HashSet<(u32, String, u32)> = HashSet::new();
    if let Some(dash) = data
        .get("dash")
        .and_then(|d| d.get("video"))
        .and_then(Value::as_array)
    {
        for entry in dash {
            let Some(height) = entry
                .get("height")
                .and_then(Value::as_u64)
                .map(|h| h as u32)
                .filter(|h| *h > 0)
            else {
                continue;
            };
            let codec = entry
                .get("codecs")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let codec_prefix = codec.split('.').next().unwrap_or("").to_string();
            // An empty prefix would make `vcodec^=` match every codec; skip such
            // entries instead of letting them collide with real variants.
            if codec_prefix.is_empty() {
                continue;
            }
            let fps = entry
                .get("frameRate")
                .and_then(Value::as_str)
                .and_then(|s| s.parse::<f32>().ok())
                .map(|f| f.round() as u32)
                .filter(|f| *f > 0)
                .unwrap_or(0);
            let tbr_kbps = entry
                .get("bandwidth")
                .and_then(Value::as_u64)
                .map(|b| (b / 1000) as u32)
                .unwrap_or(0);
            if tbr_kbps == 0 {
                continue;
            }
            if !seen.insert((height, codec_prefix.clone(), tbr_kbps)) {
                continue;
            }
            variants.push(DashVariant {
                height,
                codec,
                codec_prefix,
                fps,
                tbr_kbps,
                qn: entry.get("id").and_then(Value::as_i64).unwrap_or(-1),
            });
        }
    }

    // No DASH means a legacy FLV-only video: report failure so the caller falls
    // back to yt-dlp, which already handles those responses.
    if variants.is_empty() {
        return Err(AppError::Message(
            "playurl response has no DASH video streams".into(),
        ));
    }
    Ok(variants)
}

fn data_of(v: &Value) -> AppResult<&Value> {
    let code = v.get("code").and_then(Value::as_i64).unwrap_or(-1);
    if code == -101 {
        // The backend rejected the request's session: the same AuthExpired
        // error the API client paths raise, so the resolve path can mark the
        // stored session possibly expired instead of only falling back.
        return Err(crate::bilibili_favorites::login_required_error());
    }
    if code != 0 {
        let msg = v
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("unknown");
        return Err(AppError::Message(format!("playurl code != 0: {msg}")));
    }
    v.get("data")
        .ok_or_else(|| AppError::Message("playurl response missing data".into()))
}

pub fn parse_playurl_formats(v: &Value) -> AppResult<Vec<FormatOption>> {
    let data = data_of(v)?;
    let label_by_qn = labels_by_qn(data);
    let mut variants = collect_variants(data)?;

    // Within one (height, codec) group, split adjacent bitrates at their midpoint
    // so each option's selector matches exactly one variant. The bands assume
    // yt-dlp reports the same tbr (bandwidth/1000) as playurl; if Bilibili
    // re-encodes after these selectors are cached (TTL 7 days), a band may match
    // a different variant or nothing, in which case the `/best` fallback kicks in.
    variants.sort_by_key(|b| std::cmp::Reverse(b.tbr_kbps));
    let mut groups: HashMap<(u32, String), Vec<u32>> = HashMap::new();
    for var in &variants {
        groups
            .entry((var.height, var.codec_prefix.clone()))
            .or_default()
            .push(var.tbr_kbps);
    }

    let mut kept: Vec<FormatOption> = Vec::new();
    for var in &variants {
        let group = &groups[&(var.height, var.codec_prefix.clone())];
        let idx = group.iter().position(|&t| t == var.tbr_kbps).unwrap_or(0);
        let lower = (idx + 1 < group.len()).then(|| (group[idx] + group[idx + 1]) / 2);
        let upper = (idx > 0).then(|| (group[idx - 1] + group[idx]) / 2);
        let desc = label_by_qn.get(&var.qn).cloned().unwrap_or_else(|| {
            crate::ytdlp::resolution_label(Some(var.height), (var.fps > 0).then_some(var.fps))
        });
        let mut selector = format!(
            "bestvideo[height={}][vcodec^={}]",
            var.height, var.codec_prefix
        );
        if let Some(lo) = lower {
            selector.push_str(&format!("[tbr>{lo}]"));
        }
        if let Some(hi) = upper {
            selector.push_str(&format!("[tbr<{hi}]"));
        }
        selector.push_str("+bestaudio/best");
        kept.push(FormatOption {
            format_id: selector,
            label: format!("{desc} · {} · {}kbps", var.codec, var.tbr_kbps),
            height: Some(var.height),
            fps: (var.fps > 0).then_some(var.fps),
            tbr: Some(var.tbr_kbps as f64),
            hires: false,
        });
    }
    kept.sort_by(|a, b| {
        b.height.cmp(&a.height).then(
            b.tbr
                .partial_cmp(&a.tbr)
                .unwrap_or(std::cmp::Ordering::Equal),
        )
    });
    Ok(kept)
}

/// Multi-P: one option per (height, codec) instead of per bitrate variant, since
/// per-page bitrates differ and every page may not carry the same variants. The
/// selector falls back to the same height in any codec, then to `best`.
pub fn parse_multi_page_playurl_formats(v: &Value) -> AppResult<Vec<FormatOption>> {
    let data = data_of(v)?;
    let variants = collect_variants(data)?;

    let mut best: HashMap<(u32, String), (u32, u32, String)> = HashMap::new();
    for var in variants {
        let entry = best
            .entry((var.height, var.codec_prefix.clone()))
            .or_insert_with(|| (var.fps, var.tbr_kbps, var.codec.clone()));
        if var.tbr_kbps > entry.1 {
            *entry = (var.fps.max(entry.0), var.tbr_kbps, var.codec.clone());
        } else {
            entry.0 = entry.0.max(var.fps);
        }
    }

    let mut out: Vec<FormatOption> = best
        .into_iter()
        .map(|((height, prefix), (fps, tbr, codec))| FormatOption {
            format_id: format!(
                "bestvideo[height={height}][vcodec^={prefix}]+bestaudio/bestvideo[height={height}]+bestaudio/best"
            ),
            label: format!(
                "{} · {codec}",
                crate::ytdlp::resolution_label(Some(height), (fps > 0).then_some(fps))
            ),
            height: Some(height),
            fps: (fps > 0).then_some(fps),
            tbr: Some(tbr as f64),
            hires: false,
        })
        .collect();
    out.sort_by(|a, b| {
        b.height.cmp(&a.height).then(
            b.tbr
                .partial_cmp(&a.tbr)
                .unwrap_or(std::cmp::Ordering::Equal),
        )
    });
    Ok(out)
}

/// Audio tiers from playurl `dash.audio`, plus Hi-Res in `dash.flac` and Dolby
/// in `dash.dolby`. Highest bitrate first. Lower tiers use `bestaudio[abr<=N]`;
/// the top tier is uncapped `bestaudio`.
pub fn parse_audio_formats(v: &Value) -> AppResult<Vec<FormatOption>> {
    let data = data_of(v)?;
    let mut formats: Vec<FormatOption> = Vec::new();
    let mut seen: HashSet<(String, i64)> = HashSet::new();
    for_each_dash_audio(data, |entry| {
        let abr = entry
            .get("bandwidth")
            .and_then(Value::as_u64)
            .map(|b| (b / 1000) as f64);
        let codecs = entry.get("codecs").and_then(Value::as_str).unwrap_or("");
        if codecs.is_empty() {
            return;
        }
        // Entries without a usable bitrate can't form a tier cap and would
        // render as "0kbps"; skip them instead of falling through to the top.
        let Some(abr) = abr else {
            return;
        };
        let key = (codecs.to_string(), abr.round() as i64);
        if !seen.insert(key) {
            return;
        }
        formats.push(FormatOption {
            format_id: String::new(),
            label: crate::ytdlp::audio_stream_label(codecs, Some(abr)),
            height: None,
            fps: None,
            tbr: Some(abr),
            hires: codecs.to_ascii_lowercase().starts_with("flac"),
        });
    });
    formats.sort_by(|a, b| {
        b.tbr
            .partial_cmp(&a.tbr)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    for f in formats.iter_mut() {
        f.format_id = crate::ytdlp::audio_tier_selector(f.hires, f.tbr);
    }
    Ok(formats)
}

fn for_each_dash_audio(data: &Value, mut visit: impl FnMut(&Value)) {
    let Some(dash) = data.get("dash") else {
        return;
    };
    if let Some(arr) = dash.get("audio").and_then(Value::as_array) {
        for entry in arr {
            visit(entry);
        }
    }
    for key in ["flac", "dolby"] {
        let Some(node) = dash.get(key) else {
            continue;
        };
        let audio = node.get("audio").unwrap_or(node);
        if let Some(arr) = audio.as_array() {
            for entry in arr {
                visit(entry);
            }
        } else if audio.is_object() {
            visit(audio);
        }
    }
}

/// Merge per-page (height, codec) options from multi-P sampling. Deduplicates by
/// selector and keeps the highest observed bitrate/fps for sorting. Matching
/// selectors also OR `hires` and keep the Hi-Res label once any page reports
/// lossless. Hi-Res uses `bestaudio[acodec^=flac]`; lossy tiers use
/// `bestaudio[abr<=N]`, so they do not share a selector.
pub fn merge_multi_page_options(target: &mut Vec<FormatOption>, incoming: Vec<FormatOption>) {
    for option in incoming {
        if let Some(existing) = target.iter_mut().find(|o| o.format_id == option.format_id) {
            existing.tbr = match (existing.tbr, option.tbr) {
                (Some(a), Some(b)) => Some(a.max(b)),
                (a, b) => a.or(b),
            };
            existing.fps = match (existing.fps, option.fps) {
                (Some(a), Some(b)) => Some(a.max(b)),
                (a, b) => a.or(b),
            };
            if option.hires {
                existing.hires = true;
                existing.label = option.label;
            }
        } else {
            target.push(option);
        }
    }
    target.sort_by(|a, b| {
        b.height.cmp(&a.height).then(
            b.tbr
                .partial_cmp(&a.tbr)
                .unwrap_or(std::cmp::Ordering::Equal),
        )
    });
}

pub async fn fetch_formats(
    client: &reqwest::Client,
    keys: &WbiKeys,
    bvid: &str,
    cid: &str,
    cookie_header: Option<&str>,
    multi_page: bool,
) -> AppResult<(Vec<FormatOption>, Vec<FormatOption>)> {
    fetch_formats_at(
        PLAYURL_URL,
        client,
        keys,
        bvid,
        cid,
        cookie_header,
        multi_page,
    )
    .await
}

/// Endpoint-parameterized form of `fetch_formats` so tests can target a local
/// server; the signed query bytes go out verbatim, exactly as hashed.
async fn fetch_formats_at(
    endpoint: &str,
    client: &reqwest::Client,
    keys: &WbiKeys,
    bvid: &str,
    cid: &str,
    cookie_header: Option<&str>,
    multi_page: bool,
) -> AppResult<(Vec<FormatOption>, Vec<FormatOption>)> {
    let mut params: Vec<(String, String)> = vec![
        ("bvid".into(), bvid.to_string()),
        ("cid".into(), cid.to_string()),
        ("qn".into(), "127".into()),
        ("fnval".into(), FNV_ALL_DASH.into()),
        ("fnver".into(), "0".into()),
        ("fourk".into(), "1".into()),
    ];
    params.extend(dm_fingerprint_params());
    // Guests need the fingerprint set plus `try_look=1` to get above 480p;
    // logged-in sessions get full quality without it (yt-dlp drops it for
    // logged-in sessions the same way).
    if cookie_header.is_none() {
        params.push(("try_look".into(), "1".into()));
    }
    let url = format!("{endpoint}?{}", wbi::signed_query(keys, &params));
    let mut req = client
        .get(url)
        .header("User-Agent", crate::bilibili_view::USER_AGENT)
        .header("Referer", "https://www.bilibili.com/");
    if let Some(c) = cookie_header {
        req = req.header("Cookie", c);
    }
    let body: Value = req
        .send()
        .await
        .map_err(|e| AppError::Message(format!("playurl 请求失败: {e}")))?
        .json()
        .await
        .map_err(|e| AppError::Message(format!("playurl JSON 失败: {e}")))?;
    let video = if multi_page {
        parse_multi_page_playurl_formats(&body)?
    } else {
        parse_playurl_formats(&body)?
    };
    let audio = parse_audio_formats(&body)?;
    Ok((video, audio))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bilibili_favorites::test_support::TestServer;

    #[test]
    fn maps_dash_variants_with_codec_bands() {
        let v = serde_json::json!({
            "code": 0,
            "data": {
                "accept_quality": [112, 64],
                "support_formats": [
                    {"quality": 112, "format": "hdflv2", "new_description": "1080P 高码率"},
                    {"quality": 80, "format": "hdflv2", "new_description": "1080P 高清"},
                    {"quality": 64, "format": "hdflv2", "new_description": "720P 准高清"}
                ],
                "dash": {
                    "video": [
                        {"id": 112, "width": 1920, "height": 1080, "frameRate": "24.000", "codecs": "avc1.640033", "bandwidth": 4900457},
                        {"id": 80, "width": 1920, "height": 1080, "frameRate": "24.000", "codecs": "avc1.640033", "bandwidth": 3356473},
                        {"id": 112, "width": 1920, "height": 1080, "frameRate": "24.000", "codecs": "hvc1.1.6.L150.90", "bandwidth": 2230036},
                        {"id": 64, "width": 1280, "height": 720, "frameRate": "24.000", "codecs": "avc1.640033", "bandwidth": 1604133}
                    ]
                }
            }
        });
        let formats = parse_playurl_formats(&v).unwrap();
        assert_eq!(formats.len(), 4);
        assert_eq!(formats[0].label, "1080P 高码率 · avc1.640033 · 4900kbps");
        assert!(formats[0].format_id.contains("vcodec^=avc1"));
        assert!(formats[0].format_id.contains("tbr>4128"));
        assert_eq!(formats[1].label, "1080P 高清 · avc1.640033 · 3356kbps");
        assert!(formats[1].format_id.contains("tbr<4128"));
        assert_eq!(
            formats[2].label,
            "1080P 高码率 · hvc1.1.6.L150.90 · 2230kbps"
        );
        assert!(!formats[2].format_id.contains("tbr"));
        assert_eq!(formats[3].label, "720P 准高清 · avc1.640033 · 1604kbps");
    }

    #[test]
    fn rejects_non_zero_code() {
        let v = serde_json::json!({"code": -403, "message": "风控校验失败"});
        let err = parse_playurl_formats(&v).unwrap_err();
        assert!(
            !crate::bilibili_favorites::is_login_required_error(&err),
            "only -101 speaks of the session"
        );
    }

    /// A -101 body means the backend rejected the stored session; the error
    /// must carry the AuthExpired kind the resolve path keys on.
    #[test]
    fn login_rejected_body_raises_the_auth_expired_error() {
        let v = serde_json::json!({"code": -101, "message": "账号未登录"});
        for err in [
            parse_playurl_formats(&v).unwrap_err(),
            parse_multi_page_playurl_formats(&v).unwrap_err(),
            parse_audio_formats(&v).unwrap_err(),
        ] {
            assert!(
                crate::bilibili_favorites::is_login_required_error(&err),
                "a -101 playurl body must read as login required: {err}"
            );
        }
    }

    #[test]
    fn rejects_response_without_dash_streams() {
        let v = serde_json::json!({
            "code": 0,
            "data": {
                "accept_quality": [80, 64, 32],
                "support_formats": [
                    {"quality": 80, "format": "flv", "new_description": "1080P 高清"},
                    {"quality": 64, "format": "flv720", "new_description": "720P 高清"},
                    {"quality": 32, "format": "flv480", "new_description": "480P 标清"}
                ],
                "durl": [{"order": 1, "length": 1000, "size": 1, "url": "https://example.com/1.flv"}]
            }
        });
        assert!(parse_playurl_formats(&v).is_err());
    }

    #[test]
    fn dedupes_identical_variants_and_skips_zero_bandwidth() {
        let v = serde_json::json!({
            "code": 0,
            "data": {
                "support_formats": [],
                "dash": {
                    "video": [
                        {"id": 80, "height": 1080, "frameRate": "24.000", "codecs": "avc1.640033", "bandwidth": 3000000},
                        {"id": 80, "height": 1080, "frameRate": "24.000", "codecs": "avc1.640033", "bandwidth": 3000000},
                        {"id": 64, "height": 720, "frameRate": "24.000", "codecs": "avc1.640033", "bandwidth": 0}
                    ]
                }
            }
        });
        let formats = parse_playurl_formats(&v).unwrap();
        assert_eq!(formats.len(), 1);
        assert_eq!(formats[0].height, Some(1080));
    }

    #[test]
    fn skips_variants_without_codecs() {
        let v = serde_json::json!({
            "code": 0,
            "data": {
                "support_formats": [],
                "dash": {
                    "video": [
                        {"id": 80, "height": 1080, "frameRate": "24.000", "codecs": "avc1.640033", "bandwidth": 3000000},
                        {"id": 64, "height": 720, "frameRate": "24.000", "bandwidth": 1500000}
                    ]
                }
            }
        });
        let formats = parse_playurl_formats(&v).unwrap();
        assert_eq!(formats.len(), 1);
        assert_eq!(formats[0].height, Some(1080));
    }

    #[test]
    fn multi_page_parser_groups_by_height_and_codec_with_fallback() {
        let v = serde_json::json!({
            "code": 0,
            "data": {
                "support_formats": [],
                "dash": {
                    "video": [
                        {"id": 80, "height": 1080, "frameRate": "24.000", "codecs": "avc1.640033", "bandwidth": 3000000},
                        {"id": 80, "height": 1080, "frameRate": "24.000", "codecs": "av01.0.08M.08", "bandwidth": 1200000},
                        {"id": 64, "height": 720, "frameRate": "24.000", "codecs": "avc1.640033", "bandwidth": 1500000}
                    ]
                }
            }
        });
        let formats = parse_multi_page_playurl_formats(&v).unwrap();
        assert_eq!(formats.len(), 3);
        assert_eq!(
            formats[0].format_id,
            "bestvideo[height=1080][vcodec^=avc1]+bestaudio/bestvideo[height=1080]+bestaudio/best"
        );
        assert!(formats[0].label.contains("avc1.640033"));
        assert!(formats[1].format_id.contains("vcodec^=av01"));
        assert_eq!(formats[2].height, Some(720));
    }

    #[test]
    fn parses_audio_formats_from_dash() {
        let v = serde_json::json!({
            "code": 0,
            "data": {
                "dash": {
                    "audio": [
                        {"id": 30216, "bandwidth": 64000, "codecs": "mp4a.40.2"},
                        {"id": 30280, "bandwidth": 192000, "codecs": "mp4a.40.2"},
                        {"id": 30251, "bandwidth": 1011000, "codecs": "flac"}
                    ]
                }
            }
        });
        let formats = parse_audio_formats(&v).unwrap();
        assert_eq!(formats.len(), 3);
        assert_eq!(formats[0].label, "Hi-Res 无损");
        assert_eq!(formats[1].format_id, "bestaudio[abr<=192]");
    }

    #[test]
    fn parses_hires_from_dash_flac_object() {
        let v = serde_json::json!({
            "code": 0,
            "data": {
                "dash": {
                    "audio": [
                        {"id": 30216, "bandwidth": 64000, "codecs": "mp4a.40.2"},
                        {"id": 30280, "bandwidth": 192000, "codecs": "mp4a.40.2"}
                    ],
                    "flac": {
                        "display": true,
                        "audio": {"id": 30251, "bandwidth": 1011000, "codecs": "flac"}
                    }
                }
            }
        });
        let formats = parse_audio_formats(&v).unwrap();
        assert_eq!(formats.len(), 3);
        assert_eq!(formats[0].label, "Hi-Res 无损");
        assert_eq!(formats[0].format_id, "bestaudio[acodec^=flac]");
        assert_eq!(formats[1].format_id, "bestaudio[abr<=192]");
        assert!(formats[0].hires);
        assert!(!formats[1].hires);
    }

    #[test]
    fn keeps_hires_uncapped_when_dolby_has_higher_bitrate() {
        let v = serde_json::json!({
            "code": 0,
            "data": {
                "dash": {
                    "audio": [
                        {"id": 30280, "bandwidth": 192000, "codecs": "mp4a.40.2"}
                    ],
                    "flac": {
                        "display": true,
                        "audio": {"id": 30251, "bandwidth": 1011000, "codecs": "flac"}
                    },
                    "dolby": {
                        "display": true,
                        "audio": {"id": 30250, "bandwidth": 2000000, "codecs": "ec-3"}
                    }
                }
            }
        });
        let formats = parse_audio_formats(&v).unwrap();
        let flac = formats.iter().find(|f| f.hires).unwrap();
        assert_eq!(flac.format_id, "bestaudio[acodec^=flac]");
        assert!(!flac.format_id.contains("abr<="));
    }

    #[test]
    fn skips_audio_entries_without_bandwidth() {
        let v = serde_json::json!({
            "code": 0,
            "data": {
                "dash": {
                    "audio": [
                        {"id": 30216, "bandwidth": 64000, "codecs": "mp4a.40.2"},
                        {"id": 30299, "codecs": "mp4a.40.2"}
                    ]
                }
            }
        });
        let formats = parse_audio_formats(&v).unwrap();
        assert_eq!(formats.len(), 1);
        assert_eq!(formats[0].label, "64kbps AAC");
    }

    #[test]
    fn merge_multi_page_options_dedupes_and_keeps_max_bitrate() {
        let page = |bandwidth: u32| {
            vec![FormatOption {
                format_id: "bestvideo[height=1080][vcodec^=avc1]+bestaudio/bestvideo[height=1080]+bestaudio/best".into(),
                label: "1080p · avc1.640033".into(),
                height: Some(1080),
                fps: Some(24),
                tbr: Some(bandwidth as f64),
                hires: false,
            }]
        };
        let mut observed = page(3000);
        merge_multi_page_options(&mut observed, page(4200));
        assert_eq!(observed.len(), 1);
        assert_eq!(observed[0].tbr, Some(4200.0));
    }

    fn audio_tier(hires: bool, tbr: f64) -> Vec<FormatOption> {
        vec![FormatOption {
            format_id: "bestaudio".into(),
            label: if hires {
                "Hi-Res 无损".into()
            } else {
                "192kbps AAC".into()
            },
            height: None,
            fps: None,
            tbr: Some(tbr),
            hires,
        }]
    }

    #[test]
    fn merge_multi_page_audio_ors_hires_and_keeps_hires_label() {
        let mut observed = audio_tier(false, 192.0);
        merge_multi_page_options(&mut observed, audio_tier(true, 1011.0));
        assert_eq!(observed.len(), 1);
        assert!(observed[0].hires);
        assert_eq!(observed[0].label, "Hi-Res 无损");
        assert_eq!(observed[0].tbr, Some(1011.0));

        let mut from_hires = audio_tier(true, 1011.0);
        merge_multi_page_options(&mut from_hires, audio_tier(false, 192.0));
        assert!(from_hires[0].hires);
        assert_eq!(from_hires[0].label, "Hi-Res 无损");
        assert_eq!(from_hires[0].tbr, Some(1011.0));
    }

    fn test_keys() -> WbiKeys {
        WbiKeys {
            img_key: "7cd084941338484aae1ad9425b84077c".into(),
            sub_key: "4932caff0ff746eab6f01bf08b70ac45".into(),
        }
    }

    fn playurl_dash_body() -> String {
        serde_json::json!({
            "code": 0,
            "data": {
                "support_formats": [
                    {"quality": 80, "format": "hdflv2", "new_description": "1080P 高清"},
                    {"quality": 64, "format": "hdflv2", "new_description": "720P 准高清"},
                    {"quality": 32, "format": "hdflv2", "new_description": "480P 标清"}
                ],
                "dash": {
                    "video": [
                        {"id": 80, "height": 1080, "frameRate": "30.000", "codecs": "avc1.640033", "bandwidth": 2521000},
                        {"id": 64, "height": 720, "frameRate": "30.000", "codecs": "avc1.640033", "bandwidth": 836000},
                        {"id": 32, "height": 480, "frameRate": "30.000", "codecs": "avc1.640033", "bandwidth": 394000}
                    ],
                    "audio": [{"id": 30280, "bandwidth": 192000, "codecs": "mp4a.40.2"}]
                }
            }
        })
        .to_string()
    }

    /// Decoded `name=value` pairs of a recorded request's query string.
    fn query_pairs(url: &str) -> Vec<(String, String)> {
        url.split_once('?')
            .expect("request carries a query")
            .1
            .split('&')
            .filter_map(|pair| pair.split_once('='))
            .map(|(name, value)| {
                (
                    name.to_string(),
                    percent_encoding::percent_decode_str(value)
                        .decode_utf8()
                        .expect("query value is utf-8")
                        .to_string(),
                )
            })
            .collect()
    }

    fn param<'a>(pairs: &'a [(String, String)], name: &str) -> Option<&'a str> {
        pairs
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }

    #[tokio::test]
    async fn guest_playurl_request_carries_fingerprint_and_try_look() {
        let server = TestServer::start(vec![(200, playurl_dash_body())]);
        let client = crate::test_http_client();
        let endpoint = format!("{}/x/player/wbi/playurl", server.base_url());
        let (video, audio) = fetch_formats_at(
            &endpoint,
            &client,
            &test_keys(),
            "BV1X7vCBYE9G",
            "35036332797",
            None,
            false,
        )
        .await
        .unwrap();
        assert_eq!(video[0].height, Some(1080));
        assert_eq!(audio.len(), 1);

        let request = server.next();
        let pairs = query_pairs(&request.url);
        assert_eq!(param(&pairs, "try_look"), Some("1"));
        assert_eq!(param(&pairs, "dm_img_list"), Some("[]"));
        // JSON punctuation must arrive percent-encoded in the signed bytes.
        assert!(request.url.contains("dm_img_list=%5B%5D"));
        assert!(request.url.contains("dm_img_inter=%7B%22ds%22%3A%5B%5D"));
        for name in ["dm_img_str", "dm_cover_img_str"] {
            let value = param(&pairs, name).expect(name);
            assert!(!value.is_empty());
            assert!(
                value
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '/')),
                "{name} must look base64-encoded: {value}"
            );
        }
        let inter: Value =
            serde_json::from_str(param(&pairs, "dm_img_inter").expect("dm_img_inter")).unwrap();
        assert_eq!(inter["ds"], serde_json::json!([]));
        assert_eq!(inter["wh"].as_array().unwrap().len(), 3);
        assert_eq!(inter["of"].as_array().unwrap().len(), 3);

        // The server hashes exactly the bytes it receives: recomputing the
        // signature from the recorded pairs must reproduce w_rid and the query.
        let raw_query = request.url.split_once('?').unwrap().1;
        let (signed_query, sent_rid) = raw_query.rsplit_once("&w_rid=").unwrap();
        let wts = param(&pairs, "wts").expect("wts present");
        let params: Vec<(String, String)> = pairs
            .iter()
            .filter(|(name, _)| name != "wts" && name != "w_rid")
            .cloned()
            .collect();
        let (expected_rid, expected_query) =
            crate::wbi::signed_query_with_wts(&test_keys(), &params, wts);
        assert_eq!(signed_query, expected_query);
        assert_eq!(sent_rid, expected_rid);
        assert!(
            !raw_query.contains('+'),
            "base64 + must be percent-encoded, never sent raw: {raw_query}"
        );
        assert_eq!(request.cookie, None);
        assert_eq!(
            request.user_agent.as_deref(),
            Some(crate::bilibili_view::USER_AGENT)
        );
    }

    #[tokio::test]
    async fn logged_in_playurl_request_omits_try_look() {
        let server = TestServer::start(vec![(200, playurl_dash_body())]);
        let client = crate::test_http_client();
        let endpoint = format!("{}/x/player/wbi/playurl", server.base_url());
        let (video, _) = fetch_formats_at(
            &endpoint,
            &client,
            &test_keys(),
            "BV1X7vCBYE9G",
            "35036332797",
            Some("SESSDATA=secret"),
            false,
        )
        .await
        .unwrap();
        assert_eq!(video[0].height, Some(1080));

        let request = server.next();
        let pairs = query_pairs(&request.url);
        assert_eq!(request.cookie.as_deref(), Some("SESSDATA=secret"));
        assert_eq!(param(&pairs, "try_look"), None);
        for name in [
            "dm_img_list",
            "dm_img_str",
            "dm_cover_img_str",
            "dm_img_inter",
        ] {
            assert!(param(&pairs, name).is_some(), "missing {name}");
        }
    }

    #[test]
    fn fingerprint_params_match_golden_vector_for_a_fixed_seed() {
        // Expected values come from an independent port of yt-dlp's `_dm_params`
        // fed by the same xorshift64* stream: they pin the screen weights, the
        // wh/of formulas, the 16..=64 / 32..=128 source lengths and the
        // two-character base64 trim.
        let params = dm_fingerprint_params_with(&mut Rng(0x1234_5678_9ABC_DEF0));
        assert_eq!(param(&params, "dm_img_list"), Some("[]"));
        assert_eq!(
            param(&params, "dm_img_str"),
            Some("OnpTcHd1fVVTUlZsaDc6TEgqPHVHJSojZCNDOkgtKiwvZytBQ3")
        );
        assert_eq!(
            param(&params, "dm_cover_img_str"),
            Some(
                "JF5TXlEmcjwicTg2IHBOfiFpIVBwd3N6b2lceTd5clxiNXhLfWQ8d2IveiM1VjRgOm5IKmpIQz9cSmVnNVFcLlt9LHh0dWB7V3gyd2UmRyZVPjo4fFZ7JHhtdnQoaHt3I2FbRSZPMn5OZSpsUCAlMj"
            )
        );
        assert_eq!(
            param(&params, "dm_img_inter"),
            Some(r#"{"ds":[],"wh":[5064,5368,88],"of":[560,1076,494]}"#)
        );
    }

    #[test]
    fn fingerprint_params_are_complete_and_random_per_request() {
        let first = dm_fingerprint_params();
        let second = dm_fingerprint_params();
        for name in [
            "dm_img_list",
            "dm_img_str",
            "dm_cover_img_str",
            "dm_img_inter",
        ] {
            assert!(param(&first, name).is_some(), "missing {name}");
            assert!(param(&second, name).is_some(), "missing {name}");
        }
        assert_ne!(first, second);
        // dm_img_inter stays compact JSON without spaces, like the web client.
        let inter = param(&first, "dm_img_inter").unwrap();
        assert!(!inter.contains(' '));
        let parsed: Value = serde_json::from_str(inter).unwrap();
        assert_eq!(parsed["ds"], serde_json::json!([]));
        assert!(parsed["wh"][0].as_u64().is_some());
        assert!(parsed["of"][0].as_u64().is_some());
    }
}
