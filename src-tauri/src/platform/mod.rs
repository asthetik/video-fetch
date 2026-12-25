mod bilibili;
mod youtube;

pub use bilibili::{BilibiliPlatform, is_bilibili_url};
pub use youtube::{
    YoutubeCollection, YoutubeCollectionError, YoutubePlatform, canonicalize_collection_url,
};

use crate::models::{FormatOption, UrlKind, VideoMeta};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Platform {
    Bilibili,
    YouTube,
}

impl Platform {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Bilibili => "bilibili",
            Self::YouTube => "youtube",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "bilibili" => Some(Self::Bilibili),
            "youtube" => Some(Self::YouTube),
            _ => None,
        }
    }
}

/// Platform selected by the URL host alone (before single-video validation).
pub fn platform_for_url(url: &str) -> Option<Platform> {
    if is_bilibili_url(url) {
        Some(Platform::Bilibili)
    } else if youtube::is_youtube_host(url) {
        Some(Platform::YouTube)
    } else {
        None
    }
}

pub fn detect_platform(url: &str) -> Option<&'static str> {
    platform_for_url(url).map(Platform::as_str)
}

/// Whether `id` has the exact 11-character shape of a YouTube video id.
pub fn is_youtube_video_id(id: &str) -> bool {
    youtube::is_video_id(id)
}

/// Whether `id` has the shape of a YouTube playlist list id: 2–128 URL-safe
/// ASCII characters (letters, digits, `_`, `-`), not starting with `-`.
pub fn is_youtube_list_id(id: &str) -> bool {
    youtube::is_valid_list_id(id)
}

/// Canonical single-video id for the URL's platform (Bilibili BV id or
/// YouTube's 11-character id). Used to validate that an enqueue/conflict
/// payload's video_id matches the authoritative canonical URL.
pub fn canonical_video_id(url: &str) -> Option<String> {
    if is_bilibili_url(url) {
        crate::resolve_cache::extract_bilibili_id(url)
    } else if youtube::is_youtube_host(url) {
        youtube::extract_video_id(url)
    } else {
        None
    }
}

/// Canonicalize a supported single-video URL, fail-closed on everything else.
///
/// Every path that hands a URL to the downloader must go through this (or
/// `require_supported`, which shares it). Invalid YouTube links on an
/// allowlisted host — playlists, channels, malformed ids — are refused rather
/// than passed through, so a new call site cannot accidentally feed yt-dlp a
/// collection URL.
pub fn canonicalize_video_url(raw: &str) -> Result<String, &'static str> {
    let trimmed = raw.trim();
    if is_bilibili_url(trimmed) {
        let canonical = bilibili::canonicalize_video_url(trimmed);
        if is_bilibili_url(&canonical) {
            return Ok(canonical);
        }
        return Err("请输入有效的视频链接");
    }
    if youtube::is_youtube_host(trimmed) {
        return youtube::canonicalize_url(trimmed).map_err(youtube::YoutubeUrlError::message);
    }
    Err("暂不支持该链接，当前版本支持哔哩哔哩（B 站）和 YouTube")
}

/// Canonicalize `url` and refuse anything that is not a supported single-video
/// page. Every path that hands a URL to the downloader goes through this.
///
/// Playlist/channel/search YouTube links get a specific rejection; unknown
/// hosts get the generic supported-platforms message. A leading `-` can never
/// reach yt-dlp as an option because parsing fails as an invalid URL first.
pub fn require_supported(url: &str) -> Result<String, &'static str> {
    canonicalize_video_url(url)
}

/// Generic dependencies of the resolve orchestrator — everything a platform
/// implementation may touch. Bilibili-owned state (wbi keys, space info
/// cache) lives inside [`BilibiliPlatform`], not here.
pub(crate) struct ResolveCtx<'a> {
    pub client: &'a reqwest::Client,
    pub cookie_header: Option<&'a str>,
    /// Owner callback for a fast-path endpoint rejecting the request's
    /// session (-101): the owner marks the stored session possibly expired
    /// so the UI offers re-login. `None` when there is no session to mark.
    pub session_rejected: Option<&'a (dyn Fn() + Send + Sync)>,
}

