//! Bilibili favorites (own created folders) and Watch Later read-only APIs.
//!
//! All requests use the fixed `api.bilibili.com` endpoints through the shared
//! reqwest client. Read paths take the Bilibili cookie header in memory and
//! never materialize `cookies.txt`.

use crate::error::{AppError, AppResult, ErrorKind};
use crate::models::{CollectionVideoItem, FavoriteFolder, FavoritePage, WatchLaterPage};
use crate::space::is_valid_bvid;
use crate::wbi::{self, WbiKeys};
use serde_json::Value;
use url::Url;

pub(crate) const API_BASE: &str = "https://api.bilibili.com";
pub(crate) const FAVORITES_PAGE_SIZE: u32 = 20;
pub(crate) const MAX_FAVORITES_PAGE: u32 = 100;
pub(crate) const MAX_KEYWORD_CHARS: usize = 100;

const NAV_PATH: &str = "/x/web-interface/nav";
const FAVORITES_FOLDERS_PATH: &str = "/x/v3/fav/folder/created/list-all";
const FAVORITES_VIDEOS_PATH: &str = "/x/v3/fav/resource/list";
const WATCH_LATER_PATH: &str = "/x/v2/history/toview";
const REFERER: &str = "https://www.bilibili.com/";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FavoriteOrder {
    Mtime,
    View,
}

