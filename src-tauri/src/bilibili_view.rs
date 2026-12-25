use reqwest::Client;
use serde_json::Value;

use crate::error::{AppError, AppResult};
use crate::models::{PageItem, VideoMeta};
use crate::platform::canonicalize_video_url;
use crate::resolve_cache;
use crate::ytdlp;

const VIEW_URL: &str = "https://api.bilibili.com/x/web-interface/view";
/// Chrome UA shared by the view API client and the login WebView. The login page
/// flags the default WKWebView/WebKitGTK UA as an outdated browser.
pub const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";
const REFERER: &str = "https://www.bilibili.com/";

/// Fetch title / pages / thumbnail from Bilibili view API (no WBI).
///
/// Caller should pass an already-canonicalized URL when possible. The request
/// carries `cookie_header` when there is a session (the web client calls view
/// logged in too), so a -101 answer speaks of that session; see
/// [`view_api_error`].
pub async fn resolve_view(
    url: &str,
    client: &Client,
    cookie_header: Option<&str>,
) -> AppResult<VideoMeta> {
    resolve_view_at(VIEW_URL, url, client, cookie_header).await
}

/// [`resolve_view`] against an explicit view endpoint: [`VIEW_URL`] in
/// production, the test server's base in tests.
async fn resolve_view_at(
    endpoint: &str,
    url: &str,
    client: &Client,
    cookie_header: Option<&str>,
) -> AppResult<VideoMeta> {
    let url = canonicalize_video_url(url).map_err(|e| AppError::Message(e.into()))?;
    let bvid = resolve_cache::extract_bilibili_id(&url)
        .ok_or_else(|| AppError::Message("无法从链接解析 BV 号，跳过 view 快路径".into()))?;

    let mut req = client
        .get(endpoint)
        .query(&[("bvid", bvid.as_str())])
        .header("Referer", REFERER);
    if let Some(header) = cookie_header {
        req = req.header("Cookie", header);
    }
    let resp = req
        .send()
        .await
        .map_err(|e| AppError::Message(format!("view API 请求失败: {e}")))?;

    if !resp.status().is_success() {
        return Err(AppError::Message(format!(
            "view API HTTP {}",
            resp.status()
        )));
    }

    let body: Value = resp
        .json()
        .await
        .map_err(|e| AppError::Message(format!("view API JSON 解析失败: {e}")))?;

    let code = body.get("code").and_then(|v| v.as_i64()).unwrap_or(-1);
    if code != 0 {
        let message = body
            .get("message")
            .and_then(|v| v.as_str())
            .unwrap_or_default();
        return Err(view_api_error(code, message, cookie_header.is_some()));
    }

    let data = body
        .get("data")
        .ok_or_else(|| AppError::Message("view API 无 data".into()))?;
    map_view_json(data, &url)
}

/// The error for a non-zero view API code. -101 is the backend rejecting the
/// session the request presented, so only a request that carried a cookie
/// (`session_sent`) yields the AuthExpired kind the API client paths raise
/// and the resolve path marks the stored session by. A cookie-less -101 is
/// the guest login wall: it says nothing about the stored session and stays a
/// plain message for the fallback log.
fn view_api_error(code: i64, message: &str, session_sent: bool) -> AppError {
    if code == -101 && session_sent {
        return crate::bilibili_favorites::login_required_error();
    }
    AppError::Message(format!("view API code {code}: {message}"))
}

/// Map view JSON `data` object into VideoMeta with empty formats.
pub fn map_view_json(data: &Value, webpage_url: &str) -> AppResult<VideoMeta> {
    let id = data
        .get("bvid")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| AppError::Message("view API 缺少 bvid".into()))?
        .to_string();
    let title = data
        .get("title")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(id.as_str())
        .to_string();
    let uploader = data
        .pointer("/owner/name")
        .and_then(|v| v.as_str())
        .map(str::to_string);
    let thumbnail = data
        .get("pic")
        .and_then(|v| v.as_str())
        .map(crate::space::normalize_cover);
    let duration_secs = data.get("duration").and_then(|v| v.as_u64());
    let pages_val = data
        .get("pages")
        .and_then(|v| v.as_array())
        .ok_or_else(|| AppError::Message("view API 无分 P".into()))?;
    if pages_val.is_empty() {
        return Err(AppError::Message("view API 无分 P".into()));
    }

    let pages: Vec<PageItem> = pages_val
        .iter()
        .enumerate()
        .filter_map(|(i, p)| {
            let cid = p.get("cid")?.as_u64()?;
            let index = p
                .get("page")
                .and_then(|v| v.as_u64())
                .map(|n| n as u32)
                .unwrap_or((i + 1) as u32);
            let part = p
                .get("part")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| format!("P{index}"));
            Some(PageItem {
                index,
                title: part,
                page_id: cid.to_string(),
            })
        })
        .collect();

    if pages.is_empty() {
        return Err(AppError::Message("view API 分 P 无效".into()));
    }

    Ok(VideoMeta {
        id,
        title,
        uploader,
        thumbnail,
        duration_secs,
        webpage_url: webpage_url.to_string(),
        pages,
        formats: Vec::new(),
        audio_formats: Vec::new(),
        platform: "bilibili".into(),
    })
}