impl ResolveCtx<'_> {
    /// Report a fast-path failure: only a login-required rejection reaches
    /// the owner; every other failure stays a fallback to yt-dlp.
    pub(crate) fn report_fast_path_error(&self, err: &crate::error::AppError) {
        if let Some(session_rejected) = self.session_rejected
            && crate::bilibili_favorites::is_login_required_error(err)
        {
            session_rejected();
        }
    }
}

/// The resolve orchestration's event sink. The production implementation
/// wraps the Tauri app handle; the orchestrator tests capture the sequence.
pub(crate) trait ResolveEvents: Send + Sync {
    /// `event` is one of the RESOLVE_* event name constants.
    fn emit_meta(&self, event: &'static str, request_id: u64, meta: &VideoMeta);
    fn emit_formats_failed(&self, request_id: u64, error: &str);
}

/// A fast-path result: the platform's partial metadata (title/pages/
/// thumbnail from the cheap HTTP endpoints) plus, when the platform could
/// produce them without yt-dlp, the format lists.
pub(crate) struct FastResolve {
    pub meta: VideoMeta,
    pub formats: Option<(Vec<FormatOption>, Vec<FormatOption>)>,
}

/// B21: the resolve orchestration's platform seam. Two explicit production
/// implementations (bilibili, youtube) plus a test fake — deliberately no
/// registry, discovery, or plugin machinery; the trait keeps platform-specific
/// detail in one home and lets the orchestrator run without HTTP.
#[async_trait::async_trait]
pub(crate) trait VideoPlatform: Send + Sync {
    /// detect_url's classification. Bilibili includes space/mid parsing;
    /// YouTube returns Video, playlist/channel collection kinds, or Unknown.
    fn classify_url(&self, url: &str) -> UrlKind;

    fn cache_scope(&self, has_cookies: bool) -> &'static str;
    fn cache_lookup_keys(&self, url: &str, scope: &str) -> Vec<String>;
    fn cache_store_keys(&self, url: &str, video_id: &str, scope: &str) -> Vec<String>;

    /// The platform's HTTP fast path (view → playurl → wbi → multi-page
    /// sampling for bilibili). `emit_partial` carries the orchestrator's
    /// is_current gate: the implementation calls it exactly once, when the
    /// partial metadata (the card the UI renders before formats exist) is
    /// ready, and returning `false` = superseded aborts the whole fast path
    /// (the pre-B21 `Ok(partial) if is_current()` arm).
    /// `emit_formats_progress` is deliberately ungated — per-sample batches
    /// fire as they complete and the frontend filters stale request ids.
    /// Returns `None` when even the partial metadata could not be fetched;
    /// `FastResolve.formats == None` means the orchestrator should run the
    /// generic yt-dlp fallback and [`Self::merge_fallback`].
    async fn fast_metadata(
        &self,
        ctx: &ResolveCtx<'_>,
        url: &str,
        emit_partial: &(dyn Fn(VideoMeta) -> bool + Send + Sync),
        emit_formats_progress: &(dyn Fn(VideoMeta) + Send + Sync),
    ) -> Option<FastResolve>;

    /// Fold a generic yt-dlp fallback result into the fast-path partial
    /// (pages/thumbnail/authoring from the fast path, formats from the
    /// fallback).
    fn merge_fallback(&self, partial: VideoMeta, fallback: VideoMeta) -> VideoMeta;