impl FavoriteOrder {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Mtime => "mtime",
            Self::View => "view",
        }
    }

    fn parse(raw: &str) -> Option<Self> {
        match raw {
            "mtime" => Some(Self::Mtime),
            "view" => Some(Self::View),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FavoriteQuery {
    pub media_id: u64,
    pub pn: u32,
    pub order: FavoriteOrder,
    pub keyword: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WatchLaterQuery {
    pub order: FavoriteOrder,
    pub keyword: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NavContext {
    pub is_login: bool,
    /// True only when the nav endpoint itself returned -101 (guest/session
    /// rejected), as opposed to an anomalous code-0 payload with a bad shape.
    pub auth_rejected: bool,
    pub mid: Option<u64>,
    pub uname: Option<String>,
    pub keys: Option<WbiKeys>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LoggedInNav {
    pub mid: u64,
    pub keys: Option<WbiKeys>,
}

pub(crate) fn validate_favorite_query(
    media_id: u64,
    pn: u32,
    order: Option<&str>,
    keyword: Option<&str>,
) -> AppResult<FavoriteQuery> {
    if media_id == 0 {
        return Err(AppError::Message("收藏夹 ID 无效".into()));
    }
    if pn == 0 || pn > MAX_FAVORITES_PAGE {
        return Err(AppError::Message("收藏夹页码无效".into()));
    }
    let order = parse_favorite_order(order)?;
    let keyword = normalize_favorite_keyword(keyword)?;
    Ok(FavoriteQuery {
        media_id,
        pn,
        order,
        keyword,
    })
}

pub(crate) fn validate_watch_later_query(
    order: Option<&str>,
    keyword: Option<&str>,
) -> AppResult<WatchLaterQuery> {
    Ok(WatchLaterQuery {
        order: parse_favorite_order(order)?,
        keyword: normalize_favorite_keyword(keyword)?,
    })
}

fn parse_favorite_order(order: Option<&str>) -> AppResult<FavoriteOrder> {
    match order.map(str::trim).filter(|s| !s.is_empty()) {
        None => Ok(FavoriteOrder::Mtime),
        Some(raw) => {
            let normalized = raw.to_ascii_lowercase();
            FavoriteOrder::parse(&normalized)
                .ok_or_else(|| AppError::Message("不支持的收藏夹排序方式".into()))
        }
    }
}

fn normalize_favorite_keyword(keyword: Option<&str>) -> AppResult<String> {
    let keyword = keyword.unwrap_or("").trim();
    if keyword.chars().count() > MAX_KEYWORD_CHARS {
        return Err(AppError::Message(format!(
            "搜索关键词不能超过 {MAX_KEYWORD_CHARS} 个字符"
        )));
    }
    if keyword.chars().any(char::is_control) {
        return Err(AppError::Message("搜索关键词包含无效字符".into()));
    }
    Ok(keyword.to_string())
}

/** Watch Later has no server-side keyword/order parameters; filter and sort
 * the fetched list locally so the pane matches the favorites toolbar. */
pub(crate) fn apply_watch_later_query(
    page: WatchLaterPage,
    query: &WatchLaterQuery,
) -> WatchLaterPage {
    let needle = query.keyword.to_uppercase();
    let mut items = page.items;
    if !needle.is_empty() {
        items.retain(|item| {
            item.title.to_uppercase().contains(&needle)
                || item
                    .uploader
                    .as_deref()
                    .is_some_and(|uploader| uploader.to_uppercase().contains(&needle))
        });
    }
    match query.order {
        FavoriteOrder::Mtime => items.sort_by_key(|item| std::cmp::Reverse(item.timestamp)),
        FavoriteOrder::View => items.sort_by_key(|item| std::cmp::Reverse(item.play)),
    }
    WatchLaterPage {
        items,
        total: page.total,
        skipped_count: page.skipped_count,
    }
}

pub(crate) fn favorite_video_params(query: &FavoriteQuery) -> Vec<(String, String)> {
    let mut params = vec![
        ("media_id".into(), query.media_id.to_string()),
        ("pn".into(), query.pn.to_string()),
        ("ps".into(), FAVORITES_PAGE_SIZE.to_string()),
        ("order".into(), query.order.as_str().to_string()),
        ("type".into(), "0".into()),
        ("tid".into(), "0".into()),
        ("platform".into(), "web".into()),
    ];
    if !query.keyword.is_empty() {
        params.push(("keyword".into(), query.keyword.clone()));
    }
    params
}

pub(crate) const LOGIN_REQUIRED_MESSAGE: &str = "请先登录 B 站";

pub(crate) fn login_required_error() -> AppError {
    AppError::with_kind(ErrorKind::AuthExpired, LOGIN_REQUIRED_MESSAGE)
}

pub(crate) fn is_login_required_error(err: &AppError) -> bool {
    matches!(
        err,
        AppError::Ipc {
            kind: ErrorKind::AuthExpired,
            ..
        }
    )
}

pub(crate) fn api_code_error(code: i64) -> AppError {
    if code == -101 {
        return login_required_error();
    }
    let message = match code {
        -403 => "无权访问该收藏夹，或系统时间不准确，请检查后重试",
        -404 => "收藏夹不存在或已删除",
        -352 | -412 => "请求被 B 站风控拦截，请稍后重试",
        -509 => "请求过于频繁，请稍后重试",
        _ => "B 站接口暂时不可用，请稍后重试",
    };
    AppError::Message(message.into())
}

fn data_anomaly_error() -> AppError {
    AppError::Message("B 站接口返回数据异常，请稍后重试".into())
}

fn http_status_error(status: u16) -> AppError {
    match status {
        412 => api_code_error(-412),
        429 => api_code_error(-509),
        _ => AppError::Message(format!("B 站接口请求失败（HTTP {status}），请稍后重试")),
    }
}

fn api_message(v: &Value) -> &str {
    v.get("message").and_then(Value::as_str).unwrap_or("")
}

fn log_failure(label: &str, detail: &str) {
    tracing::warn!(
        target: "core",
        "favorites: {} failed: {}",
        label,
        crate::activity_log::clean_log_message(detail)
    );
}

fn log_api_error(label: &str, code: i64, message: &str) {
    tracing::warn!(
        target: "core",
        "favorites: {} code={}: {}",
        label,
        code,
        crate::activity_log::clean_log_message(message)
    );
}

fn api_url(base_url: &str, path: &str) -> String {
    format!("{}{}", base_url.trim_end_matches('/'), path)
}

struct HttpText {
    status: u16,
    body: String,
}

async fn get_text(
    client: &reqwest::Client,
    url: &str,
    cookie_header: Option<&str>,
    label: &str,
) -> AppResult<HttpText> {
    let mut request = client
        .get(url)
        .header("User-Agent", crate::bilibili_view::USER_AGENT)
        .header("Referer", REFERER);
    if let Some(cookie) = cookie_header.filter(|c| !c.is_empty()) {
        request = request.header("Cookie", cookie);
    }
    let response = request.send().await.map_err(|e| {
        log_failure(label, &e.to_string());
        AppError::Message("B 站接口请求失败，请检查网络后重试".into())
    })?;
    let status = response.status().as_u16();
    let body = response.text().await.map_err(|e| {
        log_failure(label, &e.to_string());
        AppError::Message("B 站接口响应读取失败，请稍后重试".into())
    })?;
    Ok(HttpText { status, body })
}

fn parse_response_value(label: &str, response: &HttpText, allow_jsonp: bool) -> AppResult<Value> {
    match parse_json_or_jsonp(&response.body, allow_jsonp) {
        Ok(value) => Ok(value),
        Err(()) => {
            if !(200..300).contains(&response.status) {
                log_failure(
                    label,
                    &format!("HTTP {} non-JSON response", response.status),
                );
                Err(http_status_error(response.status))
            } else {
                log_failure(label, "response JSON parse failed");
                Err(AppError::Message("B 站接口响应解析失败，请稍后重试".into()))
            }
        }
    }
}

fn validate_api_value(
    label: &str,
    response: &HttpText,
    value: &Value,
    allow_not_logged_in: bool,
) -> AppResult<()> {
    let code = value.get("code").and_then(Value::as_i64);
    if !(200..300).contains(&response.status) {
        if let Some(code) = code.filter(|code| *code != 0) {
            log_api_error(label, code, api_message(value));
            return Err(api_code_error(code));
        }
        log_failure(label, &format!("HTTP {}", response.status));
        return Err(http_status_error(response.status));
    }
    match code {
        Some(0) => Ok(()),
        Some(-101) if allow_not_logged_in => Ok(()),
        Some(code) => {
            log_api_error(label, code, api_message(value));
            Err(api_code_error(code))
        }
        None => {
            log_failure(label, "response missing code");
            Err(data_anomaly_error())
        }
    }
}

fn check_code_zero(label: &str, v: &Value) -> AppResult<()> {
    match v.get("code").and_then(Value::as_i64) {
        Some(0) => Ok(()),
        Some(code) => {
            log_api_error(label, code, api_message(v));
            Err(api_code_error(code))
        }
        None => Err(data_anomaly_error()),
    }
}

fn parse_json_or_jsonp(body: &str, allow_jsonp: bool) -> Result<Value, ()> {
    let trimmed = body.trim();
    if trimmed.starts_with('{') || trimmed.starts_with('[') {
        return serde_json::from_str(trimmed).map_err(|_| ());
    }
    if !allow_jsonp {
        return Err(());
    }
    let without_semicolon = trimmed.strip_suffix(';').unwrap_or(trimmed).trim_end();
    let inner = without_semicolon.strip_suffix(')').ok_or(())?;
    let open = inner.find('(').ok_or(())?;
    let callback = inner[..open].trim();
    if callback.is_empty()
        || !callback
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.' || c == '$')
        || callback.chars().next().is_some_and(|c| c.is_ascii_digit())
    {
        return Err(());
    }
    serde_json::from_str(inner[open + 1..].trim()).map_err(|_| ())
}

pub(crate) fn parse_nav_response(v: &Value) -> AppResult<NavContext> {
    let code = v.get("code").and_then(Value::as_i64).unwrap_or(-1);
    let keys = wbi::parse_nav_keys(v).ok();
    if code == -101 {
        return Ok(NavContext {
            is_login: false,
            auth_rejected: true,
            mid: None,
            uname: None,
            keys,
        });
    }
    if code != 0 {
        log_api_error("nav", code, api_message(v));
        return Err(api_code_error(code));
    }
    let data = v
        .get("data")
        .filter(|data| data.is_object())
        .ok_or_else(data_anomaly_error)?;
    let mid = data
        .get("mid")
        .and_then(Value::as_u64)
        .filter(|mid| *mid > 0);
    let is_login = data
        .get("isLogin")
        .and_then(Value::as_bool)
        .unwrap_or(false)
        && mid.is_some();
    let uname = data
        .get("uname")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_string);
    Ok(NavContext {
        is_login,
        auth_rejected: false,
        mid: if is_login { mid } else { None },
        uname: if is_login { uname } else { None },
        keys,
    })
}

pub(crate) fn require_login(nav: NavContext) -> AppResult<LoggedInNav> {
    let anomaly = || AppError::Message("B 站登录状态异常，请稍后重试".into());
    if !nav.is_login {
        return Err(if nav.auth_rejected {
            login_required_error()
        } else {
            anomaly()
        });
    }
    let mid = nav.mid.filter(|mid| *mid > 0).ok_or_else(anomaly)?;
    // Keys may be absent from a partial/risk-control nav payload; the
    // favorites endpoints accept unsigned GETs (verified 2026-12-17), so keep
    // them optional and sign whenever keys are available.
    Ok(LoggedInNav {
        mid,
        keys: nav.keys,
    })
}

pub(crate) async fn fetch_nav_at(
    client: &reqwest::Client,
    base_url: &str,
    cookie_header: Option<&str>,
) -> AppResult<NavContext> {
    let response = get_text(client, &api_url(base_url, NAV_PATH), cookie_header, "nav").await?;
    let value = parse_response_value("nav", &response, false)?;
    validate_api_value("nav", &response, &value, true)?;
    parse_nav_response(&value)
}

/// Decode HTML entities first, then strip every HTML-like tag so neither raw
/// API highlight markup (`<em class="keyword">`) nor entity-encoded markup
/// survives into titles or download filenames. Plain comparison text such as
/// `a < b` (no ASCII-letter tag name after `<`) is preserved.
pub(crate) fn clean_api_text(input: &str) -> String {
    let decoded = decode_html_entities(input);
    strip_html_tags(&decoded)
}

fn strip_html_tags(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut index = 0usize;
    while index < input.len() {
        if input.as_bytes()[index] == b'<'
            && let Some(next) = html_tag_end(input, index)
        {
            index = next;
            continue;
        }
        let ch = input[index..].chars().next().expect("valid char boundary");
        out.push(ch);
        index += ch.len_utf8();
    }
    out
}

const MAX_HTML_TAG_BYTES: usize = 1024;
const MAX_TAG_NAME_BYTES: usize = 32;
const MAX_ATTR_NAME_BYTES: usize = 32;

fn is_tag_name_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b':' | b'_')
}

fn is_html_whitespace(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\n' | b'\r')
}

/// Return the byte index just past a bounded HTML-like tag starting at `start`
/// (`<tag>`, `</tag>`, `<tag attr="value">`). Plain prose such as
/// `A <B and C > D` fails the attribute shape check and stays untouched.
fn html_tag_end(input: &str, start: usize) -> Option<usize> {
    let bytes = input.as_bytes();
    let mut i = start + 1;
    if bytes.get(i) == Some(&b'/') {
        i += 1;
    }
    let name_start = i;
    if !bytes
        .get(name_start)
        .is_some_and(|byte| byte.is_ascii_alphabetic())
    {
        return None;
    }
    while i < bytes.len() && i - name_start <= MAX_TAG_NAME_BYTES && is_tag_name_byte(bytes[i]) {
        i += 1;
    }
    if i == name_start || i - name_start > MAX_TAG_NAME_BYTES {
        return None;
    }
    loop {
        let ws_start = i;
        while i < bytes.len() && is_html_whitespace(bytes[i]) {
            i += 1;
        }
        if i >= bytes.len() || i - start > MAX_HTML_TAG_BYTES {
            return None;
        }
        match bytes[i] {
            b'>' => return Some(i + 1),
            b'/' if bytes.get(i + 1) == Some(&b'>') => return Some(i + 2),
            _ => {
                if i == ws_start {
                    return None;
                }
                let attr_start = i;
                if !(bytes[i].is_ascii_alphabetic() || matches!(bytes[i], b'_' | b':')) {
                    return None;
                }
                i += 1;
                while i < bytes.len()
                    && i - attr_start <= MAX_ATTR_NAME_BYTES
                    && (is_tag_name_byte(bytes[i]) || bytes[i] == b'.')
                {
                    i += 1;
                }
                if i - attr_start > MAX_ATTR_NAME_BYTES || bytes.get(i) != Some(&b'=') {
                    return None;
                }
                i += 1;
                if i >= bytes.len() {
                    return None;
                }
                match bytes[i] {
                    quote @ (b'"' | b'\'') => {
                        i += 1;
                        while i < bytes.len() && bytes[i] != quote {
                            if bytes[i] == b'<' || i - start > MAX_HTML_TAG_BYTES {
                                return None;
                            }
                            i += 1;
                        }
                        if i >= bytes.len() {
                            return None;
                        }
                        i += 1;
                    }
                    _ => {
                        let value_start = i;
                        while i < bytes.len()
                            && i - start <= MAX_HTML_TAG_BYTES
                            && !is_html_whitespace(bytes[i])
                            && bytes[i] != b'>'
                            && bytes[i] != b'<'
                        {
                            if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'>') {
                                break;
                            }
                            i += 1;
                        }
                        if i == value_start || i - start > MAX_HTML_TAG_BYTES {
                            return None;
                        }
                    }
                }
            }
        }
    }
}

fn decode_html_entities(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut index = 0usize;
    while index < input.len() {
        if input.as_bytes()[index] == b'&'
            && let Some((decoded, consumed)) = decode_entity(&input[index..])
        {
            out.push(decoded);
            index += consumed;
            continue;
        }
        let ch = input[index..].chars().next().expect("valid char boundary");
        out.push(ch);
        index += ch.len_utf8();
    }
    out
}

fn decode_entity(rest: &str) -> Option<(char, usize)> {
    let semicolon = rest[1..].find(';')? + 1;
    if semicolon > 16 {
        return None;
    }
    let name = &rest[1..semicolon];
    let code = match name {
        "amp" => return Some(('&', semicolon + 1)),
        "lt" => return Some(('<', semicolon + 1)),
        "gt" => return Some(('>', semicolon + 1)),
        "quot" => return Some(('"', semicolon + 1)),
        "apos" => return Some(('\'', semicolon + 1)),
        "nbsp" => return Some(('\u{00a0}', semicolon + 1)),
        _ if name.starts_with("#x") || name.starts_with("#X") => {
            u32::from_str_radix(&name[2..], 16).ok()?
        }
        _ if name.starts_with('#') => name[1..].parse::<u32>().ok()?,
        _ => return None,
    };
    let ch = char::from_u32(code).filter(|ch| !ch.is_control())?;
    Some((ch, semicolon + 1))
}

fn clean_optional_text(raw: Option<&str>) -> Option<String> {
    let raw = raw?.trim();
    if raw.is_empty() {
        return None;
    }
    let cleaned = clean_api_text(raw);
    let trimmed = cleaned.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

fn sanitize_cover(raw: Option<&str>) -> Option<String> {
    let raw = raw?.trim();
    if raw.is_empty() {
        return None;
    }
    let candidate = if let Some(rest) = raw.strip_prefix("//") {
        format!("https://{rest}")
    } else {
        raw.to_string()
    };
    let mut url = Url::parse(&candidate).ok()?;
    match url.scheme() {
        "https" => {}
        "http" => {
            url.set_scheme("https").ok()?;
        }
        _ => return None,
    }
    if !url.username().is_empty() || url.password().is_some() || url.port().is_some() {
        return None;
    }
    let host = url.host_str()?.to_ascii_lowercase();
    if host.len() <= ".hdslb.com".len() || !host.ends_with(".hdslb.com") {
        return None;
    }
    Some(url.to_string())
}

fn parse_folder_id(entry: &Value) -> Option<u64> {
    entry
        .get("id")
        .and_then(Value::as_u64)
        .filter(|id| *id > 0)
        .or_else(|| {
            entry
                .get("fid")
                .and_then(Value::as_u64)
                .filter(|id| *id > 0)
        })
}

fn json_u64(value: Option<&Value>) -> Option<u64> {
    match value? {
        Value::Number(number) => number.as_u64(),
        Value::String(text) => text.trim().parse::<u64>().ok(),
        _ => None,
    }
}

fn parse_duration(value: Option<&Value>) -> u64 {
    match value {
        Some(Value::Number(number)) => number
            .as_u64()
            .or_else(|| {
                number
                    .as_f64()
                    .filter(|secs| secs.is_finite() && *secs >= 0.0)
                    .map(|secs| secs.round() as u64)
            })
            .unwrap_or(0),
        Some(Value::String(text)) => parse_duration_text(text),
        _ => 0,
    }
}

fn parse_duration_text(text: &str) -> u64 {
    let text = text.trim();
    if text.is_empty() {
        return 0;
    }
    if text.contains(':') {
        let mut total = 0u64;
        for part in text.split(':') {
            let Ok(n) = part.trim().parse::<u64>() else {
                return 0;
            };
            total = total.saturating_mul(60).saturating_add(n);
        }
        total
    } else {
        text.parse::<u64>().unwrap_or(0)
    }
}

fn first_positive_i64(value: &Value, keys: &[&str]) -> Option<i64> {
    keys.iter().find_map(|key| {
        value
            .get(*key)
            .and_then(Value::as_i64)
            .filter(|number| *number > 0)
    })
}

pub(crate) fn parse_favorite_folders(v: &Value) -> AppResult<Vec<FavoriteFolder>> {
    check_code_zero("favorites/folders", v)?;
    let data = v
        .get("data")
        .filter(|data| data.is_object())
        .ok_or_else(data_anomaly_error)?;
    let entries = match data.get("list") {
        Some(Value::Array(entries)) => entries.as_slice(),
        None | Some(Value::Null) => &[],
        _ => return Err(data_anomaly_error()),
    };
    let mut folders = Vec::new();
    for entry in entries {
        let Some(id) = parse_folder_id(entry) else {
            continue;
        };
        let title = entry
            .get("title")
            .and_then(Value::as_str)
            .map(clean_api_text)
            .unwrap_or_default();
        let media_count = entry
            .get("media_count")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let is_private = entry
            .get("attr")
            .and_then(Value::as_i64)
            .map(|attr| (attr & 1) != 0)
            .unwrap_or(false);
        let cover = sanitize_cover(entry.get("cover").and_then(Value::as_str));
        folders.push(FavoriteFolder {
            id,
            title,
            media_count,
            is_private,
            cover,
        });
    }
    Ok(folders)
}

fn parse_favorite_item(row: &Value) -> Option<CollectionVideoItem> {
    let bvid = row
        .get("bvid")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|bvid| is_valid_bvid(bvid))?;
    let title = row
        .get("title")
        .and_then(Value::as_str)
        .map(clean_api_text)
        .map(|title| title.trim().to_string())
        .filter(|title| !title.is_empty())
        .unwrap_or_else(|| bvid.to_string());
    let cover = sanitize_cover(row.get("cover").and_then(Value::as_str));
    let duration_secs = parse_duration(row.get("duration"));
    let uploader = clean_optional_text(row.pointer("/upper/name").and_then(Value::as_str));
    let play = json_u64(row.pointer("/cnt_info/play"));
    let timestamp = first_positive_i64(row, &["fav_time", "ctime"]);
    Some(CollectionVideoItem {
        bvid: bvid.to_string(),
        title,
        cover,
        duration_secs,
        uploader,
        play,
        timestamp,
    })
}

pub(crate) fn parse_favorite_page(v: &Value, pn: u32) -> AppResult<FavoritePage> {
    check_code_zero("favorites/videos", v)?;
    let data = v
        .get("data")
        .filter(|data| data.is_object())
        .ok_or_else(data_anomaly_error)?;
    let folder_total = data
        .pointer("/info/media_count")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let api_has_more = data
        .get("has_more")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let limit_reached = api_has_more && pn >= MAX_FAVORITES_PAGE;
    let has_more = api_has_more && pn < MAX_FAVORITES_PAGE;
    let rows = match data.get("medias") {
        Some(Value::Array(rows)) => rows.as_slice(),
        None | Some(Value::Null) => &[],
        _ => return Err(data_anomaly_error()),
    };
    let mut items = Vec::new();
    let mut skipped_count = 0u64;
    for row in rows {
        match parse_favorite_item(row) {
            Some(item) => items.push(item),
            None => skipped_count += 1,
        }
    }
    Ok(FavoritePage {
        items,
        folder_total,
        has_more,
        limit_reached,
        skipped_count,
    })
}

fn unsigned_request_rejected(value: &Value) -> bool {
    matches!(value.get("code").and_then(Value::as_i64), Some(-403 | -352))
}

async fn fetch_fresh_wbi_keys(
    client: &reqwest::Client,
    base_url: &str,
    cookie_header: Option<&str>,
) -> Option<WbiKeys> {
    fetch_nav_at(client, base_url, cookie_header)
        .await
        .ok()
        .and_then(|nav| nav.keys)
}

pub(crate) async fn fetch_favorite_folders_at(
    client: &reqwest::Client,
    base_url: &str,
    keys: Option<&WbiKeys>,
    mid: u64,
    cookie_header: Option<&str>,
) -> AppResult<Vec<FavoriteFolder>> {
    let params = vec![("up_mid".to_string(), mid.to_string())];
    let mut keys = keys.cloned();
    let mut retried_with_fresh_keys = false;
    loop {
        let query = match keys.as_ref() {
            Some(keys) => wbi::signed_query(keys, &params),
            None => wbi::query_string(&params),
        };
        let url = format!("{}?{}", api_url(base_url, FAVORITES_FOLDERS_PATH), query);
        let response = get_text(client, &url, cookie_header, "favorites/folders").await?;
        let value = parse_response_value("favorites/folders", &response, false)?;
        if !retried_with_fresh_keys && unsigned_request_rejected(&value) {
            retried_with_fresh_keys = true;
            if let Some(fresh) = fetch_fresh_wbi_keys(client, base_url, cookie_header).await {
                keys = Some(fresh);
                continue;
            }
        }
        validate_api_value("favorites/folders", &response, &value, false)?;
        return parse_favorite_folders(&value);
    }
}

pub(crate) async fn fetch_favorite_videos_at(
    client: &reqwest::Client,
    base_url: &str,
    keys: Option<&WbiKeys>,
    query: &FavoriteQuery,
    cookie_header: Option<&str>,
) -> AppResult<FavoritePage> {
    let params = favorite_video_params(query);
    let mut keys = keys.cloned();
    let mut retried_with_fresh_keys = false;
    loop {
        let query_string = match keys.as_ref() {
            Some(keys) => wbi::signed_query(keys, &params),
            None => wbi::query_string(&params),
        };
        let url = format!(
            "{}?{}",
            api_url(base_url, FAVORITES_VIDEOS_PATH),
            query_string
        );
        let response = get_text(client, &url, cookie_header, "favorites/videos").await?;
        let value = parse_response_value("favorites/videos", &response, false)?;
        if !retried_with_fresh_keys && unsigned_request_rejected(&value) {
            retried_with_fresh_keys = true;
            if let Some(fresh) = fetch_fresh_wbi_keys(client, base_url, cookie_header).await {
                keys = Some(fresh);
                continue;
            }
        }
        validate_api_value("favorites/videos", &response, &value, false)?;
        return parse_favorite_page(&value, query.pn);
    }
}

fn watch_later_unavailable(row: &Value) -> bool {
    match row.get("state") {
        None | Some(Value::Null) => false,
        Some(state) => {
            let code = state.as_i64().or_else(|| {
                state
                    .as_str()
                    .and_then(|text| text.trim().parse::<i64>().ok())
            });
            code.is_some_and(|code| code != 0)
        }
    }
}

fn parse_watch_later_item(row: &Value) -> Option<CollectionVideoItem> {
    if watch_later_unavailable(row) {
        return None;
    }
    let bvid = row
        .get("bvid")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|bvid| is_valid_bvid(bvid))?;
    let title = row
        .get("title")
        .and_then(Value::as_str)
        .map(clean_api_text)
        .map(|title| title.trim().to_string())
        .filter(|title| !title.is_empty())
        .unwrap_or_else(|| bvid.to_string());
    let cover = sanitize_cover(row.get("pic").and_then(Value::as_str));
    let duration_secs = parse_duration(row.get("duration"));
    let uploader = clean_optional_text(row.pointer("/owner/name").and_then(Value::as_str));
    let play = json_u64(row.pointer("/stat/view"));
    let timestamp = first_positive_i64(row, &["add_at", "ctime"]);
    Some(CollectionVideoItem {
        bvid: bvid.to_string(),
        title,
        cover,
        duration_secs,
        uploader,
        play,
        timestamp,
    })
}

