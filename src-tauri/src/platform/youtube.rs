use url::Url;

use crate::models::{UrlKind, VideoMeta};
use crate::resolve_cache;

use super::{FastResolve, ResolveCtx, VideoPlatform};

/// Exact YouTube hosts accepted for single-video links. Suffix tricks such as
/// `youtube.com.evil.test` never match because the parsed host must be equal.
const YOUTUBE_HOSTS: &[&str] = &[
    "youtube.com",
    "www.youtube.com",
    "m.youtube.com",
    "music.youtube.com",
    "youtu.be",
    "youtube-nocookie.com",
    "www.youtube-nocookie.com",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum YoutubeUrlError {
    /// Playlist, channel, search, or other collection links (out of scope for v1).
    UnsupportedCollection,
    /// Malformed URL or invalid/missing 11-character video id.
    Invalid,
}

impl YoutubeUrlError {
    /// Static user-facing Chinese message for `require_supported`.
    pub fn message(self) -> &'static str {
        match self {
            Self::UnsupportedCollection => {
                "当前版本仅支持单个 YouTube 视频，暂不支持播放列表、频道或搜索链接"
            }
            Self::Invalid => "请输入有效的 YouTube 视频链接",
        }
    }
}

/// YouTube video ids are exactly 11 URL-safe characters.
pub fn is_video_id(id: &str) -> bool {
    id.len() == 11
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// Parse an http(s) URL and return the lowercased, dot-trimmed host.
fn parse_http_host(raw: &str) -> Option<(Url, String)> {
    let parsed = Url::parse(raw.trim()).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    let host = parsed
        .host_str()?
        .trim_end_matches('.')
        .to_ascii_lowercase();
    Some((parsed, host))
}

/// Whether the raw string is an http(s) URL on an allowed YouTube host.
pub fn is_youtube_host(raw: &str) -> bool {
    let Some((_, host)) = parse_http_host(raw) else {
        return false;
    };
    YOUTUBE_HOSTS.contains(&host.as_str())
}

fn canonical_watch_url(id: &str) -> String {
    format!("https://www.youtube.com/watch?v={id}")
}

/// Canonicalize a supported single-video YouTube URL to
/// `https://www.youtube.com/watch?v=<id>`, dropping share/playlist params.
///
/// Accepted shapes: `/watch?v=<id>`, `youtu.be/<id>`, `/shorts/<id>`,
/// `/embed/<id>`, `/live/<id>`, `/v/<id>`, on the allowlisted hosts.
/// Playlist, channel, and search links are rejected with a dedicated variant
/// so the UI can explain why; malformed/unknown shapes are Invalid.
pub fn canonicalize_url(raw: &str) -> Result<String, YoutubeUrlError> {
    let Some((parsed, host)) = parse_http_host(raw) else {
        return Err(YoutubeUrlError::Invalid);
    };
    if !YOUTUBE_HOSTS.contains(&host.as_str()) {
        return Err(YoutubeUrlError::Invalid);
    }
    let segments: Vec<&str> = parsed
        .path_segments()
        .map(|parts| parts.filter(|segment| !segment.is_empty()).collect())
        .unwrap_or_default();
    let first = segments.first().copied().unwrap_or("");

    if host == "youtu.be" {
        return if segments.len() == 1 && is_video_id(first) {
            Ok(canonical_watch_url(first))
        } else {
            Err(YoutubeUrlError::Invalid)
        };
    }

    let has_list = parsed.query_pairs().any(|(key, _)| key == "list");
    match first {
        "watch" => {
            let video = parsed
                .query_pairs()
                .find(|(key, _)| key == "v")
                .map(|(_, value)| value.into_owned());
            match video {
                Some(id) if is_video_id(&id) => Ok(canonical_watch_url(&id)),
                _ if has_list => Err(YoutubeUrlError::UnsupportedCollection),
                _ => Err(YoutubeUrlError::Invalid),
            }
        }
        "shorts" | "embed" | "live" | "v" => {
            if first == "embed"
                && segments
                    .get(1)
                    .is_some_and(|id| id.eq_ignore_ascii_case("videoseries"))
            {
                return Err(YoutubeUrlError::UnsupportedCollection);
            }
            if segments.len() == 2 && is_video_id(segments[1]) {
                Ok(canonical_watch_url(segments[1]))
            } else if has_list {
                Err(YoutubeUrlError::UnsupportedCollection)
            } else {
                Err(YoutubeUrlError::Invalid)
            }
        }
        "playlist" | "channel" | "c" | "user" | "results" | "feed" | "hashtag" => {
            Err(YoutubeUrlError::UnsupportedCollection)
        }
        segment if segment.starts_with('@') => Err(YoutubeUrlError::UnsupportedCollection),
        _ if has_list => Err(YoutubeUrlError::UnsupportedCollection),
        _ => Err(YoutubeUrlError::Invalid),
    }
}

/// Extract the canonical 11-character video id from any supported single-video
/// URL, or `None` when the link is not a supported YouTube video.
pub fn extract_video_id(raw: &str) -> Option<String> {
    let canonical = canonicalize_url(raw).ok()?;
    let parsed = Url::parse(&canonical).ok()?;
    parsed
        .query_pairs()
        .find(|(key, _)| key == "v")
        .map(|(_, value)| value.into_owned())
        .filter(|id| is_video_id(id))
}

fn cache_url(url: &str) -> String {
    canonicalize_url(url).unwrap_or_else(|_| url.trim().to_string())
}

/// Platform implementation for YouTube v1. No HTTP fast path: the generic
/// orchestrator falls through to yt-dlp (with the bundled Deno runtime).
#[derive(Debug, Default)]
pub struct YoutubePlatform;

impl YoutubePlatform {
    pub fn new() -> Self {
        Self
    }
}

#[async_trait::async_trait]
impl VideoPlatform for YoutubePlatform {
    fn classify_url(&self, url: &str) -> UrlKind {
        if extract_video_id(url).is_some() {
            UrlKind::Video
        } else {
            UrlKind::Unknown
        }
    }

    fn cache_scope(&self, _has_cookies: bool) -> &'static str {
        // v1 never sends cookies for YouTube; keeping the scope explicit
        // avoids a Bilibili cookie jar flipping YouTube to an authed cache.
        resolve_cache::SCOPE_GUEST
    }

    fn cache_lookup_keys(&self, url: &str, scope: &str) -> Vec<String> {
        let mut keys = Vec::new();
        if let Some(id) = extract_video_id(url) {
            // YouTube ids are case-sensitive; never lowercase the id key.
            keys.push(format!("youtube:{}:{}", id, scope));
        }
        keys.push(format!(
            "url:{}:{}",
            resolve_cache::normalize_url_for_cache(&cache_url(url)),
            scope
        ));
        keys
    }

    fn cache_store_keys(&self, url: &str, video_id: &str, scope: &str) -> Vec<String> {
        vec![
            format!("youtube:{}:{}", video_id, scope),
            format!(
                "url:{}:{}",
                resolve_cache::normalize_url_for_cache(&cache_url(url)),
                scope
            ),
        ]
    }

    fn merge_fallback(&self, _partial: VideoMeta, fallback: VideoMeta) -> VideoMeta {
        fallback
    }

    fn log_subject(&self, url: &str) -> Option<String> {
        extract_video_id(url)
    }

    async fn fast_metadata(
        &self,
        _ctx: &ResolveCtx<'_>,
        _url: &str,
        _emit_partial: &(dyn Fn(VideoMeta) -> bool + Send + Sync),
        _emit_formats_progress: &(dyn Fn(VideoMeta) + Send + Sync),
    ) -> Option<FastResolve> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::detect_platform;

    #[test]
    fn canonicalizes_supported_single_video_shapes() {
        let id = "dQw4w9WgXcQ";
        let canonical = format!("https://www.youtube.com/watch?v={id}");
        for url in [
            format!("https://www.youtube.com/watch?v={id}&list=PL123&index=4&t=42&si=abc"),
            format!("https://youtu.be/{id}?t=42&si=abc"),
            format!("https://www.youtube.com/shorts/{id}?feature=share"),
            format!("https://www.youtube.com/embed/{id}"),
            format!("https://www.youtube.com/live/{id}"),
            format!("https://www.youtube.com/v/{id}"),
            format!("https://m.youtube.com/watch?v={id}"),
            format!("https://music.youtube.com/watch?v={id}"),
            format!("https://www.youtube-nocookie.com/embed/{id}"),
            format!("http://www.youtube.com/watch?v={id}"),
            format!("  https://youtu.be/{id}  "),
            format!("https://youtu.be/{id}/"),
            format!("https://www.youtube.com/shorts/{id}/"),
        ] {
            assert_eq!(canonicalize_url(&url).unwrap(), canonical);
            assert_eq!(extract_video_id(&url).as_deref(), Some(id));
        }
    }

    #[test]
    fn rejects_collections_channels_and_search() {
        for url in [
            "https://www.youtube.com/playlist?list=PL123",
            "https://www.youtube.com/channel/UCabc",
            "https://www.youtube.com/@somechannel",
            "https://www.youtube.com/c/SomeChannel",
            "https://www.youtube.com/user/SomeUser",
            "https://www.youtube.com/results?search_query=rust",
            "https://www.youtube.com/feed/subscriptions",
            "https://www.youtube.com/watch?list=PL123",
        ] {
            assert_eq!(
                canonicalize_url(url),
                Err(YoutubeUrlError::UnsupportedCollection)
            );
        }
    }

    #[test]
    fn rejects_malformed_and_foreign_hosts() {
        for url in [
            "",
            "--version",
            "https://www.youtube.com/",
            "https://www.youtube.com/watch",
            "https://www.youtube.com/watch?v=short",
            "https://www.youtube.com/shorts/dQw4w9WgXcQ/extra",
            "https://youtu.be/",
            "https://youtu.be/dQw4w9WgXcQ/extra",
        ] {
            assert!(canonicalize_url(url).is_err(), "should reject {url}");
        }
        for url in [
            "https://youtube.com.evil.test/watch?v=dQw4w9WgXcQ",
            "https://notyoutube.com/watch?v=dQw4w9WgXcQ",
            "ftp://www.youtube.com/watch?v=dQw4w9WgXcQ",
        ] {
            assert!(!is_youtube_host(url), "should not be a YouTube host: {url}");
            assert!(canonicalize_url(url).is_err());
        }
    }

    #[test]
    fn watch_with_multiple_v_params_still_accepts_an_11_char_id() {
        // Url::query_pairs().find takes the first v; the second is ignored
        // like other tracking params. Only a valid first v is enough.
        assert_eq!(
            canonicalize_url("https://www.youtube.com/watch?v=dQw4w9WgXcQ&v=short").unwrap(),
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ"
        );
    }

    #[test]
    fn cache_keys_are_platform_namespaced_and_canonical() {
        let platform = YoutubePlatform::new();
        let keys = platform.cache_lookup_keys(
            "https://youtu.be/DqW4w9WgXcQ?t=42&list=PL1",
            resolve_cache::SCOPE_GUEST,
        );
        assert_eq!(keys[0], "youtube:DqW4w9WgXcQ:guest_g3");
        assert_eq!(
            keys[1],
            "url:https://www.youtube.com/watch?v=DqW4w9WgXcQ:guest_g3"
        );
        let stored = platform.cache_store_keys(
            "https://www.youtube.com/shorts/DqW4w9WgXcQ",
            "DqW4w9WgXcQ",
            resolve_cache::SCOPE_GUEST,
        );
        assert_eq!(stored, keys);
    }

    #[test]
    fn embed_videoseries_and_list_variants_are_collections() {
        for url in [
            "https://www.youtube.com/embed/videoseries?list=PL123",
            "https://www.youtube.com/embed/VIDEOSERIES",
            "https://www.youtube.com/embed/?list=PL123",
            "https://www.youtube.com/shorts/?list=PL123",
        ] {
            assert_eq!(
                canonicalize_url(url),
                Err(YoutubeUrlError::UnsupportedCollection),
                "should reject {url}"
            );
        }
    }

    #[test]
    fn platform_detection_and_classification_cover_youtube() {
        assert_eq!(
            detect_platform("https://www.youtube.com/watch?v=dQw4w9WgXcQ"),
            Some("youtube")
        );
        assert_eq!(
            detect_platform("https://youtu.be/dQw4w9WgXcQ"),
            Some("youtube")
        );
        assert_eq!(
            YoutubePlatform::new().classify_url("https://youtu.be/dQw4w9WgXcQ"),
            UrlKind::Video
        );
        assert_eq!(
            YoutubePlatform::new().classify_url("https://www.youtube.com/playlist?list=PL1"),
            UrlKind::Unknown
        );
    }

    #[test]
    fn cookies_never_flip_youtube_to_an_authed_cache_scope() {
        let platform = YoutubePlatform::new();
        assert_eq!(platform.cache_scope(true), resolve_cache::SCOPE_GUEST);
        assert_eq!(platform.cache_scope(false), resolve_cache::SCOPE_GUEST);
    }
}
