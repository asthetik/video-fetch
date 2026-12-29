use crate::error::AppResult;
use md5::{Digest, Md5};
use percent_encoding::{AsciiSet, CONTROLS, utf8_percent_encode};
use serde_json::Value;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Same byte set as JS `encodeURIComponent` (keeps A-Za-z0-9 - _ . ! ~ * ' ( )).
const ENCODE_SET: &AsciiSet = &CONTROLS
    .add(b' ')
    .add(b'"')
    .add(b'#')
    .add(b'$')
    .add(b'%')
    .add(b'&')
    .add(b'+')
    .add(b',')
    .add(b'/')
    .add(b':')
    .add(b';')
    .add(b'<')
    .add(b'=')
    .add(b'>')
    .add(b'?')
    .add(b'@')
    .add(b'[')
    .add(b'\\')
    .add(b']')
    .add(b'^')
    .add(b'`')
    .add(b'{')
    .add(b'|')
    .add(b'}');

const MIXIN_TAB: [usize; 64] = [
    46, 47, 18, 2, 53, 8, 23, 32, 15, 50, 10, 31, 58, 3, 45, 35, 27, 43, 5, 49, 33, 9, 42, 19, 29,
    28, 14, 39, 12, 38, 41, 13, 37, 48, 7, 16, 24, 55, 40, 61, 26, 17, 0, 1, 60, 51, 30, 4, 22, 25,
    54, 21, 56, 59, 6, 63, 57, 62, 11, 36, 20, 34, 44, 52,
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WbiKeys {
    pub img_key: String,
    pub sub_key: String,
}

pub fn mixin_key(keys: &WbiKeys) -> String {
    let raw = format!("{}{}", keys.img_key, keys.sub_key);
    MIXIN_TAB
        .iter()
        .filter_map(|&i| raw.as_bytes().get(i))
        .map(|&b| b as char)
        .take(32)
        .collect()
}

fn encode_query_value(value: &str) -> String {
    let encoded = utf8_percent_encode(value, ENCODE_SET).to_string();
    encoded.replace(['!', '\'', '(', ')', '*'], "")
}

fn unix_wts() -> String {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs().to_string())
        .unwrap_or_default()
}

fn render_query(mut pairs: Vec<(String, String)>) -> String {
    pairs.sort_by(|a, b| a.0.cmp(&b.0));
    let mut query = String::new();
    for (k, v) in pairs {
        query.push_str(&k);
        query.push('=');
        query.push_str(&encode_query_value(&v));
        query.push('&');
    }
    if !query.is_empty() {
        query.pop();
    }
    query
}

/// Encoded query without a WBI signature, using the same byte encoding as
/// signed queries (for endpoints that accept unsigned requests when nav has
/// no keys to sign with).
pub fn query_string(params: &[(String, String)]) -> String {
    render_query(params.to_vec())
}

/// Returns `(w_rid, query)`: `query` is the encoded signed query (including
/// `wts`, excluding `w_rid`), `w_rid` is its digest. Callers must send the
/// returned query bytes verbatim so the server hashes exactly what was
/// signed; `reqwest`'s `.query()` re-encodes spaces as `+`.
pub fn signed_query_with_wts(
    keys: &WbiKeys,
    params: &[(String, String)],
    wts: &str,
) -> (String, String) {
    let mut pairs: Vec<(String, String)> = params.to_vec();
    pairs.push(("wts".into(), wts.to_string()));
    let query = render_query(pairs);
    let mix = mixin_key(keys);
    let bytes: Vec<u8> = query
        .as_bytes()
        .iter()
        .copied()
        .chain(mix.as_bytes().iter().copied())
        .collect();
    let mut hasher = Md5::new();
    hasher.update(&bytes);
    let digest = hasher.finalize();
    let w_rid: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    (w_rid, query)
}

/// Complete query string signed with the current unix timestamp: the signed
/// encoded params plus `&w_rid=...`, ready to append verbatim after `?`.
pub fn signed_query(keys: &WbiKeys, params: &[(String, String)]) -> String {
    let wts = unix_wts();
    let (w_rid, query) = signed_query_with_wts(keys, params, &wts);
    format!("{query}&w_rid={w_rid}")
}

pub fn parse_nav_keys(v: &Value) -> AppResult<WbiKeys> {
    let img = v
        .pointer("/data/wbi_img/img_url")
        .and_then(Value::as_str)
        .ok_or_else(|| crate::error::AppError::Message("nav API 缺少 wbi_img.img_url".into()))?;
    let sub = v
        .pointer("/data/wbi_img/sub_url")
        .and_then(Value::as_str)
        .ok_or_else(|| crate::error::AppError::Message("nav API 缺少 wbi_img.sub_url".into()))?;
    let stem = |s: &str| {
        s.rsplit('/')
            .next()
            .unwrap_or("")
            .split('.')
            .next()
            .unwrap_or("")
            .to_string()
    };
    let img_key = stem(img);
    let sub_key = stem(sub);
    let valid = |key: &str| key.len() == 32 && key.bytes().all(|b| b.is_ascii_hexdigit());
    if !valid(&img_key) || !valid(&sub_key) {
        return Err(crate::error::AppError::Message(
            "nav API wbi_img 无效".into(),
        ));
    }
    Ok(WbiKeys { img_key, sub_key })
}

fn decode_nav_keys(body: &Value) -> AppResult<WbiKeys> {
    let code = body.get("code").and_then(Value::as_i64).unwrap_or(-1);
    if code != 0 && code != -101 {
        return Err(crate::error::AppError::Message(format!(
            "nav API code={code}"
        )));
    }
    // Guests get `code=-101` from nav but the payload still carries wbi_img;
    // parse_nav_keys validates both key stems before the cache accepts them.
    parse_nav_keys(body)
}

pub async fn fetch_keys(
    client: &reqwest::Client,
    cookie_header: Option<&str>,
) -> AppResult<WbiKeys> {
    let mut req = client
        .get("https://api.bilibili.com/x/web-interface/nav")
        .header("User-Agent", crate::bilibili_view::USER_AGENT)
        .header("Referer", "https://www.bilibili.com/");
    if let Some(c) = cookie_header {
        req = req.header("Cookie", c);
    }
    let body: Value = req
        .send()
        .await
        .map_err(|e| crate::error::AppError::Message(format!("nav API 请求失败: {e}")))?
        .json()
        .await
        .map_err(|e| crate::error::AppError::Message(format!("nav API JSON 失败: {e}")))?;
    decode_nav_keys(&body)
}

/// In-memory WBI key cache with a 24h TTL; callers retry via `invalidate` on risk-control rejections.
pub struct WbiKeyCache {
    inner: Mutex<Option<(WbiKeys, Instant)>>,
    /// Serializes concurrent fetches so the first space view issues one nav
    /// request, not one per concurrent caller.
    fetch_lock: tokio::sync::Mutex<()>,
}

impl WbiKeyCache {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(None),
            fetch_lock: tokio::sync::Mutex::new(()),
        }
    }

    pub fn invalidate(&self) {
        *self.inner.lock().expect("wbi cache lock poisoned") = None;
    }

    pub async fn get_or_fetch(
        &self,
        client: &reqwest::Client,
        cookie_header: Option<&str>,
    ) -> AppResult<WbiKeys> {
        if let Some(keys) = self.cached() {
            return Ok(keys);
        }
        let _guard = self.fetch_lock.lock().await;
        // Re-check: another task may have fetched while we waited on the lock.
        if let Some(keys) = self.cached() {
            return Ok(keys);
        }
        let keys = fetch_keys(client, cookie_header).await?;
        *self.inner.lock().expect("wbi cache lock poisoned") = Some((keys.clone(), Instant::now()));
        Ok(keys)
    }

    fn cached(&self) -> Option<WbiKeys> {
        let guard = self.inner.lock().expect("wbi cache lock poisoned");
        guard
            .as_ref()
            .filter(|(_, at)| at.elapsed() < Duration::from_secs(24 * 3600))
            .map(|(keys, _)| keys.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys() -> WbiKeys {
        WbiKeys {
            img_key: "7cd084941338484aae1ad9425b84077c".into(),
            sub_key: "4932caff0ff746eab6f01bf08b70ac45".into(),
        }
    }

    #[test]
    fn mixin_key_matches_known_vector() {
        assert_eq!(mixin_key(&keys()), "ea1db124af3c7062474693fa704f4ff8");
    }

    #[test]
    fn sign_produces_expected_w_rid() {
        let params = vec![
            ("bvid".to_string(), "BV1xx411c7mD".to_string()),
            ("cid".to_string(), "123456".to_string()),
        ];
        assert_eq!(
            signed_query_with_wts(&keys(), &params, "1700000000").0,
            "7efd24a7599a55b8a36489705227eae5"
        );
    }

    #[test]
    fn parse_nav_keys_extracts_stems() {
        let v = serde_json::json!({
            "code": 0,
            "data": {
                "wbi_img": {
                    "img_url": "https://i0.hdslb.com/bfs/wbi/7cd084941338484aae1ad9425b84077c.png",
                    "sub_url": "https://i0.hdslb.com/bfs/wbi/4932caff0ff746eab6f01bf08b70ac45.png"
                }
            }
        });
        assert_eq!(parse_nav_keys(&v).unwrap(), keys());
    }

    #[test]
    fn parse_nav_keys_tolerates_guest_minus_101_payload() {
        let v = serde_json::json!({
            "code": -101,
            "data": {
                "isLogin": false,
                "wbi_img": {
                    "img_url": "https://i0.hdslb.com/bfs/wbi/7cd084941338484aae1ad9425b84077c.png",
                    "sub_url": "https://i0.hdslb.com/bfs/wbi/4932caff0ff746eab6f01bf08b70ac45.png"
                }
            }
        });
        assert_eq!(parse_nav_keys(&v).unwrap(), keys());
    }

    #[test]
    fn decode_nav_keys_rejects_nonzero_codes_and_empty_or_short_stems() {
        let good = serde_json::json!({
            "code": 0,
            "data": {"wbi_img": {
                "img_url": "https://i0.hdslb.com/bfs/wbi/7cd084941338484aae1ad9425b84077c.png",
                "sub_url": "https://i0.hdslb.com/bfs/wbi/4932caff0ff746eab6f01bf08b70ac45.png"
            }}
        });
        assert!(decode_nav_keys(&good).is_ok());
        let mut risk = good.clone();
        risk["code"] = serde_json::json!(-412);
        assert!(decode_nav_keys(&risk).is_err());
        let mut guest = good.clone();
        guest["code"] = serde_json::json!(-101);
        assert_eq!(decode_nav_keys(&guest).unwrap(), keys());
        for img_url in [
            "https://i0.hdslb.com/bfs/wbi/",
            "https://i0.hdslb.com/bfs/wbi/abc.png",
            "https://i0.hdslb.com/bfs/wbi/zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz.png",
        ] {
            let mut bad = good.clone();
            bad["data"]["wbi_img"]["img_url"] = serde_json::json!(img_url);
            assert!(decode_nav_keys(&bad).is_err(), "must reject {img_url}");
        }
    }

    #[test]
    fn signed_query_encodes_once_and_appends_matching_w_rid() {
        let params = vec![
            ("media_id".to_string(), "123".to_string()),
            ("keyword".to_string(), "猫 & 狗+1 100% !'()*~😀".to_string()),
        ];
        let (w_rid, query) = signed_query_with_wts(&keys(), &params, "1700000000");
        assert_eq!(
            query,
            "keyword=%E7%8C%AB%20%26%20%E7%8B%97%2B1%20100%25%20~%F0%9F%98%80&media_id=123&wts=1700000000"
        );
        assert_eq!(w_rid, "6928cae047bb2478432ea8beed7693bb");
        for removed in ['!', '\'', '(', ')', '*'] {
            assert!(
                !query.contains(removed),
                "encodeURIComponent-stripped char {removed:?} must not survive: {query}"
            );
        }
        assert!(query.contains('~'), "tilde must stay unescaped");

        assert_eq!(
            query_string(&params),
            "keyword=%E7%8C%AB%20%26%20%E7%8B%97%2B1%20100%25%20~%F0%9F%98%80&media_id=123"
        );
        assert_eq!(query_string(&[]), "");
        let complete = signed_query(&keys(), &params);
        let (sent_query, sent_rid) = complete.rsplit_once("&w_rid=").unwrap();
        let wts = sent_query.rsplit_once("&wts=").unwrap().1;
        let (expected_rid, expected_query) = signed_query_with_wts(&keys(), &params, wts);
        assert_eq!(sent_query, expected_query);
        assert_eq!(sent_rid, expected_rid);
        assert!(!sent_query.contains('+'), "spaces must stay %20, never +");
    }

    #[test]
    fn signed_query_matches_golden_vector_with_json_and_base64_chars() {
        // Independent literal: pins the percent-encoding of JSON punctuation
        // and base64 `+` / `/` plus the digest, unlike the roundtrip above
        // which reuses the same encoder.
        let params = vec![
            ("dm_img_str".to_string(), "ab+cd/ef".to_string()),
            (
                "dm_img_inter".to_string(),
                r#"{"ds":[],"wh":[19999,9997,17],"of":[1234,2345,514]}"#.to_string(),
            ),
        ];
        let (w_rid, query) = signed_query_with_wts(&keys(), &params, "1700000000");
        assert_eq!(
            query,
            "dm_img_inter=%7B%22ds%22%3A%5B%5D%2C%22wh%22%3A%5B19999%2C9997%2C17%5D%2C%22of%22%3A%5B1234%2C2345%2C514%5D%7D&dm_img_str=ab%2Bcd%2Fef&wts=1700000000"
        );
        assert_eq!(w_rid, "bde9ce72e8414602f3ae38c189d88a8c");
    }
}