pub(crate) fn parse_watch_later(v: &Value) -> AppResult<WatchLaterPage> {
    check_code_zero("watchlater", v)?;
    let data = v
        .get("data")
        .filter(|data| data.is_object())
        .ok_or_else(data_anomaly_error)?;
    let total = data.get("count").and_then(Value::as_u64).unwrap_or(0);
    let rows = match data.get("list") {
        Some(Value::Array(rows)) => rows.as_slice(),
        None | Some(Value::Null) => &[],
        _ => return Err(data_anomaly_error()),
    };
    let mut items = Vec::new();
    let mut skipped_count = 0u64;
    for row in rows {
        match parse_watch_later_item(row) {
            Some(item) => items.push(item),
            None => skipped_count += 1,
        }
    }
    Ok(WatchLaterPage {
        items,
        total,
        skipped_count,
    })
}

pub(crate) async fn fetch_watch_later_at(
    client: &reqwest::Client,
    base_url: &str,
    cookie_header: Option<&str>,
) -> AppResult<WatchLaterPage> {
    let url = api_url(base_url, WATCH_LATER_PATH);
    let response = get_text(client, &url, cookie_header, "watchlater").await?;
    let value = parse_response_value("watchlater", &response, true)?;
    validate_api_value("watchlater", &response, &value, false)?;
    parse_watch_later(&value)
}