    /// What failed fast-path fetches leave behind for debugging — the
    /// orchestrator logs it with the resolve line. Bilibili returns the
    /// BV id; other platforms may return the URL or nothing.
    fn log_subject(&self, url: &str) -> Option<String>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_supported_url_is_canonicalized() {
        assert_eq!(
            require_supported("  https://www.bilibili.com/video/BV1xx411c7mD  ").unwrap(),
            "https://www.bilibili.com/video/BV1xx411c7mD"
        );
        assert!(require_supported("https://b23.tv/abc").is_ok());
    }

    #[test]
    fn youtube_single_video_url_is_canonicalized() {
        assert_eq!(
            require_supported("https://youtu.be/dQw4w9WgXcQ?t=42&list=PL123&si=abc").unwrap(),
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ"
        );
        assert_eq!(
            require_supported("https://www.youtube.com/shorts/dQw4w9WgXcQ").unwrap(),
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ"
        );
        assert_eq!(
            require_supported("https://www.youtube.com/watch?v=dQw4w9WgXcQ&list=PL1").unwrap(),
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ"
        );
    }

    #[test]
    fn youtube_collections_are_refused_with_a_specific_reason() {
        for url in [
            "https://www.youtube.com/playlist?list=PL123",
            "https://www.youtube.com/channel/UCabc",
            "https://www.youtube.com/@handle",
            "https://www.youtube.com/results?search_query=rust",
        ] {
            let message = require_supported(url).unwrap_err();
            assert!(message.contains("不是单个 YouTube 视频"), "got: {message}");
        }
        let invalid = require_supported("https://www.youtube.com/watch?v=short").unwrap_err();
        assert!(invalid.contains("有效的 YouTube"), "got: {invalid}");
    }

    /// The URL becomes an argv entry for yt-dlp, so an unvalidated one is both
    /// an option-injection and an "fetch any host" primitive.
    #[test]
    fn anything_else_is_refused() {
        for url in [
            "",
            "--version",
            "--config-locations=/tmp/x",
            "https://example.com/video",
            "http://127.0.0.1:8731/x.mp4",
            "file:///etc/passwd",
            "file://www.bilibili.com/video/BV1xx411c7mD",
            "ftp://www.bilibili.com/video/BV1xx411c7mD",
            "https://www.bilibili.com.evil.test/video/BV1",
        ] {
            assert!(
                require_supported(url).is_err(),
                "should have been refused: {url}"
            );
        }
    }

    /// The rejection surfaces verbatim in the UI, so it must speak user
    /// language; "MVP" is development jargon a downloader user should never
    /// have to parse.
    #[test]
    fn the_rejection_message_speaks_user_language() {
        let message = require_supported("https://example.com/video").unwrap_err();
        assert!(
            message.contains("当前版本"),
            "rejection must name the current version, got: {message}"
        );
        assert!(
            !message.contains("最小可行产品"),
            "dev jargon leaked into user copy: {message}"
        );
    }

    /// Only a login-required rejection reaches the owner; every other
    /// fast-path failure is a plain yt-dlp fallback and must leave the
    /// stored session alone.
    #[test]
    fn fast_path_errors_report_only_a_login_required_rejection() {
        let client = crate::test_http_client();
        let reported = std::sync::atomic::AtomicUsize::new(0);
        let hook = || {
            reported.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        };
        let ctx = ResolveCtx {
            client: &client,
            cookie_header: None,
            session_rejected: Some(&hook),
        };
        ctx.report_fast_path_error(&crate::bilibili_favorites::login_required_error());
        ctx.report_fast_path_error(&crate::error::AppError::Message(
            "view API code -404: 啥都木有".into(),
        ));
        ctx.report_fast_path_error(&crate::error::AppError::Io(std::io::Error::other(
            "connection reset",
        )));
        assert_eq!(
            reported.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "exactly the -101 rejection must reach the owner"
        );

        // No session to mark: reporting is a no-op, not a panic.
        let bare = ResolveCtx {
            client: &client,
            cookie_header: None,
            session_rejected: None,
        };
        bare.report_fast_path_error(&crate::bilibili_favorites::login_required_error());
    }
}