/// Prefer view title/pages/thumb; take formats from yt-dlp; re-finalize for page count.
pub fn merge_view_with_formats(view: VideoMeta, ytdlp_meta: VideoMeta) -> VideoMeta {
    let mut merged = VideoMeta {
        id: if view.id.is_empty() {
            ytdlp_meta.id
        } else {
            view.id
        },
        title: if view.title.is_empty() {
            ytdlp_meta.title
        } else {
            view.title
        },
        uploader: view.uploader.or(ytdlp_meta.uploader),
        thumbnail: view.thumbnail.or(ytdlp_meta.thumbnail),
        duration_secs: view.duration_secs.or(ytdlp_meta.duration_secs),
        webpage_url: if view.webpage_url.is_empty() {
            ytdlp_meta.webpage_url
        } else {
            view.webpage_url
        },
        pages: if view.pages.is_empty() {
            ytdlp_meta.pages
        } else {
            view.pages
        },
        formats: ytdlp_meta.formats,
        audio_formats: ytdlp_meta.audio_formats,
        platform: if view.platform.is_empty() {
            ytdlp_meta.platform
        } else {
            view.platform
        },
    };
    let page_count = merged.pages.len();
    merged.formats =
        ytdlp::finalize_formats_for_pages(std::mem::take(&mut merged.formats), page_count);
    merged
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UpowerState {
    pub exclusive: bool,
    pub playable: bool,
}

/// Map view API JSON into the upower flags. Both flags must be present: a
/// missing `is_upower_play` means playability is unknown, not false, and must
/// never produce the charge hint. `is_upower_play` reflects the credential
/// that made the request, so it is only meaningful with a cookie header.
pub fn parse_upower_state(body: &Value) -> Option<UpowerState> {
    if body.get("code").and_then(Value::as_i64) != Some(0) {
        return None;
    }
    let data = body.get("data")?.as_object()?;
    Some(UpowerState {
        exclusive: data.get("is_upower_exclusive")?.as_bool()?,
        playable: data.get("is_upower_play")?.as_bool()?,
    })
}

/// Best-effort probe used only on a failed download; any network/parse error
/// yields None and the caller keeps the original error.
pub async fn probe_upower_state(url: &str, cookie_header: Option<&str>) -> Option<UpowerState> {
    let bvid = crate::resolve_cache::extract_bilibili_id(url)?;
    let client = Client::builder()
        .user_agent(USER_AGENT)
        .timeout(std::time::Duration::from_secs(5))
        .build()
        .ok()?;
    let mut req = client
        .get(VIEW_URL)
        .query(&[("bvid", bvid.as_str())])
        .header("Referer", REFERER);
    if let Some(header) = cookie_header {
        req = req.header("Cookie", header);
    }
    let resp = req.send().await.ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let body: Value = resp.json().await.ok()?;
    parse_upower_state(&body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn map_view_json_multi_page() {
        let data = json!({
            "bvid": "BV1xx411c7mD",
            "title": "Test Video",
            "pic": "https://example.com/t.jpg",
            "duration": 269,
            "owner": { "name": "UP" },
            "pages": [
                { "cid": 111, "page": 1, "part": "Intro" },
                { "cid": 222, "page": 2, "part": "Main" }
            ]
        });
        let meta = map_view_json(&data, "https://www.bilibili.com/video/BV1xx411c7mD").unwrap();
        assert_eq!(meta.id, "BV1xx411c7mD");
        assert_eq!(meta.title, "Test Video");
        assert_eq!(meta.uploader.as_deref(), Some("UP"));
        assert_eq!(meta.duration_secs, Some(269));
        assert_eq!(meta.pages.len(), 2);
        assert_eq!(meta.pages[1].page_id, "222");
        assert_eq!(meta.pages[1].title, "Main");
        assert!(meta.formats.is_empty());
    }

    #[test]
    fn merge_prefers_view_and_finalizes_multi_page_heights() {
        let view = VideoMeta {
            id: "BV1".into(),
            title: "From View".into(),
            uploader: Some("V".into()),
            thumbnail: Some("v.jpg".into()),
            duration_secs: Some(300),
            webpage_url: "https://www.bilibili.com/video/BV1".into(),
            pages: vec![
                PageItem {
                    index: 1,
                    title: "P1".into(),
                    page_id: "cid1".into(),
                },
                PageItem {
                    index: 2,
                    title: "P2".into(),
                    page_id: "cid2".into(),
                },
            ],
            formats: vec![],
            audio_formats: vec![],
            platform: "bilibili".into(),
        };
        let ytdlp_meta = VideoMeta {
            id: "BV1".into(),
            title: "From Yt".into(),
            uploader: Some("Y".into()),
            thumbnail: None,
            duration_secs: Some(999),
            webpage_url: "https://www.bilibili.com/video/BV1".into(),
            pages: vec![PageItem {
                index: 1,
                title: "Other".into(),
                page_id: "x".into(),
            }],
            formats: vec![
                crate::models::FormatOption {
                    format_id: "80".into(),
                    label: "1080p".into(),
                    height: Some(1080),
                    fps: Some(30),
                    tbr: Some(1000.0),
                    hires: false,
                },
                crate::models::FormatOption {
                    format_id: "64".into(),
                    label: "720p".into(),
                    height: Some(720),
                    fps: None,
                    tbr: Some(800.0),
                    hires: false,
                },
            ],
            audio_formats: vec![],
            platform: "bilibili".into(),
        };
        let merged = merge_view_with_formats(view, ytdlp_meta);
        assert_eq!(merged.title, "From View");
        assert_eq!(merged.duration_secs, Some(300));
        assert_eq!(merged.pages.len(), 2);
        assert_eq!(merged.pages[0].title, "P1");
        assert_eq!(merged.formats.len(), 2);
        assert_eq!(merged.formats[0].format_id, "vh1080");
        assert_eq!(merged.formats[1].format_id, "vh720");
    }

    #[test]
    fn parse_upower_state_reads_both_flags() {
        let body = json!({
            "code": 0,
            "data": { "is_upower_exclusive": true, "is_upower_play": false }
        });
        assert_eq!(
            parse_upower_state(&body),
            Some(UpowerState {
                exclusive: true,
                playable: false,
            })
        );

        let body = json!({
            "code": 0,
            "data": { "is_upower_exclusive": false, "is_upower_play": true }
        });
        assert_eq!(
            parse_upower_state(&body),
            Some(UpowerState {
                exclusive: false,
                playable: true,
            })
        );
    }

    #[test]
    fn parse_upower_state_requires_both_flags() {
        let body = json!({ "code": 0, "data": { "title": "ordinary video" } });
        assert_eq!(parse_upower_state(&body), None);

        let body = json!({ "code": 0, "data": { "is_upower_exclusive": true } });
        assert_eq!(parse_upower_state(&body), None);

        let body = json!({ "code": 0, "data": { "is_upower_play": false } });
        assert_eq!(parse_upower_state(&body), None);
    }

    #[test]
    fn parse_upower_state_without_data_is_none() {
        assert_eq!(parse_upower_state(&json!({ "code": 0 })), None);
        assert_eq!(parse_upower_state(&json!({ "code": -400 })), None);
        assert_eq!(
            parse_upower_state(&json!({ "code": 0, "data": "oops" })),
            None
        );
    }

    /// A -101 speaks of the stored session only when the request carried it:
    /// the marker withholds cookies from every later download until re-login,
    /// so the guest login wall must not read as AuthExpired. Every other code
    /// keeps its raw message for the fallback log.
    #[test]
    fn view_api_error_marks_only_a_session_rejection_as_auth_expired() {
        assert!(crate::bilibili_favorites::is_login_required_error(
            &view_api_error(-101, "账号未登录", true)
        ));
        let guest = view_api_error(-101, "账号未登录", false);
        assert!(!crate::bilibili_favorites::is_login_required_error(&guest));
        assert_eq!(guest.to_string(), "view API code -101: 账号未登录");
        let other = view_api_error(-404, "啥都木有", true);
        assert!(!crate::bilibili_favorites::is_login_required_error(&other));
        assert_eq!(other.to_string(), "view API code -404: 啥都木有");
    }

    /// Through the real request: a guest view call carries no cookie and its
    /// -101 stays a plain fallback, while the same answer to a call that
    /// presented the session is the AuthExpired rejection the resolve path
    /// marks the session by.
    #[tokio::test]
    async fn guest_login_wall_on_view_does_not_reject_the_stored_session() {
        use crate::bilibili_favorites::test_support::TestServer;

        const VIDEO: &str = "https://www.bilibili.com/video/BV1xx411c7mD";
        const LOGIN_WALL: &str = r#"{"code":-101,"message":"账号未登录"}"#;
        let client = Client::new();

        let guest = TestServer::start(vec![(200, LOGIN_WALL.to_string())]);
        let endpoint = format!("{}/x/web-interface/view", guest.base_url());
        let err = resolve_view_at(&endpoint, VIDEO, &client, None)
            .await
            .unwrap_err();
        assert!(
            !crate::bilibili_favorites::is_login_required_error(&err),
            "a guest -101 must not read as the stored session expiring: {err}"
        );
        let request = guest.next();
        assert!(request.cookie.is_none());
        assert!(
            request
                .url
                .starts_with("/x/web-interface/view?bvid=BV1xx411c7mD")
        );

        let logged_in = TestServer::start(vec![(200, LOGIN_WALL.to_string())]);
        let endpoint = format!("{}/x/web-interface/view", logged_in.base_url());
        let err = resolve_view_at(&endpoint, VIDEO, &client, Some("SESSDATA=secret"))
            .await
            .unwrap_err();
        assert!(
            crate::bilibili_favorites::is_login_required_error(&err),
            "a -101 for the presented session must read as login required: {err}"
        );
        assert_eq!(logged_in.next().cookie.as_deref(), Some("SESSDATA=secret"));
    }
}