#[cfg(test)]
pub(crate) mod test_support {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc::{Receiver, channel};
    use std::sync::{Arc, Mutex};
    use std::thread::JoinHandle;
    use std::time::{Duration, Instant};

    use tiny_http::{Header, Response, Server};

    pub(crate) struct RecordedRequest {
        pub url: String,
        pub cookie: Option<String>,
        pub referer: Option<String>,
        pub user_agent: Option<String>,
    }

    pub(crate) struct TestServer {
        base: String,
        requests: Mutex<Receiver<RecordedRequest>>,
        handle: Option<JoinHandle<()>>,
        closed: Arc<AtomicBool>,
    }

    impl TestServer {
        pub(crate) fn start(responses: Vec<(u16, String)>) -> Self {
            let server = Server::http("127.0.0.1:0").expect("bind test server");
            let addr = server.server_addr().to_ip().expect("ip address");
            let (tx, rx) = channel();
            let closed = Arc::new(AtomicBool::new(false));
            let closed_in = Arc::clone(&closed);
            let handle = std::thread::spawn(move || {
                for (status, body) in responses {
                    let deadline = Instant::now() + Duration::from_secs(10);
                    let request = loop {
                        if closed_in.load(Ordering::Acquire) {
                            break None;
                        }
                        match server.recv_timeout(Duration::from_millis(50)) {
                            Ok(Some(request)) => break Some(request),
                            Ok(None) if Instant::now() < deadline => {}
                            Ok(None) | Err(_) => break None,
                        }
                    };
                    let Some(request) = request else {
                        break;
                    };
                    let header = |name: &'static str| {
                        request
                            .headers()
                            .iter()
                            .find(|header| header.field.equiv(name))
                            .map(|header| header.value.as_str().to_string())
                    };
                    let recorded = RecordedRequest {
                        url: request.url().to_string(),
                        cookie: header("Cookie"),
                        referer: header("Referer"),
                        user_agent: header("User-Agent"),
                    };
                    let mut response = Response::from_string(body).with_status_code(status);
                    if let Ok(content_type) = Header::from_bytes("Content-Type", "application/json")
                    {
                        response.add_header(content_type);
                    }
                    let _ = request.respond(response);
                    let _ = tx.send(recorded);
                }
            });
            Self {
                base: format!("http://{addr}"),
                requests: Mutex::new(rx),
                handle: Some(handle),
                closed,
            }
        }

        pub(crate) fn base_url(&self) -> &str {
            &self.base
        }

        pub(crate) fn next(&self) -> RecordedRequest {
            self.requests
                .lock()
                .expect("test server receiver lock")
                .recv_timeout(Duration::from_secs(5))
                .expect("request recorded")
        }

