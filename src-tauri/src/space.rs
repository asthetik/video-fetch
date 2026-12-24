use crate::error::{AppError, AppResult};
use crate::models::{SpacePage, SpaceVideoItem};
use crate::wbi::{self, WbiKeys};
use serde_json::Value;

pub const SPACE_ARC_SEARCH_URL: &str = "https://api.bilibili.com/x/space/wbi/arc/search";
pub const SPACE_ACC_INFO_URL: &str = "https://api.bilibili.com/x/space/wbi/acc/info";
pub const SPACE_PAGE_SIZE: u32 = 50;

/// arc/search sort parameter; the fallback mode only supports the default Pubdate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpaceOrder {
    Pubdate,
    Click,
}

impl SpaceOrder {
    pub fn as_str(self) -> &'static str {
        match self {
            SpaceOrder::Pubdate => "pubdate",
            SpaceOrder::Click => "click",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "pubdate" => Some(SpaceOrder::Pubdate),
            "click" => Some(SpaceOrder::Click),
            _ => None,
        }
    }
}

pub fn signed_params(mid: u64, pn: u32, keyword: &str, order: SpaceOrder) -> Vec<(String, String)> {
    let keyword = keyword.trim();
    let mut params = vec![
        ("mid".to_string(), mid.to_string()),
        ("ps".to_string(), SPACE_PAGE_SIZE.to_string()),
        ("tid".to_string(), "0".to_string()),
        ("pn".to_string(), pn.to_string()),
        ("order".to_string(), order.as_str().to_string()),
    ];
    if !keyword.is_empty() {
        params.push(("keyword".to_string(), keyword.to_string()));
    }
    params
}

/// GET arc/search with wbi signature. Any non-zero `code` (incl. -412 risk
/// control) becomes Err so the caller can decide on the yt-dlp fallback.
pub async fn fetch_arc_search(
    client: &reqwest::Client,
    keys: &WbiKeys,
    mid: u64,
    pn: u32,
    keyword: &str,
    order: SpaceOrder,
    cookie_header: Option<&str>,
) -> AppResult<SpacePage> {
    let params = signed_params(mid, pn, keyword, order);
    let url = signed_space_url(SPACE_ARC_SEARCH_URL, keys, &params);
    let mut req = client
        .get(url)
        .header("Referer", format!("https://space.bilibili.com/{mid}/"));
    if let Some(c) = cookie_header {
        req = req.header("Cookie", c);
    }
    let body: Value = req
        .send()
        .await
        .map_err(|e| AppError::Message(format!("空间列表请求失败: {e}")))?
        .json()
        .await
        .map_err(|e| AppError::Message(format!("空间列表 JSON 解析失败: {e}")))?;
    let mut page = parse_arc_search(&body)?;
    page.has_more = u64::from(pn) * u64::from(SPACE_PAGE_SIZE) < page.total;
    Ok(page)
}

/// Build the signed request URL by appending the exact encoded query bytes
/// that were hashed; reqwest `.query()` would send `+` for spaces while WBI
/// hashes `%20`.
fn signed_space_url(base: &str, keys: &WbiKeys, params: &[(String, String)]) -> String {
    format!("{base}?{}", wbi::signed_query(keys, params))
}

/// Non-zero `code` (incl. risk-control -412) -> Err; the caller decides on fallback.
pub fn parse_arc_search(v: &Value) -> AppResult<SpacePage> {
    let code = v.get("code").and_then(Value::as_i64).unwrap_or(-1);
    if code != 0 {
        let msg = v
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("unknown");
        // Keep the numeric code (e.g. -412 risk control) in the message for triage.
        return Err(AppError::Message(format!("空间列表 code={code}: {msg}")));
    }
    let data = v
        .get("data")
        .ok_or_else(|| AppError::Message("空间列表响应缺少 data".into()))?;
    let total = data
        .pointer("/page/count")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let mut items = Vec::new();
    if let Some(list) = data.pointer("/list/vlist").and_then(Value::as_array) {
        for entry in list {
            let Some(bvid) = entry
                .get("bvid")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            items.push(SpaceVideoItem {
                bvid: bvid.to_string(),
                title: entry
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or(bvid)
                    .to_string(),
                duration_secs: parse_length(
                    entry.get("length").and_then(Value::as_str).unwrap_or(""),
                ),
                play: entry.get("play").and_then(Value::as_u64),
                pubdate: entry.get("pubdate").and_then(Value::as_i64).unwrap_or(0),
                cover: entry
                    .get("pic")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(normalize_cover),
            });
        }
    }
    Ok(SpacePage {
        items,
        total,
        degraded: false,
        has_more: false,
    })
}

