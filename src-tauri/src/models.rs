use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum JobStatus {
    Pending,
    Running,
    Done,
    Failed,
    Paused,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobConflict {
    None,
    Active,
    Done,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub struct DownloadConflict {
    /// Same video/page is pending, running or paused (paused still blocks duplicates).
    pub downloading: bool,
    /// A completed job record exists for the same video/page/format.
    pub exists: bool,
    /// A matching output file is already on disk (even if the job record was removed).
    pub file_exists: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PageItem {
    pub index: u32,
    pub title: String,
    pub page_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FormatOption {
    pub format_id: String,
    pub label: String,
    pub height: Option<u32>,
    pub fps: Option<u32>,
    /// Approximate total bitrate (kbps) from yt-dlp `tbr`; used for sort/default.
    #[serde(default)]
    pub tbr: Option<f64>,
    /// True when this audio stream is lossless (FLAC). Structured so the UI
    /// doesn't gate FLAC on label text.
    #[serde(default)]
    pub hires: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VideoMeta {
    pub id: String,
    pub title: String,
    pub uploader: Option<String>,
    pub thumbnail: Option<String>,
    /// Source duration in seconds from resolve; stored on jobs for history.
    #[serde(default)]
    pub duration_secs: Option<u64>,
    pub webpage_url: String,
    pub pages: Vec<PageItem>,
    pub formats: Vec<FormatOption>,
    /// Audio-only formats for the app's audio-only mode; empty when unavailable.
    #[serde(default)]
    pub audio_formats: Vec<FormatOption>,
    pub platform: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpaceVideoItem {
    pub bvid: String,
    pub title: String,
    pub duration_secs: u64,
    pub play: Option<u64>,
    pub pubdate: i64,
    pub cover: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpacePage {
    pub items: Vec<SpaceVideoItem>,
    pub total: u64,
    pub degraded: bool,
    /// Whether another page exists after this one. The flat-playlist fallback
    /// cannot know the real total, so the UI must key "load more" off this
    /// flag instead of comparing `items.len()` against `total`.
    pub has_more: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpaceInfo {
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FavoriteFolder {
    pub id: u64,
    pub title: String,
    pub media_count: u64,
    pub is_private: bool,
    pub cover: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CollectionVideoItem {
    pub bvid: String,
    pub title: String,
    pub cover: Option<String>,
    pub duration_secs: u64,
    pub uploader: Option<String>,
    pub play: Option<u64>,
    pub timestamp: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FavoritePage {
    pub items: Vec<CollectionVideoItem>,
    pub folder_total: u64,
    pub has_more: bool,
    pub limit_reached: bool,
    pub skipped_count: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WatchLaterPage {
    pub items: Vec<CollectionVideoItem>,
    pub total: u64,
    pub skipped_count: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct YoutubeVideoItem {
    pub video_id: String,
    pub title: String,
    pub duration_secs: Option<u64>,
    pub cover: Option<String>,
    pub uploader: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct YoutubeListPage {
    pub title: String,
    pub uploader: String,
    pub items: Vec<YoutubeVideoItem>,
    pub total: Option<u64>,
    pub has_more: bool,
}

/// One playlist reference from a channel's `/playlists` tab.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct YoutubePlaylistItem {
    pub list_id: String,
    pub title: String,
    pub cover: Option<String>,
}

/// One page of a channel's `/playlists` tab: playlist references, not videos.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct YoutubePlaylistPage {
    pub title: String,
    pub uploader: String,
    pub items: Vec<YoutubePlaylistItem>,
    pub total: Option<u64>,
    pub has_more: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct YoutubeBatchItem {
    pub video_id: String,
    pub title: String,
    #[serde(default)]
    pub cover: Option<String>,
    #[serde(default)]
    pub duration_secs: Option<u64>,
    #[serde(default)]
    pub uploader: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct YoutubeBatchEnqueueFailed {
    pub video_id: String,
    pub error: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct YoutubeBatchEnqueueResult {
    pub enqueued: u32,
    pub skipped_existing: u32,
    pub skipped_active: u32,
    pub failed: Vec<YoutubeBatchEnqueueFailed>,
}

/// Classification of a user-pasted URL; drives the home page's video/list split.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum UrlKind {
    Video,
    Space { mid: u64 },
    // Host is space.bilibili.com but the mid segment is missing/non-numeric.
    InvalidSpace,
    YoutubePlaylist { list_id: String },
    YoutubeChannel { channel: String, tab: String },
    InvalidYoutubeLink,
    Unknown,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DownloadJob {
    pub id: String,
    pub url: String,
    pub video_id: String,
    pub page_index: u32,
    pub format_id: String,
    /// Some("m4a" | "mp3" | "flac") for audio-only jobs; None = video.
    #[serde(default)]
    pub audio_format: Option<String>,
    pub title: String,
    /// Uploader name captured at enqueue time; the filename prediction for
    /// `%(uploader)s` templates must use the same value as the conflict check.
    #[serde(default)]
    pub uploader: String,
    pub output_template: String,
    pub status: JobStatus,
    pub progress: f64,
    pub error: Option<String>,
    pub output_path: Option<String>,
    /// Cover image URL captured at enqueue time (None for legacy rows).
    #[serde(default)]
    pub thumbnail_url: Option<String>,
    /// Source duration in seconds captured at enqueue time.
    #[serde(default)]
    pub duration_secs: Option<u64>,
    /// Output file size in bytes, filled when the job finishes.
    #[serde(default)]
    pub file_size: Option<u64>,
    /// Row creation time (SQLite UTC datetime), exposed for history grouping.
    #[serde(default)]
    pub created_at: Option<String>,
    /// Row's last write time (SQLite UTC datetime; rows written by this
    /// version carry millisecond precision "YYYY-MM-DD HH:MM:SS.SSS", legacy
    /// rows only seconds): the completion or failure time for terminal rows,
    /// exposed so the queue can rank the recent-completed and recent-failed
    /// sections against each other.
    #[serde(default)]
    pub updated_at: Option<String>,
    /// Batch this job belongs to (multi-P enqueue or one space batch call).
    /// None for single-job enqueues and legacy rows.
    #[serde(default)]
    pub batch_id: Option<String>,
    /// Source platform derived by the backend at enqueue time.
    #[serde(default = "default_platform")]
    pub platform: String,
    /// Offline package outcome of a Bilibili video job (None until generated;
    /// YouTube jobs, audio-only jobs and legacy rows carry None).
    #[serde(default)]
    pub package: Option<OfflinePackage>,
}

/// One artifact kind of the Bilibili offline package.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PackageArtifactKind {
    Subtitle,
    Danmaku,
    Cover,
    Nfo,
}

/// Outcome for one offline-package artifact: `skipped` = nothing to do or a
/// prerequisite is missing (e.g. not logged in), `failed` = tried and did
/// not land.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PackageArtifactStatus {
    Done,
    Skipped,
    Failed,
}

/// One artifact's outcome in the offline package manifest. `files` are bare
/// file names (no directory) beside the video; `message` carries the
/// user-facing reason for a skip or failure.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PackageArtifact {
    pub kind: PackageArtifactKind,
    pub status: PackageArtifactStatus,
    #[serde(default)]
    pub files: Vec<String>,
    #[serde(default)]
    pub message: Option<String>,
}

/// The offline package manifest persisted with a Bilibili video job.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct OfflinePackage {
    pub artifacts: Vec<PackageArtifact>,
    #[serde(default)]
    pub generated_at: Option<String>,
}

/// Missing platform in persisted/legacy JSON means a Bilibili job: the only
/// source that existed before multi-platform support.
fn default_platform() -> String {
    "bilibili".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppSettings {
    pub save_dir: String,
    pub concurrency: u32,
    pub filename_template: String,
    pub skip_existing: bool,
    /// Opt-in background download of new releases (设置 → 关于「自动更新」).
    /// Missing in settings.json written before this field existed = disabled.
    #[serde(default)]
    pub auto_update_enabled: bool,
    /// Opt-in Bilibili offline package (设置 → 下载「离线包」): subtitles,
    /// danmaku ASS, cover and NFO written beside each downloaded video.
    /// Missing in settings.json written before this field existed = disabled.
    #[serde(default)]
    pub offline_package_enabled: bool,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            save_dir: String::new(),
            concurrency: 3,
            filename_template: "%(title)s.%(ext)s".into(),
            skip_existing: true,
            auto_update_enabled: false,
            offline_package_enabled: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AuthStatus {
    LoggedOut,
    LoggedIn,
    PossiblyExpired,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CancelAllResult {
    pub cancelled: u32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub errors: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PauseAllResult {
    pub paused: u32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub errors: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ResumeAllResult {
    pub resumed: u32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub errors: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ClearFinishedResult {
    pub cleared: u64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct BatchEnqueueItem {
    pub bvid: String,
    pub title: String,
    /// Cover image URL stored with the job for the history page.
    #[serde(default)]
    pub cover: Option<String>,
    /// Source duration in seconds stored with the job for the history page.
    #[serde(default)]
    pub duration_secs: Option<u64>,
    /// Per-item uploader for mixed-creator batches; falls back to the batch
    /// args uploader when absent or blank.
    #[serde(default)]
    pub uploader: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct BatchEnqueueFailed {
    pub bvid: String,
    pub error: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct BatchEnqueueResult {
    pub enqueued: u32,
    pub skipped_existing: u32,
    pub skipped_active: u32,
    pub failed: Vec<BatchEnqueueFailed>,
}

#[cfg(test)]
mod url_kind_tests {
    use super::*;

    #[test]
    fn url_kind_serializes_tagged() {
        let v = serde_json::to_value(UrlKind::Space { mid: 470995011 }).unwrap();
        assert_eq!(v["kind"], "space");
        assert_eq!(v["mid"], 470995011);
        assert_eq!(
            serde_json::to_value(UrlKind::Video).unwrap()["kind"],
            "video"
        );
        assert_eq!(
            serde_json::to_value(UrlKind::Unknown).unwrap()["kind"],
            "unknown"
        );
        assert_eq!(
            serde_json::to_value(UrlKind::YoutubePlaylist {
                list_id: "PL123".into(),
            })
            .unwrap(),
            serde_json::json!({"kind": "youtube_playlist", "list_id": "PL123"})
        );
        assert_eq!(
            serde_json::to_value(UrlKind::YoutubeChannel {
                channel: "@somechannel".into(),
                tab: "videos".into(),
            })
            .unwrap(),
            serde_json::json!({
                "kind": "youtube_channel",
                "channel": "@somechannel",
                "tab": "videos"
            })
        );
        assert_eq!(
            serde_json::to_value(UrlKind::InvalidYoutubeLink).unwrap()["kind"],
            "invalid_youtube_link"
        );
    }
}

#[cfg(test)]
mod wire_contract_tests {
    use super::*;
    use crate::activity_log::LogFileInfo;
    use crate::commands::{EngineVersions, ResolveMetaEvent};

    /// B7 wire contract: every wire-facing type is serialized here and
    /// compared against the golden fixture at src/types.contract.json — the
    /// same fixture the TS-side contract test (src/typesContract.test.ts)
    /// validates the TS mirrors against. Covers the snake_case domain
    /// structs, the camelCase command-result/event shapes (the
    /// `rename_all = "camelCase"` family — exactly the manual-sync drift
    /// class), and the string enums' value sets. A field rename, a new
    /// field, or a dropped field on either side turns one of the tests red.
    /// Update the fixture deliberately if the wire format genuinely
    /// changed.
    fn contract() -> serde_json::Value {
        serde_json::from_str(include_str!("../../src/types.contract.json"))
            .expect("src/types.contract.json must be valid JSON")
    }

    fn assert_matches_fixture<T: Serialize>(key: &str, sample: &T) {
        let actual = serde_json::to_value(sample).expect("wire sample must serialize");
        assert_eq!(
            actual,
            contract()[key],
            "`{key}` wire shape drifted from src/types.contract.json; \
             update the fixture deliberately if the wire format changed"
        );
    }

    #[test]
    fn wire_contracts_match_the_golden_fixture() {
        let page = PageItem {
            index: 1,
            title: "第一分P".into(),
            page_id: "p1".into(),
        };
        let format = FormatOption {
            format_id: "80".into(),
            label: "1080P 高清".into(),
            height: Some(1080),
            fps: Some(30),
            tbr: Some(2000.5),
            hires: false,
        };
        let fmts = vec![format.clone()];
        assert_matches_fixture("PageItem", &page);
        assert_matches_fixture("FormatOption", &format);

        let meta = VideoMeta {
            id: "BV1xx411c7mD".into(),
            title: "示例视频标题".into(),
            uploader: Some("示例UP主".into()),
            thumbnail: Some("https://i0.hdslb.com/bfs/archive/sample.jpg".into()),
            duration_secs: Some(300),
            webpage_url: "https://www.bilibili.com/video/BV1xx411c7mD".into(),
            pages: vec![page],
            formats: fmts.clone(),
            audio_formats: Vec::new(),
            platform: "bilibili".into(),
        };
        assert_matches_fixture("VideoMeta", &meta);

        let job = DownloadJob {
            id: "job-1764000000000000000-1".into(),
            url: "https://www.bilibili.com/video/BV1xx411c7mD".into(),
            video_id: "BV1xx411c7mD".into(),
            page_index: 1,
            format_id: "80".into(),
            audio_format: None,
            title: "示例视频标题".into(),
            uploader: "示例UP主".into(),
            output_template: "%(title)s [%(id)s].%(ext)s".into(),
            status: JobStatus::Done,
            progress: 1.0,
            error: None,
            output_path: Some("/downloads/示例视频标题 [BV1xx411c7mD].mp4".into()),
            thumbnail_url: Some("https://i0.hdslb.com/bfs/archive/sample.jpg".into()),
            duration_secs: Some(300),
            file_size: Some(104857600),
            created_at: Some("2026-01-01 00:00:00".into()),
            updated_at: Some("2026-01-01 00:00:00".into()),
            batch_id: None,
            platform: "bilibili".into(),
            package: Some(OfflinePackage {
                artifacts: vec![PackageArtifact {
                    kind: PackageArtifactKind::Subtitle,
                    status: PackageArtifactStatus::Done,
                    files: vec!["示例视频标题 [BV1xx411c7mD].zh-Hans.srt".into()],
                    message: None,
                }],
                generated_at: Some("2026-12-30 00:00:00".into()),
            }),
        };
        assert_matches_fixture("DownloadJob", &job);

        let package_artifact = PackageArtifact {
            kind: PackageArtifactKind::Subtitle,
            status: PackageArtifactStatus::Skipped,
            files: Vec::new(),
            message: Some("未登录，未下载字幕".into()),
        };
        assert_matches_fixture("PackageArtifact", &package_artifact);
        assert_matches_fixture(
            "OfflinePackage",
            &OfflinePackage {
                artifacts: vec![package_artifact],
                generated_at: Some("2026-12-30 00:00:00".into()),
            },
        );

        assert_matches_fixture(
            "AppSettings",
            &AppSettings {
                save_dir: "/downloads".into(),
                concurrency: 2,
                filename_template: "%(title)s [%(id)s].%(ext)s".into(),
                skip_existing: true,
                auto_update_enabled: false,
                offline_package_enabled: false,
            },
        );
        assert_matches_fixture(
            "UpdateStatus",
            &crate::updater::UpdateStatus {
                revision: 7,
                phase: crate::updater::UpdatePhase::Available,
                error_kind: None,
                current_version: "0.4.10".into(),
                available_version: Some("1.2.3".into()),
                notes: Some("修复若干问题".into()),
                progress: None,
                auto_update_enabled: false,
                supported: true,
                active_jobs: 1,
            },
        );
        assert_matches_fixture(
            "DownloadConflict",
            &DownloadConflict {
                downloading: true,
                exists: false,
                file_exists: false,
            },
        );

        let space_item = SpaceVideoItem {
            bvid: "BV1xx411c7mD".into(),
            title: "空间视频".into(),
            duration_secs: 300,
            play: Some(12345),
            pubdate: 1700000000,
            cover: Some("https://i0.hdslb.com/bfs/archive/space.jpg".into()),
        };
        assert_matches_fixture("SpaceVideoItem", &space_item);
        assert_matches_fixture(
            "SpacePage",
            &SpacePage {
                items: vec![space_item],
                total: 10,
                degraded: false,
                has_more: true,
            },
        );
        assert_matches_fixture(
            "SpaceInfo",
            &SpaceInfo {
                name: "某UP主".into(),
            },
        );
        let collection_item = CollectionVideoItem {
            bvid: "BV1xx411c7mD".into(),
            title: "示例收藏视频".into(),
            cover: Some("https://i0.hdslb.com/bfs/archive/fav.jpg".into()),
            duration_secs: 300,
            uploader: Some("示例UP主".into()),
            play: Some(12345),
            timestamp: Some(1700000000),
        };
        assert_matches_fixture(
            "FavoriteFolder",
            &FavoriteFolder {
                id: 12345,
                title: "示例收藏夹".into(),
                media_count: 25,
                is_private: true,
                cover: Some("https://i0.hdslb.com/bfs/archive/folder.jpg".into()),
            },
        );
        assert_matches_fixture("CollectionVideoItem", &collection_item);
        assert_matches_fixture(
            "FavoritePage",
            &FavoritePage {
                items: vec![collection_item.clone()],
                folder_total: 25,
                has_more: true,
                limit_reached: false,
                skipped_count: 1,
            },
        );
        assert_matches_fixture(
            "WatchLaterPage",
            &WatchLaterPage {
                items: vec![collection_item],
                total: 3,
                skipped_count: 0,
            },
        );
        let yt_item = YoutubeVideoItem {
            video_id: "dQw4w9WgXcQ".into(),
            title: "示例视频".into(),
            duration_secs: Some(212),
            cover: Some("https://i.ytimg.com/vi/dQw4w9WgXcQ/hqdefault.jpg".into()),
            uploader: Some("Example Channel".into()),
        };
        assert_matches_fixture("YoutubeVideoItem", &yt_item);
        assert_matches_fixture(
            "YoutubeListPage",
            &YoutubeListPage {
                title: "示例播放列表".into(),
                uploader: "Example Channel".into(),
                items: vec![YoutubeVideoItem {
                    video_id: "dQw4w9WgXcQ".into(),
                    title: "示例视频".into(),
                    duration_secs: Some(212),
                    cover: Some("https://i.ytimg.com/vi/dQw4w9WgXcQ/hqdefault.jpg".into()),
                    uploader: Some("Example Channel".into()),
                }],
                total: Some(25),
                has_more: true,
            },
        );
        let yt_playlist_item = YoutubePlaylistItem {
            list_id: "PLSo-C2L8kdSNq9lwnW_w9StHNPk13FS3F".into(),
            title: "示例列表".into(),
            cover: Some("https://i.ytimg.com/vi/3T52mAOSX0E/hqdefault.jpg".into()),
        };
        assert_matches_fixture("YoutubePlaylistItem", &yt_playlist_item);
        assert_matches_fixture(
            "YoutubePlaylistPage",
            &YoutubePlaylistPage {
                title: "示例频道 - Playlists".into(),
                uploader: "Example Channel".into(),
                items: vec![yt_playlist_item],
                total: None,
                has_more: true,
            },
        );
        assert_matches_fixture(
            "YoutubeBatchItem",
            &YoutubeBatchItem {
                video_id: "dQw4w9WgXcQ".into(),
                title: "示例视频".into(),
                cover: Some("https://i.ytimg.com/vi/dQw4w9WgXcQ/hqdefault.jpg".into()),
                duration_secs: Some(212),
                uploader: Some("Example Channel".into()),
            },
        );
        assert_matches_fixture(
            "YoutubeBatchEnqueueFailed",
            &YoutubeBatchEnqueueFailed {
                video_id: "bad".into(),
                error: "无效的视频 ID".into(),
            },
        );
        assert_matches_fixture(
            "YoutubeBatchEnqueueResult",
            &YoutubeBatchEnqueueResult {
                enqueued: 2,
                skipped_existing: 1,
                skipped_active: 0,
                failed: vec![YoutubeBatchEnqueueFailed {
                    video_id: "bad".into(),
                    error: "无效的视频 ID".into(),
                }],
            },
        );

        // Tagged enum: each variant's `kind` literal must match the fixture
        // entries (the TS union mirrors them one-for-one).
        let kinds = vec![
            serde_json::to_value(UrlKind::Video).unwrap(),
            serde_json::to_value(UrlKind::Space { mid: 12345 }).unwrap(),
            serde_json::to_value(UrlKind::InvalidSpace).unwrap(),
            serde_json::to_value(UrlKind::YoutubePlaylist {
                list_id: "PL123".into(),
            })
            .unwrap(),
            serde_json::to_value(UrlKind::YoutubeChannel {
                channel: "@somechannel".into(),
                tab: "videos".into(),
            })
            .unwrap(),
            serde_json::to_value(UrlKind::InvalidYoutubeLink).unwrap(),
            serde_json::to_value(UrlKind::Unknown).unwrap(),
        ];
        let fixture_kinds = contract()["UrlKind"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        assert_eq!(
            serde_json::Value::Array(kinds),
            serde_json::Value::Array(fixture_kinds),
            "UrlKind variants drifted from the fixture"
        );
    }

    #[test]
    fn camelcase_command_shapes_match_the_golden_fixture() {
        assert_matches_fixture(
            "EngineVersions",
            &EngineVersions {
                yt_dlp: "2026.11.23".into(),
                ffmpeg: "9.0.2".into(),
                deno: "2.9.9".into(),
            },
        );
        assert_matches_fixture(
            "CancelAllResult",
            &CancelAllResult {
                cancelled: 2,
                errors: vec!["一个失败原因".into()],
            },
        );
        assert_matches_fixture(
            "PauseAllResult",
            &PauseAllResult {
                paused: 2,
                errors: vec!["一个失败原因".into()],
            },
        );
        assert_matches_fixture(
            "ResumeAllResult",
            &ResumeAllResult {
                resumed: 2,
                errors: vec!["一个失败原因".into()],
            },
        );
        assert_matches_fixture(
            "BatchEnqueueResult",
            &BatchEnqueueResult {
                enqueued: 3,
                skipped_existing: 1,
                skipped_active: 0,
                failed: vec![BatchEnqueueFailed {
                    bvid: "BV1bad".into(),
                    error: "无效的视频 ID".into(),
                }],
            },
        );
    }

    #[test]
    fn event_and_enum_shapes_match_the_golden_fixture() {
        assert_matches_fixture(
            "ResolveMetaEvent",
            &ResolveMetaEvent {
                request_id: 7,
                meta: VideoMeta {
                    id: "BV1xx411c7mD".into(),
                    title: "示例视频标题".into(),
                    uploader: Some("示例UP主".into()),
                    thumbnail: Some("https://i0.hdslb.com/bfs/archive/sample.jpg".into()),
                    duration_secs: Some(300),
                    webpage_url: "https://www.bilibili.com/video/BV1xx411c7mD".into(),
                    pages: Vec::new(),
                    formats: Vec::new(),
                    audio_formats: Vec::new(),
                    platform: "bilibili".into(),
                },
            },
        );
        assert_matches_fixture(
            "LogFileInfo",
            &LogFileInfo {
                name: "app.log".into(),
                size: 104857600,
                modified_secs: 1764000000,
            },
        );

        // String enums: the value set itself is part of the wire contract.
        let status_values: Vec<serde_json::Value> = [
            JobStatus::Pending,
            JobStatus::Running,
            JobStatus::Done,
            JobStatus::Failed,
            JobStatus::Paused,
        ]
        .iter()
        .map(|v| serde_json::to_value(v).unwrap())
        .collect();
        assert_eq!(
            status_values,
            contract()["JobStatus"]
                .as_array()
                .cloned()
                .unwrap_or_default(),
            "JobStatus value set drifted from the fixture"
        );
        let auth_values: Vec<serde_json::Value> = [
            AuthStatus::LoggedOut,
            AuthStatus::LoggedIn,
            AuthStatus::PossiblyExpired,
        ]
        .iter()
        .map(|v| serde_json::to_value(v).unwrap())
        .collect();
        assert_eq!(
            auth_values,
            contract()["AuthStatus"]
                .as_array()
                .cloned()
                .unwrap_or_default(),
            "AuthStatus value set drifted from the fixture"
        );
        let kind_values: Vec<serde_json::Value> = [
            PackageArtifactKind::Subtitle,
            PackageArtifactKind::Danmaku,
            PackageArtifactKind::Cover,
            PackageArtifactKind::Nfo,
        ]
        .iter()
        .map(|v| serde_json::to_value(v).unwrap())
        .collect();
        assert_eq!(
            kind_values,
            contract()["PackageArtifactKind"]
                .as_array()
                .cloned()
                .unwrap_or_default(),
            "PackageArtifactKind value set drifted from the fixture"
        );
        let package_status_values: Vec<serde_json::Value> = [
            PackageArtifactStatus::Done,
            PackageArtifactStatus::Skipped,
            PackageArtifactStatus::Failed,
        ]
        .iter()
        .map(|v| serde_json::to_value(v).unwrap())
        .collect();
        assert_eq!(
            package_status_values,
            contract()["PackageArtifactStatus"]
                .as_array()
                .cloned()
                .unwrap_or_default(),
            "PackageArtifactStatus value set drifted from the fixture"
        );
    }
    #[test]
    fn missing_platform_defaults_to_bilibili_on_deserialize() {
        let value = serde_json::json!({
            "id": "job-1",
            "url": "https://www.bilibili.com/video/BV1xx",
            "video_id": "BV1xx",
            "page_index": 1,
            "format_id": "80",
            "audio_format": null,
            "title": "demo",
            "uploader": "",
            "output_template": "%(title)s.%(ext)s",
            "status": "done",
            "progress": 1.0,
            "error": null,
            "output_path": null,
            "thumbnail_url": null,
            "duration_secs": null,
            "file_size": null,
            "created_at": null
        });
        let job: DownloadJob = serde_json::from_value(value).unwrap();
        assert_eq!(job.platform, "bilibili");
        assert!(job.batch_id.is_none());
        assert!(job.updated_at.is_none());
    }
}