        /// The next recorded request, or None when none arrives within
        /// `wait`: how a test pins that a path stopped issuing requests.
        pub(crate) fn next_within(&self, wait: Duration) -> Option<RecordedRequest> {
            self.requests
                .lock()
                .expect("test server receiver lock")
                .recv_timeout(wait)
                .ok()
        }
    }

    impl Drop for TestServer {
        fn drop(&mut self) {
            // Stops the handler without waiting out the deadline of an
            // unconsumed scripted response.
            self.closed.store(true, Ordering::Release);
            if let Some(handle) = self.handle.take() {
                let _ = handle.join();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::TestServer;
    use super::*;
    use serde_json::json;
    use std::time::Duration;

    fn keys() -> WbiKeys {
        WbiKeys {
            img_key: "7cd084941338484aae1ad9425b84077c".into(),
            sub_key: "4932caff0ff746eab6f01bf08b70ac45".into(),
        }
    }

    fn nav_json(code: i64, logged_in: bool) -> Value {
        json!({
            "code": code,
            "data": {
                "isLogin": logged_in,
                "mid": 42,
                "uname": "tester",
                "wbi_img": {
                    "img_url": "https://i0.hdslb.com/bfs/wbi/7cd084941338484aae1ad9425b84077c.png",
                    "sub_url": "https://i0.hdslb.com/bfs/wbi/4932caff0ff746eab6f01bf08b70ac45.png"
                }
            }
        })
    }

    #[test]
    fn nav_parses_logged_in_identity_and_keys() {
        let nav = parse_nav_response(&nav_json(0, true)).unwrap();
        assert!(nav.is_login);
        assert_eq!(nav.mid, Some(42));
        assert_eq!(nav.uname.as_deref(), Some("tester"));
        assert_eq!(nav.keys, Some(keys()));
        let login = require_login(nav).unwrap();
        assert_eq!(login.mid, 42);
        assert_eq!(login.keys, Some(keys()));
    }

    #[test]
    fn nav_guest_minus_101_keeps_keys_but_requires_login() {
        let guest = parse_nav_response(&nav_json(-101, false)).unwrap();
        assert!(!guest.is_login);
        assert!(guest.auth_rejected);
        assert_eq!(guest.mid, None);
        assert_eq!(guest.keys, Some(keys()));
        let err = require_login(guest).unwrap_err().to_string();
        assert_eq!(err, "请先登录 B 站");

        let logged_in_but_flag_false = parse_nav_response(&json!({
            "code": 0,
            "data": {"isLogin": false, "mid": 42, "uname": "tester"}
        }))
        .unwrap();
        assert!(!logged_in_but_flag_false.is_login);
        assert!(!logged_in_but_flag_false.auth_rejected);
        let anomaly = require_login(logged_in_but_flag_false).unwrap_err();
        assert_eq!(anomaly.to_string(), "B 站登录状态异常，请稍后重试");
        assert!(
            !is_login_required_error(&anomaly),
            "a malformed code-0 nav payload must not persist the expired marker"
        );

        for mid in [json!(0), Value::Null] {
            let missing_mid = parse_nav_response(&json!({
                "code": 0,
                "data": {"isLogin": true, "mid": mid, "uname": "tester"}
            }))
            .unwrap();
            assert!(
                !missing_mid.is_login,
                "mid {mid} must not count as logged in"
            );
            assert_eq!(missing_mid.mid, None);
            let err = require_login(missing_mid).unwrap_err();
            assert_eq!(err.to_string(), "B 站登录状态异常，请稍后重试");
            assert!(!is_login_required_error(&err));
        }
    }

    #[test]
    fn nav_logged_in_without_keys_still_logs_in_for_unsigned_fallback() {
        let nav = parse_nav_response(&json!({
            "code": 0,
            "data": {"isLogin": true, "mid": 42, "uname": "tester"}
        }))
        .unwrap();
        assert!(nav.is_login);
        let login = require_login(nav).unwrap();
        assert_eq!(login.mid, 42);
        assert_eq!(login.keys, None);
    }

    #[test]
    fn nav_nonzero_code_maps_to_chinese_copy() {
        let err = parse_nav_response(&json!({"code": -412, "message": "blocked"}))
            .unwrap_err()
            .to_string();
        assert_eq!(err, api_code_error(-412).to_string());
    }

    #[test]
    fn query_validation_rejects_bad_inputs_and_normalizes_order_and_keyword() {
        assert!(validate_favorite_query(0, 1, None, None).is_err());
        assert!(validate_favorite_query(1, 0, None, None).is_err());
        assert!(validate_favorite_query(1, MAX_FAVORITES_PAGE + 1, None, None).is_err());
        assert!(validate_favorite_query(1, 1, Some("pubtime"), None).is_err());
        assert!(
            validate_favorite_query(1, 1, None, Some(&"字".repeat(MAX_KEYWORD_CHARS + 1))).is_err()
        );
        assert!(validate_favorite_query(1, 1, None, Some("bad\nkeyword")).is_err());

        let default = validate_favorite_query(1, 1, None, None).unwrap();
        assert_eq!(default.order, FavoriteOrder::Mtime);
        assert_eq!(default.keyword, "");
        let view = validate_favorite_query(
            9,
            MAX_FAVORITES_PAGE,
            Some(" View "),
            Some(&format!("  {}  ", "字".repeat(MAX_KEYWORD_CHARS))),
        )
        .unwrap();
        assert_eq!(view.order, FavoriteOrder::View);
        assert_eq!(view.keyword.chars().count(), MAX_KEYWORD_CHARS);
        assert_eq!(view.media_id, 9);
        assert_eq!(view.pn, MAX_FAVORITES_PAGE);
    }

    #[test]
    fn favorite_params_cover_every_signed_field() {
        let query = validate_favorite_query(123, 2, Some("view"), Some(" 猫 ")).unwrap();
        let params = favorite_video_params(&query);
        let map: std::collections::HashMap<_, _> = params.into_iter().collect();
        assert_eq!(map.get("media_id").map(String::as_str), Some("123"));
        assert_eq!(map.get("pn").map(String::as_str), Some("2"));
        assert_eq!(map.get("ps").map(String::as_str), Some("20"));
        assert_eq!(map.get("order").map(String::as_str), Some("view"));
        assert_eq!(map.get("type").map(String::as_str), Some("0"));
        assert_eq!(map.get("tid").map(String::as_str), Some("0"));
        assert_eq!(map.get("platform").map(String::as_str), Some("web"));
        assert_eq!(map.get("keyword").map(String::as_str), Some("猫"));

        let no_keyword = favorite_video_params(&validate_favorite_query(1, 1, None, None).unwrap());
        assert!(!no_keyword.iter().any(|(key, _)| key == "keyword"));
    }

    #[test]
    fn parses_folders_with_id_fallback_private_bit_and_cover_allowlist() {
        let body = json!({
            "code": 0,
            "data": {
                "list": [
                    {
                        "id": 10, "fid": 99, "title": "收藏 &amp; 夹", "media_count": 7, "attr": 1,
                        "cover": "http://i0.hdslb.com/bfs/a.jpg"
                    },
                    {
                        "fid": 20, "title": "fallback", "media_count": 2, "attr": 2,
                        "cover": "https://evil.example/a.jpg"
                    },
                    {"id": 30, "title": "bit0-and-bit1", "attr": 3},
                    {"fid": 0, "title": "no id"},
                    {"id": 40, "title": "empty cover", "attr": 0, "cover": ""}
                ]
            }
        });
        let folders = parse_favorite_folders(&body).unwrap();
        assert_eq!(folders.len(), 4);
        assert_eq!(folders[0].id, 10);
        assert_eq!(folders[0].title, "收藏 & 夹");
        assert_eq!(folders[0].media_count, 7);
        assert!(folders[0].is_private);
        assert_eq!(
            folders[0].cover.as_deref(),
            Some("https://i0.hdslb.com/bfs/a.jpg")
        );
        assert_eq!(folders[1].id, 20);
        assert!(
            !folders[1].is_private,
            "bit 1 alone is not the private flag"
        );
        assert_eq!(folders[1].cover, None);
        assert!(folders[2].is_private);
        assert_eq!(folders[3].id, 40);
        assert_eq!(folders[3].cover, None);

        assert_eq!(
            parse_favorite_folders(&json!({"code": 0, "data": {}}))
                .unwrap()
                .len(),
            0
        );
        assert_eq!(
            parse_favorite_folders(&json!({"code": 0, "data": {"list": null}}))
                .unwrap()
                .len(),
            0
        );
        assert!(
            parse_favorite_folders(&json!({"code": -403, "message": "no"}))
                .unwrap_err()
                .to_string()
                .contains("无权访问")
        );
    }

    #[test]
    fn parse_favorite_page_normalizes_rows_and_counts_skipped() {
        let body = json!({
            "code": 0,
            "data": {
                "info": {"title": "folder", "media_count": 50},
                "has_more": true,
                "medias": [
                    {
                        "bvid": "BV1xx411c7mD",
                        "title": "<em class=\"keyword\">猫</em> &amp; 狗",
                        "cover": "//i0.hdslb.com/bfs/a.jpg",
                        "duration": 312,
                        "upper": {"name": "<em>UP</em>"},
                        "cnt_info": {"play": 99},
                        "fav_time": 1700,
                        "ctime": 1600
                    },
                    {
                        "bvid": "BV1xx411c7mE",
                        "title": "",
                        "cover": "https://evil.example/a.jpg",
                        "duration": "05:12",
                        "upper": {"name": "  "},
                        "fav_time": 0,
                        "ctime": 1500
                    },
                    {"bvid": "bad", "title": "invalid"},
                    {"bvid": "", "title": "audio row"}
                ]
            }
        });
        let page = parse_favorite_page(&body, 1).unwrap();
        assert_eq!(page.folder_total, 50);
        assert!(page.has_more);
        assert!(!page.limit_reached);
        assert_eq!(page.skipped_count, 2);
        assert_eq!(page.items.len(), 2);
        let first = &page.items[0];
        assert_eq!(first.bvid, "BV1xx411c7mD");
        assert_eq!(first.title, "猫 & 狗");
        assert_eq!(
            first.cover.as_deref(),
            Some("https://i0.hdslb.com/bfs/a.jpg")
        );
        assert_eq!(first.duration_secs, 312);
        assert_eq!(first.uploader.as_deref(), Some("UP"));
        assert_eq!(first.play, Some(99));
        assert_eq!(first.timestamp, Some(1700));
        let second = &page.items[1];
        assert_eq!(second.title, "BV1xx411c7mE");
        assert_eq!(second.cover, None);
        assert_eq!(second.duration_secs, 312);
        assert_eq!(second.uploader, None);
        assert_eq!(second.play, None);
        assert_eq!(second.timestamp, Some(1500));
    }

    #[test]
    fn parse_favorite_page_handles_null_medias_and_page_cap() {
        let null_page = parse_favorite_page(
            &json!({"code": 0, "data": {"info": {"media_count": 10}, "has_more": false, "medias": null}}),
            1,
        )
        .unwrap();
        assert!(null_page.items.is_empty());
        assert_eq!(null_page.skipped_count, 0);
        assert!(!null_page.has_more);

        let at_99 = parse_favorite_page(
            &json!({"code": 0, "data": {"info": {"media_count": 10}, "has_more": true, "medias": []}}),
            99,
        )
        .unwrap();
        assert!(at_99.has_more);
        assert!(!at_99.limit_reached);

        let at_100 = parse_favorite_page(
            &json!({"code": 0, "data": {"info": {"media_count": 10}, "has_more": true, "medias": []}}),
            100,
        )
        .unwrap();
        assert!(!at_100.has_more);
        assert!(at_100.limit_reached);
    }

    #[test]
    fn parse_watch_later_filters_unavailable_rows_and_normalizes() {
        let body = json!({
            "code": 0,
            "data": {
                "count": 10,
                "list": [
                    {
                        "bvid": "BV1xx411c7mD",
                        "title": "<em class=\"keyword\">猫</em> &amp; 狗",
                        "pic": "//i0.hdslb.com/bfs/a.jpg",
                        "duration": 120,
                        "owner": {"name": "UP"},
                        "state": 0,
                        "stat": {"view": 9},
                        "add_at": 1700
                    },
                    {
                        "bvid": "BV1xx411c7mE",
                        "title": "plain",
                        "pic": "https://evil.example/a.jpg",
                        "duration": "05:12",
                        "owner": {"name": ""},
                        "ctime": 1600
                    },
                    {"bvid": "BV1xx411c7mF", "title": "gone", "state": -1},
                    {"bvid": "BV1xx411c7mG", "title": "gone", "state": 1},
                    {"bvid": "bad", "title": "bad id"},
                    {"bvid": "BV1xx411c7mH", "title": "null state", "state": null},
                    {"bvid": "BV1xx411c7mJ", "title": "string zero", "state": "0"},
                    {"bvid": "BV1xx411c7mK", "title": "string one", "state": "1"}
                ]
            }
        });
        let page = parse_watch_later(&body).unwrap();
        assert_eq!(page.total, 10);
        assert_eq!(page.skipped_count, 4);
        assert_eq!(page.items.len(), 4);
        let first = &page.items[0];
        assert_eq!(first.title, "猫 & 狗");
        assert_eq!(
            first.cover.as_deref(),
            Some("https://i0.hdslb.com/bfs/a.jpg")
        );
        assert_eq!(first.duration_secs, 120);
        assert_eq!(first.uploader.as_deref(), Some("UP"));
        assert_eq!(first.play, Some(9));
        assert_eq!(first.timestamp, Some(1700));
        let second = &page.items[1];
        assert_eq!(second.cover, None);
        assert_eq!(second.duration_secs, 312);
        assert_eq!(second.uploader, None);
        assert_eq!(second.timestamp, Some(1600));
        assert_eq!(page.items[2].bvid, "BV1xx411c7mH");
        assert_eq!(page.items[2].timestamp, None);
        assert_eq!(page.items[3].bvid, "BV1xx411c7mJ");
    }

    #[test]
    fn watch_later_query_validation_normalizes_order_and_keyword() {
        assert!(validate_watch_later_query(Some("pubtime"), None).is_err());
        assert!(
            validate_watch_later_query(None, Some(&"字".repeat(MAX_KEYWORD_CHARS + 1))).is_err()
        );
        assert!(validate_watch_later_query(None, Some("bad\nkeyword")).is_err());

        let default = validate_watch_later_query(None, None).unwrap();
        assert_eq!(default.order, FavoriteOrder::Mtime);
        assert_eq!(default.keyword, "");
        let view = validate_watch_later_query(Some(" View "), Some(" 猫 ")).unwrap();
        assert_eq!(view.order, FavoriteOrder::View);
        assert_eq!(view.keyword, "猫");
    }

    #[test]
    fn watch_later_query_filters_title_and_uploader_then_sorts() {
        let body = json!({
            "code": 0,
            "data": {
                "count": 4,
                "list": [
                    {
                        "bvid": "BV1xx411c7mD", "title": "猫 日常", "owner": {"name": "UP甲"},
                        "state": 0, "stat": {"view": 5}, "add_at": 100
                    },
                    {
                        "bvid": "BV1xx411c7mF", "title": "Cat 合集", "owner": {"name": "UP乙"},
                        "state": 0, "stat": {"view": 99}, "add_at": 200
                    },
                    {
                        "bvid": "BV1xx411c7mH", "title": "CAT 无数据", "owner": {"name": "UP丙"},
                        "state": 0
                    },
                    {
                        "bvid": "BV1xx411c7mE", "title": "Dog 训练", "owner": {"name": "CatUp"},
                        "state": 0, "stat": {"view": 20}, "add_at": 300
                    },
                    {"bvid": "BV1xx411c7mG", "title": "gone", "state": -1}
                ]
            }
        });
        let page = parse_watch_later(&body).unwrap();
        assert_eq!((page.total, page.skipped_count), (4, 1));

        fn bvids(result: &WatchLaterPage) -> Vec<&str> {
            result.items.iter().map(|item| item.bvid.as_str()).collect()
        }

        let by_view = apply_watch_later_query(
            page.clone(),
            &validate_watch_later_query(Some("view"), Some("cat")).unwrap(),
        );
        assert_eq!(
            bvids(&by_view),
            vec!["BV1xx411c7mF", "BV1xx411c7mE", "BV1xx411c7mH"]
        );
        assert_eq!((by_view.total, by_view.skipped_count), (4, 1));

        let by_mtime = apply_watch_later_query(
            page.clone(),
            &validate_watch_later_query(Some("mtime"), Some("cat")).unwrap(),
        );
        assert_eq!(
            bvids(&by_mtime),
            vec!["BV1xx411c7mE", "BV1xx411c7mF", "BV1xx411c7mH"]
        );

        let by_title = apply_watch_later_query(
            page.clone(),
            &validate_watch_later_query(None, Some("猫")).unwrap(),
        );
        assert_eq!(bvids(&by_title), vec!["BV1xx411c7mD"]);

        let all = apply_watch_later_query(
            page.clone(),
            &validate_watch_later_query(Some("mtime"), None).unwrap(),
        );
        assert_eq!(
            bvids(&all),
            vec![
                "BV1xx411c7mE",
                "BV1xx411c7mF",
                "BV1xx411c7mD",
                "BV1xx411c7mH"
            ]
        );

        let none = apply_watch_later_query(
            page,
            &validate_watch_later_query(None, Some("不存在")).unwrap(),
        );
        assert!(none.items.is_empty());
        assert_eq!(none.total, 4);
    }

    #[test]
    fn watch_later_query_matches_unicode_case_folds() {
        let body = json!({
            "code": 0,
            "data": {
                "count": 2,
                "list": [
                    {
                        "bvid": "BV1xx411c7mD", "title": "ΟΔΟΣ", "owner": {"name": "Straße"},
                        "state": 0
                    },
                    {
                        "bvid": "BV1xx411c7mE", "title": "other", "owner": {"name": "UP"},
                        "state": 0
                    }
                ]
            }
        });
        let page = parse_watch_later(&body).unwrap();
        for keyword in ["Σ", "σ", "ς", "STRASSE", "straße"] {
            let filtered = apply_watch_later_query(
                page.clone(),
                &validate_watch_later_query(None, Some(keyword)).unwrap(),
            );
            let ids: Vec<&str> = filtered
                .items
                .iter()
                .map(|item| item.bvid.as_str())
                .collect();
            assert_eq!(
                ids,
                vec!["BV1xx411c7mD"],
                "keyword {keyword} should match across case folds"
            );
        }
    }

    #[test]
    fn json_or_jsonp_parser_accepts_json_and_single_jsonp_wrapper() {
        let plain = parse_json_or_jsonp(r#"{"code":0}"#, true).unwrap();
        assert_eq!(plain["code"], 0);
        let wrapped =
            parse_json_or_jsonp(" jsonp({\"code\":0,\"data\":{\"title\":\"a)b\"}}); ", true)
                .unwrap();
        assert_eq!(wrapped["data"]["title"], "a)b");
        assert!(parse_json_or_jsonp("jsonp({\"code\":0})", false).is_err());
        assert!(parse_json_or_jsonp("1bad({\"code\":0})", true).is_err());
        assert!(parse_json_or_jsonp("jsonp({\"code\":0}) trailing", true).is_err());
        assert!(parse_json_or_jsonp("not json", true).is_err());
    }

    #[test]
    fn login_required_helper_recognizes_only_login_error() {
        assert!(is_login_required_error(&login_required_error()));
        assert!(is_login_required_error(&api_code_error(-101)));
        assert!(!is_login_required_error(&api_code_error(-403)));
        assert!(!is_login_required_error(&api_code_error(-412)));
        let wire = serde_json::to_value(login_required_error()).unwrap();
        assert_eq!(wire["kind"], "auth_expired");
        assert_eq!(wire["message"], LOGIN_REQUIRED_MESSAGE);
    }

    #[test]
    fn error_mapping_has_expected_chinese_copy() {
        assert_eq!(api_code_error(-101).to_string(), "请先登录 B 站");
        assert!(api_code_error(-403).to_string().contains("系统时间"));
        assert!(api_code_error(-403).to_string().contains("无权访问"));
        assert!(api_code_error(-404).to_string().contains("收藏夹不存在"));
        for code in [-352, -412] {
            assert!(api_code_error(code).to_string().contains("风控"));
        }
        assert!(api_code_error(-509).to_string().contains("频繁"));
        assert!(api_code_error(-1).to_string().contains("暂时不可用"));
    }

    #[test]
    fn clean_api_text_decodes_then_strips_markup_tags() {
        let raw = "<em class=\"keyword\">猫</em> &amp; 狗 &quot;A&quot; &#39;B&#39; &#x1F600; &lt;script&gt;alert(1)&lt;/script&gt; <em>fox</em> a < b &amp;lt;";
        assert_eq!(
            clean_api_text(raw),
            "猫 & 狗 \"A\" 'B' 😀 alert(1) fox a < b &lt;"
        );
        assert_eq!(clean_api_text("no tags"), "no tags");
        let long_tag = format!("<em data-x=\"{}\">猫</em>", "x".repeat(300));
        assert_eq!(clean_api_text(&long_tag), "猫");
    }

    #[test]
    fn clean_api_text_preserves_literal_angle_bracket_text() {
        assert_eq!(clean_api_text("A < B and C > D"), "A < B and C > D");
        assert_eq!(clean_api_text("A <B and C > D"), "A <B and C > D");
        assert_eq!(clean_api_text("x <b and later> y"), "x <b and later> y");
        assert_eq!(clean_api_text("a < b > c"), "a < b > c");
        assert_eq!(clean_api_text("Part <3> 猫"), "Part <3> 猫");
        assert_eq!(clean_api_text("Part &lt;3&gt; 猫"), "Part <3> 猫");
        assert_eq!(clean_api_text("<1> <-x> <_x> <:x>"), "<1> <-x> <_x> <:x>");
        assert_eq!(
            clean_api_text("<em class=\"keyword\">猫</em> <span>狗</span> <br/> <b>fox</b>"),
            "猫 狗  fox"
        );
    }

    #[test]
    fn json_u64_accepts_numbers_and_numeric_strings() {
        assert_eq!(json_u64(Some(&json!(123))), Some(123));
        assert_eq!(json_u64(Some(&json!(" 456 "))), Some(456));
        assert_eq!(json_u64(Some(&json!(-1))), None);
        assert_eq!(json_u64(Some(&json!("bad"))), None);
        assert_eq!(json_u64(None), None);
    }

    #[test]
    fn sanitize_cover_enforces_csp_host_allowlist() {
        assert_eq!(
            sanitize_cover(Some("http://i0.hdslb.com/a.jpg")).as_deref(),
            Some("https://i0.hdslb.com/a.jpg")
        );
        assert_eq!(
            sanitize_cover(Some("//i0.hdslb.com/a.jpg")).as_deref(),
            Some("https://i0.hdslb.com/a.jpg")
        );
        assert_eq!(
            sanitize_cover(Some("https://I0.HDSLB.COM/a.jpg")).as_deref(),
            Some("https://i0.hdslb.com/a.jpg")
        );
        for bad in [
            None,
            Some(""),
            Some("   "),
            Some("https://hdslb.com/a.jpg"),
            Some("https://evil.example/a.jpg"),
            Some("https://not-hdslb.com/a.jpg"),
            Some("javascript:alert(1)"),
            Some("data:image/png;base64,AAAA"),
            Some("https://user@i0.hdslb.com/a.jpg"),
            Some("https://i0.hdslb.com:8443/a.jpg"),
        ] {
            assert_eq!(sanitize_cover(bad), None, "must reject {bad:?}");
        }
    }

    #[tokio::test]
    async fn fetch_nav_sends_cookie_and_parses_logged_in_payload() {
        let server = TestServer::start(vec![(200, nav_json(0, true).to_string())]);
        let client = crate::test_http_client();
        let nav = fetch_nav_at(&client, server.base_url(), Some("SESSDATA=secret"))
            .await
            .unwrap();
        assert!(nav.is_login);
        assert_eq!(nav.mid, Some(42));
        assert_eq!(nav.keys, Some(keys()));
        let request = server.next();
        assert_eq!(request.url, NAV_PATH);
        assert_eq!(request.cookie.as_deref(), Some("SESSDATA=secret"));
        assert_eq!(request.referer.as_deref(), Some(REFERER));
        assert_eq!(
            request.user_agent.as_deref(),
            Some(crate::bilibili_view::USER_AGENT)
        );
    }

    #[tokio::test]
    async fn fetch_nav_guest_minus_101_returns_context_with_keys_but_logged_out() {
        let server = TestServer::start(vec![(200, nav_json(-101, false).to_string())]);
        let client = crate::test_http_client();
        let nav = fetch_nav_at(&client, server.base_url(), Some("SESSDATA=expired"))
            .await
            .unwrap();
        assert!(!nav.is_login);
        assert_eq!(nav.mid, None);
        assert_eq!(nav.keys, Some(keys()));
        assert_eq!(require_login(nav).unwrap_err().to_string(), "请先登录 B 站");
        let request = server.next();
        assert_eq!(request.url, NAV_PATH);
        assert_eq!(request.cookie.as_deref(), Some("SESSDATA=expired"));
    }

    #[tokio::test]
    async fn fetch_folders_without_keys_falls_back_to_unsigned_query() {
        let server = TestServer::start(vec![(
            200,
            json!({"code": 0, "data": {"list": [{"id": 9, "title": "fav", "attr": 0}]}})
                .to_string(),
        )]);
        let client = crate::test_http_client();
        let folders = fetch_favorite_folders_at(
            &client,
            server.base_url(),
            None,
            42,
            Some("SESSDATA=secret"),
        )
        .await
        .unwrap();
        assert_eq!(folders.len(), 1);
        let request = server.next();
        assert_eq!(request.url, format!("{FAVORITES_FOLDERS_PATH}?up_mid=42"));
        assert!(!request.url.contains("wts="));
        assert!(!request.url.contains("w_rid="));
    }

    #[tokio::test]
    async fn fetch_folders_retries_unsigned_forbidden_with_fresh_keys_once() {
        let server = TestServer::start(vec![
            (
                200,
                json!({"code": -403, "message": "forbidden"}).to_string(),
            ),
            (200, nav_json(0, true).to_string()),
            (
                200,
                json!({"code": 0, "data": {"list": [{"id": 9, "title": "fav", "attr": 0}]}})
                    .to_string(),
            ),
        ]);
        let client = crate::test_http_client();
        let folders = fetch_favorite_folders_at(
            &client,
            server.base_url(),
            None,
            42,
            Some("SESSDATA=secret"),
        )
        .await
        .unwrap();
        assert_eq!(folders.len(), 1);
        assert_eq!(
            server.next().url,
            format!("{FAVORITES_FOLDERS_PATH}?up_mid=42")
        );
        assert_eq!(server.next().url, NAV_PATH);
        let retry = server.next();
        assert!(retry.url.starts_with(FAVORITES_FOLDERS_PATH));
        assert!(retry.url.contains("wts="));
        assert!(retry.url.contains("w_rid="));
    }

    #[tokio::test]
    async fn fetch_folders_retries_signed_forbidden_with_fresh_keys_once() {
        let server = TestServer::start(vec![
            (
                200,
                json!({"code": -403, "message": "forbidden"}).to_string(),
            ),
            (200, nav_json(0, true).to_string()),
            (
                200,
                json!({"code": 0, "data": {"list": [{"id": 9, "title": "fav", "attr": 0}]}})
                    .to_string(),
            ),
        ]);
        let client = crate::test_http_client();
        let folders = fetch_favorite_folders_at(
            &client,
            server.base_url(),
            Some(&keys()),
            42,
            Some("SESSDATA=secret"),
        )
        .await
        .unwrap();
        assert_eq!(folders.len(), 1);
        let first = server.next();
        assert!(first.url.starts_with(FAVORITES_FOLDERS_PATH));
        assert!(first.url.contains("w_rid="));
        assert_eq!(server.next().url, NAV_PATH);
        let retry = server.next();
        assert!(retry.url.starts_with(FAVORITES_FOLDERS_PATH));
        assert!(retry.url.contains("w_rid="));
    }

    #[tokio::test]
    async fn fetch_videos_retries_unsigned_forbidden_with_fresh_keys_once() {
        let server = TestServer::start(vec![
            (
                200,
                json!({"code": -403, "message": "forbidden"}).to_string(),
            ),
            (200, nav_json(0, true).to_string()),
            (
                200,
                json!({
                    "code": 0,
                    "data": {
                        "info": {"media_count": 1},
                        "has_more": false,
                        "medias": [{"bvid": "BV1xx411c7mD", "title": "demo", "duration": 10}]
                    }
                })
                .to_string(),
            ),
        ]);
        let query = validate_favorite_query(123, 1, None, None).unwrap();
        let client = crate::test_http_client();
        let page = fetch_favorite_videos_at(
            &client,
            server.base_url(),
            None,
            &query,
            Some("SESSDATA=secret"),
        )
        .await
        .unwrap();
        assert_eq!(page.items.len(), 1);
        assert!(server.next().url.starts_with(FAVORITES_VIDEOS_PATH));
        assert_eq!(server.next().url, NAV_PATH);
        let retry = server.next();
        assert!(retry.url.starts_with(FAVORITES_VIDEOS_PATH));
        assert!(retry.url.contains("w_rid="));
    }

    fn forbidden_body() -> String {
        json!({"code": -403, "message": "forbidden"}).to_string()
    }

    const FORBIDDEN_COPY: &str = "无权访问该收藏夹，或系统时间不准确，请检查后重试";

    /// Waits long enough for a request the client already sent to be
    /// recorded, short enough not to slow the passing case.
    fn no_more_requests(server: &TestServer, why: &str) {
        assert!(
            server.next_within(Duration::from_millis(100)).is_none(),
            "{why}"
        );
    }

    /// A -403 the one fresh-key retry cannot clear ends as the API error.
    /// The two spare responses exist for a loop that lost its retry bound:
    /// it would consume them, and the fourth recorded request is what pins
    /// the bound.
    #[tokio::test]
    async fn fetch_folders_persistent_forbidden_ends_with_the_api_error_after_one_retry() {
        let server = TestServer::start(vec![
            (200, forbidden_body()),
            (200, nav_json(0, true).to_string()),
            (200, forbidden_body()),
            (200, nav_json(0, true).to_string()),
            (200, forbidden_body()),
        ]);
        let client = crate::test_http_client();
        let err = fetch_favorite_folders_at(
            &client,
            server.base_url(),
            None,
            42,
            Some("SESSDATA=secret"),
        )
        .await
        .unwrap_err();
        assert_eq!(err.to_string(), FORBIDDEN_COPY);
        assert_eq!(
            server.next().url,
            format!("{FAVORITES_FOLDERS_PATH}?up_mid=42")
        );
        assert_eq!(server.next().url, NAV_PATH);
        let retry = server.next();
        assert!(retry.url.starts_with(FAVORITES_FOLDERS_PATH));
        assert!(retry.url.contains("w_rid="));
        no_more_requests(
            &server,
            "a -403 that persists past the fresh-key retry must end as the API error, not loop nav and list",
        );
    }

    /// A failed nav refresh yields no keys: the original -403 is reported as
    /// is and the stale (here: absent) keys are not retried.
    #[tokio::test]
    async fn fetch_folders_forbidden_with_a_failing_nav_reports_the_api_error_without_retry() {
        let server = TestServer::start(vec![
            (200, forbidden_body()),
            (412, "<html>blocked</html>".to_string()),
        ]);
        let client = crate::test_http_client();
        let err = fetch_favorite_folders_at(
            &client,
            server.base_url(),
            None,
            42,
            Some("SESSDATA=secret"),
        )
        .await
        .unwrap_err();
        assert_eq!(err.to_string(), FORBIDDEN_COPY);
        assert_eq!(
            server.next().url,
            format!("{FAVORITES_FOLDERS_PATH}?up_mid=42")
        );
        assert_eq!(server.next().url, NAV_PATH);
        no_more_requests(&server, "without fresh keys there is nothing to retry with");
    }

    #[tokio::test]
    async fn fetch_videos_persistent_forbidden_ends_with_the_api_error_after_one_retry() {
        let server = TestServer::start(vec![
            (200, forbidden_body()),
            (200, nav_json(0, true).to_string()),
            (200, forbidden_body()),
            (200, nav_json(0, true).to_string()),
            (200, forbidden_body()),
        ]);
        let query = validate_favorite_query(123, 1, None, None).unwrap();
        let client = crate::test_http_client();
        let err = fetch_favorite_videos_at(
            &client,
            server.base_url(),
            None,
            &query,
            Some("SESSDATA=secret"),
        )
        .await
        .unwrap_err();
        assert_eq!(err.to_string(), FORBIDDEN_COPY);
        assert!(server.next().url.starts_with(FAVORITES_VIDEOS_PATH));
        assert_eq!(server.next().url, NAV_PATH);
        let retry = server.next();
        assert!(retry.url.starts_with(FAVORITES_VIDEOS_PATH));
        assert!(retry.url.contains("w_rid="));
        no_more_requests(
            &server,
            "a -403 that persists past the fresh-key retry must end as the API error, not loop nav and list",
        );
    }

    #[tokio::test]
    async fn fetch_videos_forbidden_with_a_failing_nav_reports_the_api_error_without_retry() {
        let server = TestServer::start(vec![
            (200, forbidden_body()),
            (412, "<html>blocked</html>".to_string()),
        ]);
        let query = validate_favorite_query(123, 1, None, None).unwrap();
        let client = crate::test_http_client();
        let err = fetch_favorite_videos_at(
            &client,
            server.base_url(),
            None,
            &query,
            Some("SESSDATA=secret"),
        )
        .await
        .unwrap_err();
        assert_eq!(err.to_string(), FORBIDDEN_COPY);
        assert!(server.next().url.starts_with(FAVORITES_VIDEOS_PATH));
        assert_eq!(server.next().url, NAV_PATH);
        no_more_requests(&server, "without fresh keys there is nothing to retry with");
    }

    #[tokio::test]
    async fn fetch_folders_signs_up_mid_with_exact_query_bytes() {
        let server = TestServer::start(vec![(
            200,
            json!({"code": 0, "data": {"list": [{"id": 9, "title": "fav", "media_count": 3, "attr": 0}]}})
                .to_string(),
        )]);
        let client = crate::test_http_client();
        let folders = fetch_favorite_folders_at(
            &client,
            server.base_url(),
            Some(&keys()),
            42,
            Some("SESSDATA=secret"),
        )
        .await
        .unwrap();
        assert_eq!(folders.len(), 1);
        assert_eq!(folders[0].id, 9);
        let request = server.next();
        let (path, raw_query) = request.url.split_once('?').unwrap();
        assert_eq!(path, FAVORITES_FOLDERS_PATH);
        let params = vec![("up_mid".to_string(), "42".to_string())];
        let wts = raw_query
            .split('&')
            .find_map(|part| part.strip_prefix("wts="))
            .expect("wts present");
        let (expected_rid, expected_query) = wbi::signed_query_with_wts(&keys(), &params, wts);
        assert_eq!(raw_query, format!("{expected_query}&w_rid={expected_rid}"));
    }

    #[tokio::test]
    async fn fetch_favorite_videos_sends_signed_query_bytes_and_page() {
        let server = TestServer::start(vec![(
            200,
            json!({
                "code": 0,
                "data": {
                    "info": {"media_count": 1},
                    "has_more": false,
                    "medias": [{"bvid": "BV1xx411c7mD", "title": "demo", "duration": 10}]
                }
            })
            .to_string(),
        )]);
        let query = validate_favorite_query(123, 2, Some("view"), Some(" 猫 & 狗+1 ")).unwrap();
        let client = crate::test_http_client();
        let page = fetch_favorite_videos_at(
            &client,
            server.base_url(),
            Some(&keys()),
            &query,
            Some("SESSDATA=secret"),
        )
        .await
        .unwrap();
        assert_eq!(page.items.len(), 1);
        let request = server.next();
        assert_eq!(request.cookie.as_deref(), Some("SESSDATA=secret"));
        let (path, raw_query) = request.url.split_once('?').unwrap();
        assert_eq!(path, FAVORITES_VIDEOS_PATH);
        assert!(raw_query.contains("keyword=%E7%8C%AB%20%26%20%E7%8B%97%2B1"));
        assert!(raw_query.contains("ps=20"));
        assert!(raw_query.contains("type=0"));
        assert!(raw_query.contains("tid=0"));
        assert!(raw_query.contains("platform=web"));
        let wts = raw_query
            .split('&')
            .find_map(|part| part.strip_prefix("wts="))
            .expect("wts present");
        let params = favorite_video_params(&query);
        let (expected_rid, expected_query) = wbi::signed_query_with_wts(&keys(), &params, wts);
        assert_eq!(raw_query, format!("{expected_query}&w_rid={expected_rid}"));
    }

    #[tokio::test]
    async fn fetch_watch_later_accepts_jsonp_and_sends_no_query_or_jsonp_param() {
        let body = format!(
            "jsonp({});",
            json!({
                "code": 0,
                "data": {
                    "count": 1,
                    "list": [{
                        "bvid": "BV1xx411c7mD",
                        "title": "稍后",
                        "pic": "//i0.hdslb.com/a.jpg",
                        "duration": 61,
                        "owner": {"name": "UP"},
                        "state": 0,
                        "stat": {"view": 5},
                        "add_at": 1700
                    }]
                }
            })
        );
        let server = TestServer::start(vec![(200, body)]);
        let client = crate::test_http_client();
        let page = fetch_watch_later_at(&client, server.base_url(), Some("SESSDATA=secret"))
            .await
            .unwrap();
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.total, 1);
        let request = server.next();
        assert_eq!(request.url, WATCH_LATER_PATH);
        assert!(!request.url.contains("jsonp"));
        assert!(!request.url.contains("w_rid"));
        assert_eq!(request.cookie.as_deref(), Some("SESSDATA=secret"));
    }

    #[tokio::test]
    async fn http_412_non_json_maps_to_risk_error_without_leaking_cookie_in_logs() {
        let server = TestServer::start(vec![(412, "<html>blocked</html>".into())]);
        let client = crate::test_http_client();
        let capture = crate::test_tracing::ThreadLogCapture::new();
        let result =
            fetch_nav_at(&client, server.base_url(), Some("SESSDATA=sentinel-cookie")).await;
        let logs = capture.logs();
        let error = result.unwrap_err().to_string();
        assert_eq!(error, api_code_error(-412).to_string());
        assert!(!error.contains("sentinel-cookie"));
        assert!(!logs.contains("sentinel-cookie"), "logs: {logs}");
        assert!(logs.contains("HTTP 412"), "logs: {logs}");
        let _ = server.next();
    }

    #[tokio::test]
    async fn api_error_code_logs_redacted_message_and_returns_user_copy() {
        let server = TestServer::start(vec![(
            200,
            json!({"code": -403, "message": "private https://example.com/x\nnext"}).to_string(),
        )]);
        let client = crate::test_http_client();
        let capture = crate::test_tracing::ThreadLogCapture::new();
        let result =
            fetch_watch_later_at(&client, server.base_url(), Some("SESSDATA=sentinel-cookie"))
                .await;
        let logs = capture.logs();
        let error = result.unwrap_err().to_string();
        assert_eq!(error, api_code_error(-403).to_string());
        assert!(
            logs.contains("favorites: watchlater code=-403"),
            "logs: {logs}"
        );
        assert!(logs.contains("<url>"), "URL must be redacted: {logs}");
        assert!(!logs.contains("example.com"), "logs: {logs}");
        assert!(logs.contains("\\nnext"), "newline must be escaped: {logs}");
        assert!(!logs.contains("sentinel-cookie"), "logs: {logs}");
        let _ = server.next();
    }

    /// A callsite caches its interest at first registration until another
    /// dispatcher registration rebuilds it. Without a process-wide default
    /// subscriber, a thread with no subscriber of its own answers alone: it
    /// caches `never`, and a capture on another thread then misses its own
    /// warn line. CI hit exactly this: hyper's trace lines were captured
    /// while `favorites: watchlater code=-403` was skipped. The global test
    /// subscriber installed before `main` keeps interest resolved to a live
    /// writer; a busy suite's other live dispatchers can mask a missing
    /// default, so run this test alone to pin it.
    ///
    /// Value: protects=the process-start global trace subscriber in
    /// test_tracing; fails_when=no global default exists before this test
    /// (the sibling's first registration caches never and the warn line is
    /// missing); why_new=main CI failed on this exact skip; seam=none
    #[test]
    fn log_api_error_is_captured_when_another_thread_registers_its_callsite_first() {
        let capture = crate::test_tracing::ThreadLogCapture::new();
        let response = HttpText {
            status: 200,
            body: json!({"code": -403, "message": "denied"}).to_string(),
        };
        let sibling = std::thread::spawn(move || {
            let value: Value = serde_json::from_str(&response.body).unwrap();
            let _ = validate_api_value("watchlater", &response, &value, false);
        });
        sibling.join().unwrap();

        let response = HttpText {
            status: 200,
            body: json!({"code": -403, "message": "denied"}).to_string(),
        };
        let value: Value = serde_json::from_str(&response.body).unwrap();
        let error = validate_api_value("watchlater", &response, &value, false)
            .unwrap_err()
            .to_string();
        assert_eq!(error, api_code_error(-403).to_string());
        let logs = capture.logs();
        assert!(
            logs.contains("favorites: watchlater code=-403"),
            "a sibling thread's first registration must not hide this capture: {logs}"
        );
    }
}
