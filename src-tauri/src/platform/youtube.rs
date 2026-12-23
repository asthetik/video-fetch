use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};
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
    /// Playlist, channel, search, or other collection links. Single-video
    /// canonicalization rejects these; `detect_url` routes supported
    /// playlist/channel shapes through `canonicalize_collection_url` instead.
    UnsupportedCollection,
    /// Malformed URL or invalid/missing 11-character video id.
    Invalid,
}

impl YoutubeUrlError {
    /// Static user-facing Chinese message for `require_supported`.
    pub fn message(self) -> &'static str {
        match self {
            Self::UnsupportedCollection => {
                "该链接不是单个 YouTube 视频，请在列表中下载或粘贴单个视频链接"
            }
            Self::Invalid => "请输入有效的 YouTube 视频链接",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum YoutubeCollectionError {
    /// A YouTube URL that is not a supported playlist/channel collection shape.
    UnsupportedLink,
    /// A playlist/channel URL with a missing or malformed id/handle.
    Invalid,
}

impl YoutubeCollectionError {
    pub fn message(self) -> &'static str {
        match self {
            Self::UnsupportedLink => "不支持该 YouTube 链接，请粘贴播放列表或频道链接",
            Self::Invalid => "请输入有效的 YouTube 播放列表或频道链接",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum YoutubeCollection {
    Playlist { list_id: String },
    Channel { channel: String, tab: String },
}

const PATH_SEGMENT_ENCODE_SET: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

fn encode_path_segment(segment: &str) -> String {
    utf8_percent_encode(segment, PATH_SEGMENT_ENCODE_SET).to_string()
}

fn decode_path_segment(segment: &str) -> Option<String> {
    percent_decode_str(segment)
        .decode_utf8()
        .ok()
        .map(|s| s.into_owned())
}

impl YoutubeCollection {
    pub fn canonical_url(&self) -> String {
        match self {
            Self::Playlist { list_id } => {
                format!("https://www.youtube.com/playlist?list={list_id}")
            }
            Self::Channel { channel, tab } => {
                let encoded = if let Some(rest) = channel.strip_prefix('@') {
                    format!("@{}/{}", encode_path_segment(rest), tab)
                } else if let Some(rest) = channel.strip_prefix("c/") {
                    format!("c/{}/{}", encode_path_segment(rest), tab)
                } else if let Some(rest) = channel.strip_prefix("user/") {
                    format!("user/{}/{}", encode_path_segment(rest), tab)
                } else {
                    format!("channel/{}/{}", encode_path_segment(channel), tab)
                };
                format!("https://www.youtube.com/{encoded}")
            }
        }
    }

    pub fn url_kind(&self) -> UrlKind {
        match self {
            Self::Playlist { list_id } => UrlKind::YoutubePlaylist {
                list_id: list_id.clone(),
            },
            Self::Channel { channel, tab } => UrlKind::YoutubeChannel {
                channel: channel.clone(),
                tab: tab.clone(),
            },
        }
    }

    /// Whether this collection is a channel's `/playlists` tab: a list of
    /// playlist references, not videos. `youtube_list_videos` refuses it and
    /// `youtube_list_playlists` accepts only it.
    pub fn is_channel_playlists(&self) -> bool {
        matches!(self, Self::Channel { tab, .. } if tab == "playlists")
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

/// Playlist ids are URL-safe and bounded; a leading `-` could reach yt-dlp
/// as an option if this string were ever spliced into an argument.
pub(crate) fn is_valid_list_id(id: &str) -> bool {
    (2..=128).contains(&id.len())
        && !id.starts_with('-')
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn is_valid_channel_id(id: &str) -> bool {
    id.len() == 24
        && id.starts_with("UC")
        && id[2..]
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn is_valid_channel_slug(slug: &str, allow_space: bool) -> bool {
    !slug.is_empty()
        && slug.len() <= 100
        && !slug.starts_with('.')
        && !slug.ends_with('.')
        && !slug.starts_with(' ')
        && !slug.ends_with(' ')
        && slug.bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || b == b'_'
                || b == b'-'
                || b == b'.'
                || (allow_space && b == b' ')
        })
}

fn is_valid_handle(handle: &str) -> bool {
    let Some(rest) = handle.strip_prefix('@') else {
        return false;
    };
    (3..=30).contains(&rest.len()) && is_valid_channel_slug(rest, false)
}

fn parse_collection_tab(segment: Option<&str>) -> Result<String, YoutubeCollectionError> {
    match segment {
        None | Some("videos") => Ok("videos".to_string()),
        Some("shorts") => Ok("shorts".to_string()),
        Some("streams") => Ok("streams".to_string()),
        Some("playlists") => Ok("playlists".to_string()),
        Some(_) => Err(YoutubeCollectionError::UnsupportedLink),
    }
}

/// Canonicalize a supported YouTube playlist/channel URL. Single-video
/// canonicalization stays in [`canonicalize_url`]; this path is used only by
/// `detect_url` and the collection listing command.
pub fn canonicalize_collection_url(raw: &str) -> Result<YoutubeCollection, YoutubeCollectionError> {
    let Some((parsed, host)) = parse_http_host(raw) else {
        return Err(YoutubeCollectionError::Invalid);
    };
    if host == "youtu.be"
        || !YOUTUBE_HOSTS.contains(&host.as_str())
        || !parsed.username().is_empty()
        || parsed.password().is_some()
    {
        return Err(YoutubeCollectionError::Invalid);
    }
    let segments: Vec<&str> = parsed
        .path_segments()
        .map(|parts| parts.filter(|segment| !segment.is_empty()).collect())
        .unwrap_or_default();
    let first = segments.first().copied().unwrap_or("");
    let list_id = parsed
        .query_pairs()
        .find(|(key, _)| key == "list")
        .map(|(_, value)| value.into_owned());

    if first == "playlist" {
        if segments.len() != 1 {
            return Err(YoutubeCollectionError::Invalid);
        }
        let Some(id) = list_id.filter(|id| is_valid_list_id(id)) else {
            return Err(YoutubeCollectionError::Invalid);
        };
        return Ok(YoutubeCollection::Playlist { list_id: id });
    }
    if first == "embed"
        && segments
            .get(1)
            .is_some_and(|id| id.eq_ignore_ascii_case("videoseries"))
    {
        if segments.len() != 2 {
            return Err(YoutubeCollectionError::Invalid);
        }
        let Some(id) = list_id.filter(|id| is_valid_list_id(id)) else {
            return Err(YoutubeCollectionError::Invalid);
        };
        return Ok(YoutubeCollection::Playlist { list_id: id });
    }

    let (channel, tab_segment) = if first.starts_with('@') {
        let Some(handle) = decode_path_segment(first) else {
            return Err(YoutubeCollectionError::Invalid);
        };
        if !is_valid_handle(&handle) {
            return Err(YoutubeCollectionError::Invalid);
        }
        if segments.len() > 2 {
            return Err(YoutubeCollectionError::UnsupportedLink);
        }
        (handle, segments.get(1).copied())
    } else if first == "channel" {
        let Some(raw_id) = segments.get(1).copied() else {
            return Err(YoutubeCollectionError::Invalid);
        };
        let Some(id) = decode_path_segment(raw_id) else {
            return Err(YoutubeCollectionError::Invalid);
        };
        if !is_valid_channel_id(&id) {
            return Err(YoutubeCollectionError::Invalid);
        }
        if segments.len() > 3 {
            return Err(YoutubeCollectionError::UnsupportedLink);
        }
        (id, segments.get(2).copied())
    } else if first == "c" || first == "user" {
        let Some(raw_name) = segments.get(1).copied() else {
            return Err(YoutubeCollectionError::Invalid);
        };
        let Some(name) = decode_path_segment(raw_name) else {
            return Err(YoutubeCollectionError::Invalid);
        };
        let allow_space = first == "c";
        if !is_valid_channel_slug(&name, allow_space) {
            return Err(YoutubeCollectionError::Invalid);
        }
        if segments.len() > 3 {
            return Err(YoutubeCollectionError::UnsupportedLink);
        }
        (format!("{first}/{name}"), segments.get(2).copied())
    } else {
        return Err(YoutubeCollectionError::UnsupportedLink);
    };
    let tab = parse_collection_tab(tab_segment)?;
    Ok(YoutubeCollection::Channel { channel, tab })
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
        } else if !is_youtube_host(url) {
            UrlKind::Unknown
        } else if let Ok(collection) = canonicalize_collection_url(url) {
            collection.url_kind()
        } else {
            UrlKind::InvalidYoutubeLink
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
            UrlKind::YoutubePlaylist {
                list_id: "PL1".into()
            }
        );
        assert_eq!(
            YoutubePlatform::new().classify_url("https://www.youtube.com/@somechannel"),
            UrlKind::YoutubeChannel {
                channel: "@somechannel".into(),
                tab: "videos".into()
            }
        );
        assert_eq!(
            YoutubePlatform::new().classify_url("https://www.youtube.com/results?search_query=x"),
            UrlKind::InvalidYoutubeLink
        );
        assert_eq!(
            YoutubePlatform::new().classify_url("https://www.youtube.com/playlist?list="),
            UrlKind::InvalidYoutubeLink
        );
        assert_eq!(
            YoutubePlatform::new().classify_url("https://example.com/x"),
            UrlKind::Unknown
        );
    }

    #[test]
    fn canonicalizes_supported_playlist_and_channel_collections() {
        for url in [
            "https://www.youtube.com/playlist?list=PL123",
            "https://m.youtube.com/playlist?list=PL123&si=abc",
            "https://music.youtube.com/playlist?list=PL123",
            "https://www.youtube.com/embed/videoseries?list=PL123",
            "https://www.youtube-nocookie.com/embed/videoseries?list=PL123",
        ] {
            let collection = canonicalize_collection_url(url).unwrap();
            assert_eq!(
                collection,
                YoutubeCollection::Playlist {
                    list_id: "PL123".into()
                }
            );
            assert_eq!(
                collection.canonical_url(),
                "https://www.youtube.com/playlist?list=PL123"
            );
        }
        for (url, channel, tab, canonical) in [
            (
                "https://www.youtube.com/@somechannel",
                "@somechannel",
                "videos",
                "https://www.youtube.com/@somechannel/videos",
            ),
            (
                "https://www.youtube.com/@somechannel/",
                "@somechannel",
                "videos",
                "https://www.youtube.com/@somechannel/videos",
            ),
            (
                "https://www.youtube.com/@somechannel/shorts",
                "@somechannel",
                "shorts",
                "https://www.youtube.com/@somechannel/shorts",
            ),
            (
                "https://m.youtube.com/@somechannel/streams",
                "@somechannel",
                "streams",
                "https://www.youtube.com/@somechannel/streams",
            ),
            (
                "https://www.youtube.com/@somechannel/playlists",
                "@somechannel",
                "playlists",
                "https://www.youtube.com/@somechannel/playlists",
            ),
            (
                "https://www.youtube.com/@somechannel/playlists?view=1",
                "@somechannel",
                "playlists",
                "https://www.youtube.com/@somechannel/playlists",
            ),
            (
                "https://www.youtube.com/channel/UC1234567890abcdefghijkl/playlists",
                "UC1234567890abcdefghijkl",
                "playlists",
                "https://www.youtube.com/channel/UC1234567890abcdefghijkl/playlists",
            ),
            (
                "https://www.youtube.com/c/SomeChannel/playlists",
                "c/SomeChannel",
                "playlists",
                "https://www.youtube.com/c/SomeChannel/playlists",
            ),
            (
                "https://www.youtube.com/user/SomeUser/playlists",
                "user/SomeUser",
                "playlists",
                "https://www.youtube.com/user/SomeUser/playlists",
            ),
            (
                "https://www.youtube.com/channel/UC1234567890abcdefghijkl",
                "UC1234567890abcdefghijkl",
                "videos",
                "https://www.youtube.com/channel/UC1234567890abcdefghijkl/videos",
            ),
            (
                "https://www.youtube.com/c/SomeChannel/videos",
                "c/SomeChannel",
                "videos",
                "https://www.youtube.com/c/SomeChannel/videos",
            ),
            (
                "https://www.youtube.com/user/SomeUser/shorts",
                "user/SomeUser",
                "shorts",
                "https://www.youtube.com/user/SomeUser/shorts",
            ),
            (
                "https://www.youtube.com./@somechannel/streams",
                "@somechannel",
                "streams",
                "https://www.youtube.com/@somechannel/streams",
            ),
            (
                "https://www.youtube.com/c/Foo%20Bar/videos",
                "c/Foo Bar",
                "videos",
                "https://www.youtube.com/c/Foo%20Bar/videos",
            ),
            (
                "https://www.youtube.com/@some%2Dchannel/videos",
                "@some-channel",
                "videos",
                "https://www.youtube.com/@some-channel/videos",
            ),
            (
                "https://www.youtube.com/@somechannel/videos?x=1",
                "@somechannel",
                "videos",
                "https://www.youtube.com/@somechannel/videos",
            ),
        ] {
            let collection = canonicalize_collection_url(url).unwrap();
            assert_eq!(
                collection,
                YoutubeCollection::Channel {
                    channel: channel.into(),
                    tab: tab.into()
                },
                "url={url}"
            );
            assert_eq!(collection.canonical_url(), canonical, "url={url}");
        }
    }

    #[test]
    fn rejects_unsupported_or_malformed_collection_urls() {
        for url in [
            "",
            "https://www.youtube.com/",
            "https://www.youtube.com/playlist",
            "https://www.youtube.com/playlist?list=",
            "https://www.youtube.com/playlist?list=bad/id",
            "https://www.youtube.com/playlist?list=--exec",
            "https://www.youtube.com/playlist/PL123",
            "https://www.youtube.com/embed/videoseries?list=PL123/extra",
            "https://www.youtube.com/embed/dQw4w9WgXcQ",
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ&list=PL123",
            "https://www.youtube.com/watch?list=PL123",
            "https://www.youtube.com/@",
            "https://www.youtube.com/@ab",
            "https://www.youtube.com/@somechannel/live",
            "https://www.youtube.com/@somechannel/podcasts",
            "https://www.youtube.com/@somechannel/Videos",
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
            "https://www.youtube.com/user/Foo%20Bar",
            "https://www.youtube.com/c/Foo%2FBar",
            "https://www.youtube.com/c/..",
            "https://www.youtube.com/c/.hidden",
            "https://www.youtube.com/c/%20",
            "https://www.youtube.com/c/%20Foo%20",
            "https://www.youtube.com/@somechannel/videos/extra",
            "https://www.youtube.com/channel/UCabc",
            "https://www.youtube.com/channel/",
            "https://www.youtube.com/c/",
            "https://www.youtube.com/user/",
            "https://www.youtube.com/results?search_query=rust",
            "https://www.youtube.com/feed/subscriptions",
            "https://www.youtube.com/hashtag/rust",
            "https://youtu.be/dQw4w9WgXcQ",
            "https://youtube.com.evil.test/@somechannel",
            "https://user@www.youtube.com/@somechannel",
        ] {
            assert!(
                canonicalize_collection_url(url).is_err(),
                "should reject {url}"
            );
        }
        assert_eq!(
            canonicalize_collection_url("https://www.youtube.com/@somechannel/podcasts"),
            Err(YoutubeCollectionError::UnsupportedLink)
        );
        assert_eq!(
            canonicalize_collection_url("https://www.youtube.com/playlist?list="),
            Err(YoutubeCollectionError::Invalid)
        );
    }

    #[test]
    fn channel_playlists_tab_is_classified_and_flagged_for_the_playlist_listing() {
        let collection =
            canonicalize_collection_url("https://www.youtube.com/@somechannel/playlists?si=abc")
                .unwrap();
        assert_eq!(
            collection,
            YoutubeCollection::Channel {
                channel: "@somechannel".into(),
                tab: "playlists".into()
            }
        );
        assert!(collection.is_channel_playlists());
        assert_eq!(
            YoutubePlatform::new().classify_url("https://www.youtube.com/@somechannel/playlists"),
            UrlKind::YoutubeChannel {
                channel: "@somechannel".into(),
                tab: "playlists".into()
            }
        );
        for url in [
            "https://www.youtube.com/@somechannel/videos",
            "https://www.youtube.com/@somechannel",
            "https://www.youtube.com/playlist?list=PL123",
        ] {
            assert!(
                !canonicalize_collection_url(url)
                    .unwrap()
                    .is_channel_playlists(),
                "only the playlists tab is a playlist listing: {url}"
            );
        }
    }

    #[test]
    fn cookies_never_flip_youtube_to_an_authed_cache_scope() {
        let platform = YoutubePlatform::new();
        assert_eq!(platform.cache_scope(true), resolve_cache::SCOPE_GUEST);
        assert_eq!(platform.cache_scope(false), resolve_cache::SCOPE_GUEST);
    }
}