/// acc/info's `data.name`; code != 0 -> Err (the command layer maps it to an empty-name default).
pub fn parse_acc_info(v: &Value) -> AppResult<String> {
    let code = v.get("code").and_then(Value::as_i64).unwrap_or(-1);
    if code != 0 {
        let msg = v
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("unknown");
        return Err(AppError::Message(format!("空间信息 code={code}: {msg}")));
    }
    Ok(v.pointer("/data/name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string())
}

/// `length` is "mm:ss" or "hh:mm:ss"; a parse failure -> 0 (the frontend renders 0 as a dash).
fn parse_length(s: &str) -> u64 {
    let mut secs: u64 = 0;
    for part in s.split(':') {
        let n: u64 = part.parse().unwrap_or(0);
        secs = secs * 60 + n;
    }
    secs
}

/// Bilibili covers are often protocol-relative (`//i0.hdslb.com/...`); complete to https.
pub(crate) fn normalize_cover(pic: &str) -> String {
    // Protocol-relative URLs first: Url::parse rejects them without a base.
    if let Some(rest) = pic.strip_prefix("//") {
        return format!("https://{rest}");
    }
    // The webview CSP allows only the Bilibili (hdslb.com) and YouTube
    // (ytimg.com / img.youtube.com) image CDNs: a plain-http cover would be
    // blocked and render as a broken tile. Parse instead of string-matching
    // the authority, so host case and port forms cannot dodge the upgrade.
    let Ok(mut url) = url::Url::parse(pic) else {
        return pic.to_string();
    };
    if url.scheme() == "http" {
        let allowed_host = url
            .host_str()
            .map(|host| {
                let lower = host.to_ascii_lowercase();
                lower == "hdslb.com"
                    || lower.ends_with(".hdslb.com")
                    || lower.ends_with(".ytimg.com")
                    || lower == "img.youtube.com"
            })
            .unwrap_or(false);
        if allowed_host && url.set_scheme("https").is_ok() {
            return url.to_string();
        }
    }
    pic.to_string()
}

/// Bvid shape: "BV" + 10 ASCII alphanumerics. Batch items cross the IPC
/// boundary; an invalid bvid becomes a per-item failure instead of a garbage URL.
pub fn is_valid_bvid(bvid: &str) -> bool {
    let Some(rest) = bvid.strip_prefix("BV") else {
        return false;
    };
    rest.len() == 10 && rest.bytes().all(|b| b.is_ascii_alphanumeric())
}

/// yt-dlp flat-playlist fallback. `start`/`end` are 1-based inclusive bounds
/// for the requested page. The flat playlist cannot filter or sort, so the
/// caller must gate this behind [`fallback_allowed`].
pub async fn fetch_via_ytdlp(
    children: &crate::ytdlp::DownloadChildren,
    ytdlp_path: &std::path::Path,
    mid: u64,
    start: u64,
    end: u64,
    cookies_path: Option<&std::path::Path>,
    is_current: &(dyn Fn() -> bool + Send + Sync),
) -> AppResult<SpacePage> {
    let mut cmd = crate::ytdlp::base_command(ytdlp_path, cookies_path);
    cmd.arg("--flat-playlist")
        .arg("-J")
        .arg("--playlist-items")
        .arg(format!("{start}:{end}"));
    crate::ytdlp::arg_url(&mut cmd, &format!("https://space.bilibili.com/{mid}/video"));
    let out = crate::ytdlp::run_registered_output_checked(
        children,
        "space",
        cmd,
        crate::ytdlp::SAMPLE_TIMEOUT,
        crate::ytdlp::WAIT_EXIT_GRACE,
        Some(is_current),
    )
    .await?;
    if !out.status.success() {
        let detail = String::from_utf8_lossy(&out.stderr);
        return Err(AppError::Message(format!(
            "yt-dlp 空间列表获取失败: {}",
            detail.trim()
        )));
    }
    let json: Value = serde_json::from_slice(&out.stdout)
        .map_err(|e| AppError::Message(format!("yt-dlp 空间列表 JSON 解析失败: {e}")))?;
    parse_flat_playlist(&json, start, end)
}

/// Flat playlists have no filter/sort support: play count is unavailable,
/// and missing date/duration stay 0 so the UI renders them as "—".
///
/// With `--playlist-items` slicing yt-dlp omits `playlist_count`, so the real
/// total is unknowable: a full page reports the window end as a floor and
/// `has_more` assumes more exist; a short page means the playlist ended.
pub fn parse_flat_playlist(v: &Value, start: u64, end: u64) -> AppResult<SpacePage> {
    let page_size = end - start + 1;
    let mut items = Vec::new();
    if let Some(entries) = v.get("entries").and_then(Value::as_array) {
        for entry in entries {
            let Some(bvid) = entry
                .get("id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            items.push(SpaceVideoItem {
                bvid: bvid.to_string(),
                title: entry
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or(bvid)
                    .to_string(),
                duration_secs: entry.get("duration").and_then(Value::as_u64).unwrap_or(0),
                play: None,
                pubdate: entry.get("timestamp").and_then(Value::as_i64).unwrap_or(0),
                cover: entry
                    .get("thumbnails")
                    .and_then(Value::as_array)
                    .and_then(|ts| ts.last())
                    .and_then(|t| t.get("url"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(normalize_cover),
            });
        }
    }
    let known_total = v.get("playlist_count").and_then(Value::as_u64);
    let full_page = items.len() as u64 >= page_size;
    let total = known_total.unwrap_or(if full_page {
        end
    } else {
        start - 1 + items.len() as u64
    });
    // Without a known count the playlist continues iff the window came back full.
    let has_more = match known_total {
        Some(count) => end < count,
        None => full_page,
    };
    Ok(SpacePage {
        items,
        total,
        degraded: true,
        has_more,
    })
}

/// The fallback only serves the default view (no keyword, default sort) — a flat
/// playlist cannot filter or sort, so anything else must fail explicitly instead of
/// silently returning wrong data.
pub fn fallback_allowed(keyword: &str, order: SpaceOrder) -> bool {
    keyword.trim().is_empty() && order == SpaceOrder::Pubdate
}

/// The rejection message must name the remedy that actually applies: an empty
/// keyword means the sort toggle (only Pubdate degrades) is what blocks the
/// fallback; otherwise it is the search term.
pub fn degraded_reject_error(keyword: &str) -> AppError {
    if keyword.trim().is_empty() {
        AppError::Message(
            "空间列表接口暂不可用，降级模式不支持排序，请切回「最新发布」后重试".into(),
        )
    } else {
        AppError::Message("空间列表接口暂不可用，降级模式不支持搜索，请清除搜索条件后重试".into())
    }
}

/// GET acc/info and return `data.name`; a non-zero `code` becomes Err (the
/// caller maps it to the empty-name UI default).
pub async fn fetch_acc_info(
    client: &reqwest::Client,
    keys: &WbiKeys,
    mid: u64,
    cookie_header: Option<&str>,
) -> AppResult<String> {
    let params = vec![("mid".to_string(), mid.to_string())];
    let url = signed_space_url(SPACE_ACC_INFO_URL, keys, &params);
    let mut req = client
        .get(url)
        .header("Referer", format!("https://space.bilibili.com/{mid}/"));
    if let Some(c) = cookie_header {
        req = req.header("Cookie", c);
    }
    let body: Value = req
        .send()
        .await
        .map_err(|e| AppError::Message(format!("空间信息请求失败: {e}")))?
        .json()
        .await
        .map_err(|e| AppError::Message(format!("空间信息 JSON 解析失败: {e}")))?;
    parse_acc_info(&body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// DR-2: the space fallback's claim guard retires a superseded yt-dlp
    /// child right after registration instead of letting it run out its
    /// timeout; a live claim still parses the page.
    #[cfg(unix)]
    #[tokio::test]
    async fn fetch_via_ytdlp_retires_a_superseded_child() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("fake-yt-dlp");
        std::fs::write(&script, "#!/bin/sh\nprintf '%s' '{\"entries\":[]}'\n").unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let children: crate::ytdlp::DownloadChildren =
            std::sync::Arc::new(crate::ytdlp::ChildRegistry::new());

        let err = fetch_via_ytdlp(&children, &script, 1, 1, 20, None, &|| false)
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
            "a superseded space child must be cancelled, got: {err:?}"
        );
        assert!(children.lock().unwrap().is_empty());

        let page = fetch_via_ytdlp(&children, &script, 1, 1, 20, None, &|| true)
            .await
            .unwrap();
        assert!(page.items.is_empty());
    }

    /// The webview CSP admits https://*.hdslb.com only; a cover URL left on
    /// plain http renders as a broken tile. Protocol-relative and plain-http
    /// hdslb URLs both come out https; other hosts are untouched.
    #[test]
    fn normalize_cover_upgrades_http_cdn_hosts_only() {
        assert_eq!(
            normalize_cover("//i0.hdslb.com/bfs/archive/a.jpg"),
            "https://i0.hdslb.com/bfs/archive/a.jpg"
        );
        assert_eq!(
            normalize_cover("http://i0.hdslb.com/bfs/archive/a.jpg"),
            "https://i0.hdslb.com/bfs/archive/a.jpg"
        );
        assert_eq!(
            normalize_cover("http://hdslb.com/x.jpg"),
            "https://hdslb.com/x.jpg"
        );
        // Url parsing makes the host checks case-correct and port-aware.
        assert_eq!(
            normalize_cover("HTTP://I0.HDSLB.COM/x.jpg"),
            "https://i0.hdslb.com/x.jpg"
        );
        assert_eq!(
            normalize_cover("http://example.com/x.jpg"),
            "http://example.com/x.jpg"
        );
        assert_eq!(
            normalize_cover("http://evil-hdslb.com/x.jpg"),
            "http://evil-hdslb.com/x.jpg"
        );
        assert_eq!(
            normalize_cover("http://i.ytimg.com/vi/abc/hqdefault.jpg"),
            "https://i.ytimg.com/vi/abc/hqdefault.jpg"
        );
        assert_eq!(
            normalize_cover("//i.ytimg.com/vi/abc/hqdefault.jpg"),
            "https://i.ytimg.com/vi/abc/hqdefault.jpg"
        );
        assert_eq!(
            normalize_cover("http://img.youtube.com/vi/abc/0.jpg"),
            "https://img.youtube.com/vi/abc/0.jpg"
        );
        assert_eq!(
            normalize_cover("HTTP://I.YTIMG.COM/vi/a/hq.jpg"),
            "https://i.ytimg.com/vi/a/hq.jpg"
        );
        assert_eq!(
            normalize_cover("http://evil-ytimg.com/x.jpg"),
            "http://evil-ytimg.com/x.jpg"
        );
    }

    #[test]
    fn space_order_parse_and_str() {
        assert_eq!(SpaceOrder::parse("pubdate"), Some(SpaceOrder::Pubdate));
        assert_eq!(SpaceOrder::parse("click"), Some(SpaceOrder::Click));
        assert_eq!(SpaceOrder::parse("nope"), None);
        assert_eq!(SpaceOrder::Pubdate.as_str(), "pubdate");
    }

    #[test]
    fn signed_params_shape() {
        let params = signed_params(470995011, 2, "刑法", SpaceOrder::Click);
        assert!(params.contains(&("mid".into(), "470995011".into())));
        assert!(params.contains(&("ps".into(), "50".into())));
        assert!(params.contains(&("pn".into(), "2".into())));
        assert!(params.contains(&("order".into(), "click".into())));
        assert!(params.contains(&("keyword".into(), "刑法".into())));
        let no_kw = signed_params(1, 1, "  ", SpaceOrder::Pubdate);
        assert!(!no_kw.iter().any(|(k, _)| k == "keyword"));
    }

    #[test]
    fn signed_space_url_uses_percent20_spaces_matching_the_hash() {
        let keys = WbiKeys {
            img_key: "7cd084941338484aae1ad9425b84077c".into(),
            sub_key: "4932caff0ff746eab6f01bf08b70ac45".into(),
        };
        let params = signed_params(470995011, 2, "刑 法", SpaceOrder::Click);
        let url = signed_space_url(SPACE_ARC_SEARCH_URL, &keys, &params);
        let (base, raw_query) = url.split_once('?').unwrap();
        assert_eq!(base, SPACE_ARC_SEARCH_URL);
        assert!(
            raw_query.contains("keyword=%E5%88%91%20%E6%B3%95"),
            "space keyword must encode as %20, got {raw_query}"
        );
        assert!(!raw_query.contains('+'), "spaces must never become +");
        let wts = raw_query
            .split('&')
            .find_map(|part| part.strip_prefix("wts="))
            .expect("wts present");
        let (expected_rid, expected_query) = wbi::signed_query_with_wts(&keys, &params, wts);
        assert_eq!(raw_query, format!("{expected_query}&w_rid={expected_rid}"));
    }

    #[test]
    fn parse_arc_search_normalizes_items() {
        let body = json!({
            "code": 0,
            "data": {
                "page": { "count": 2 },
                "list": { "vlist": [
                    {
                        "bvid": "BV1xx411c7mD", "title": "刑法第1讲",
                        "length": "05:12", "play": 32000,
                        "pubdate": 1700000000, "pic": "//i0.hdslb.com/a.jpg"
                    },
                    {
                        "bvid": "BV1yy411c7mE", "title": "刑法第2讲",
                        "length": "1:05:12", "play": 0, "pubdate": 0, "pic": ""
                    }
                ]}
            }
        });
        let page = parse_arc_search(&body).unwrap();
        assert!(!page.degraded);
        assert_eq!(page.total, 2);
        assert_eq!(page.items.len(), 2);
        assert_eq!(page.items[0].duration_secs, 312);
        assert_eq!(page.items[0].play, Some(32000));
        assert_eq!(
            page.items[0].cover.as_deref(),
            Some("https://i0.hdslb.com/a.jpg")
        );
        assert_eq!(page.items[1].duration_secs, 3912);
        assert_eq!(page.items[1].play, Some(0));
        assert_eq!(page.items[1].cover, None);
    }

    #[test]
    fn parse_arc_search_rejects_nonzero_code() {
        let body = json!({ "code": -412, "message": "请求被拦截" });
        let err = parse_arc_search(&body).unwrap_err().to_string();
        assert!(
            err.contains("-412"),
            "risk-control code must surface: {err}"
        );
    }

    #[test]
    fn parse_acc_info_extracts_name() {
        let body = json!({ "code": 0, "data": { "name": "蔡雅奇刑法" } });
        assert_eq!(parse_acc_info(&body).unwrap(), "蔡雅奇刑法");
        let bad = json!({ "code": -400, "message": "啥都木有" });
        assert!(parse_acc_info(&bad).is_err());
    }

    /// The yt-dlp flat-playlist fallback builds covers from the entry
    /// thumbnails: they must pass the same https normalization as the API
    /// paths (protocol-relative and plain-http material upgraded).
    #[test]
    fn parse_flat_playlist_normalizes_covers() {
        let body = json!({
            "entries": [
                { "id": "BV1", "title": "a", "thumbnails": [{ "url": "//i0.hdslb.com/a.jpg" }] },
                { "id": "BV2", "title": "b", "thumbnails": [{ "url": "http://i0.hdslb.com/b.jpg" }] },
                { "id": "BV3", "title": "c", "thumbnails": [{ "url": "https://i0.hdslb.com/c.jpg" }] }
            ]
        });
        let page = parse_flat_playlist(&body, 1, 50).unwrap();
        let covers: Vec<Option<&str>> = page.items.iter().map(|i| i.cover.as_deref()).collect();
        assert_eq!(
            covers,
            vec![
                Some("https://i0.hdslb.com/a.jpg"),
                Some("https://i0.hdslb.com/b.jpg"),
                Some("https://i0.hdslb.com/c.jpg"),
            ]
        );
    }

    #[test]
    fn parse_flat_playlist_marks_degraded() {
        let body = json!({
            "playlist_count": 1200,
            "entries": [
                { "id": "BV1xx411c7mD", "title": "刑法第1讲", "duration": 312,
                  "timestamp": 1700000000,
                  "thumbnails": [ { "url": "https://i0.hdslb.com/s.jpg" } ] },
                { "id": "BV1yy411c7mE", "title": "刑法第2讲" }
            ]
        });
        let page = parse_flat_playlist(&body, 1, 50).unwrap();
        assert!(page.degraded);
        assert!(page.has_more);
        assert_eq!(page.total, 1200);
        assert_eq!(page.items.len(), 2);
        assert_eq!(page.items[0].play, None);
        assert_eq!(page.items[0].duration_secs, 312);
        assert_eq!(page.items[0].pubdate, 1700000000);
        assert_eq!(page.items[1].duration_secs, 0);
        assert_eq!(page.items[1].pubdate, 0);
        assert_eq!(page.items[1].cover, None);
    }

    #[test]
    fn parse_flat_playlist_without_count_keeps_paging_while_full() {
        let full_page = json!({ "entries": [
            { "id": "BV1xx411c7mD", "title": "a" },
            { "id": "BV1yy411c7mE", "title": "b" },
        ]});
        let page = parse_flat_playlist(&full_page, 51, 52).unwrap();
        assert_eq!(page.total, 52);
        assert!(page.has_more);

        let short_page = json!({ "entries": [
            { "id": "BV1zz411c7mF", "title": "c" },
        ]});
        let page = parse_flat_playlist(&short_page, 53, 54).unwrap();
        assert_eq!(page.total, 53);
        assert!(!page.has_more);
    }

    #[test]
    fn is_valid_bvid_shape() {
        assert!(is_valid_bvid("BV1xx411c7mD"));
        assert!(!is_valid_bvid("BV1xx411c7m"));
        assert!(!is_valid_bvid("BV1xx411c7mDX"));
        assert!(!is_valid_bvid("av170001"));
        assert!(!is_valid_bvid("BV../../evil"));
        assert!(!is_valid_bvid(""));
    }

    #[test]
    fn fallback_only_serves_default_view() {
        assert!(fallback_allowed("", SpaceOrder::Pubdate));
        assert!(!fallback_allowed("刑法", SpaceOrder::Pubdate));
        assert!(!fallback_allowed("", SpaceOrder::Click));
    }

    #[test]
    fn degraded_reject_error_names_the_matching_remedy() {
        assert!(
            degraded_reject_error("刑法")
                .to_string()
                .contains("清除搜索条件")
        );
        assert!(
            degraded_reject_error("  ")
                .to_string()
                .contains("切回「最新发布」")
        );
    }
}
