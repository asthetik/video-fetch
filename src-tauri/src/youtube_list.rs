use serde_json::Value;

use crate::error::{AppError, AppResult};
use crate::models::{YoutubeListPage, YoutubeVideoItem};
use crate::ytdlp::{DownloadChildren, METADATA_TIMEOUT, WAIT_EXIT_GRACE, YtDlpConfig};

pub const YOUTUBE_LIST_PAGE_SIZE: u32 = 50;
/// Bound the page number so a malformed IPC payload cannot ask for an
/// unbounded `--playlist-items` window or an impractically deep extraction.
pub const MAX_YOUTUBE_LIST_PAGE: u32 = 100;

/// 1-based inclusive `--playlist-items` window for a page of 50 items.
pub fn page_window(page: u32) -> AppResult<(u64, u64)> {
    if page == 0 || page > MAX_YOUTUBE_LIST_PAGE {
        return Err(AppError::Message("YouTube 列表页码无效".into()));
    }
    let start = u64::from(page - 1) * u64::from(YOUTUBE_LIST_PAGE_SIZE) + 1;
    let end = u64::from(page) * u64::from(YOUTUBE_LIST_PAGE_SIZE);
    Ok((start, end))
}

pub(crate) fn normalize_youtube_cover(url: &str) -> Option<String> {
    let normalized = crate::space::normalize_cover(url);
    let parsed = url::Url::parse(&normalized).ok()?;
    if parsed.scheme() != "https" {
        return None;
    }
    let host = parsed.host_str()?.to_ascii_lowercase();
    if host == "img.youtube.com" || host.ends_with(".ytimg.com") {
        Some(normalized)
    } else {
        None
    }
}

fn entry_cover(entry: &Value) -> Option<String> {
    let from_thumbs = entry
        .get("thumbnails")
        .and_then(Value::as_array)
        .and_then(|thumbs| {
            thumbs.iter().rev().find_map(|thumb| {
                thumb
                    .get("url")
                    .and_then(Value::as_str)
                    .filter(|url| !url.is_empty())
                    .and_then(normalize_youtube_cover)
            })
        });
    from_thumbs.or_else(|| {
        entry
            .get("thumbnail")
            .and_then(Value::as_str)
            .filter(|url| !url.is_empty())
            .and_then(normalize_youtube_cover)
    })
}

fn entry_duration(entry: &Value) -> Option<u64> {
    let value = entry.get("duration")?;
    value.as_u64().or_else(|| {
        value
            .as_f64()
            .filter(|secs| secs.is_finite() && *secs >= 0.0)
            .map(|secs| secs.round() as u64)
    })
}

fn first_non_empty_str<'a>(value: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter().find_map(|key| {
        value
            .get(*key)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
    })
}

fn entry_uploader(entry: &Value) -> Option<String> {
    first_non_empty_str(entry, &["uploader", "channel"]).map(str::to_string)
}

/// Parse the flat-playlist JSON returned by yt-dlp into one list page.
///
/// Entries must carry a canonical 11-character video id; malformed rows and
/// nested collection entries are dropped, and repeated ids collapse to their
/// first occurrence. Without `playlist_count`, `has_more` is inferred from
/// whether the requested window came back full (matching the Bilibili space
/// flat-list fallback semantics).
pub fn parse_flat_playlist(v: &Value, start: u64, end: u64) -> AppResult<YoutubeListPage> {
    let page_size = end.saturating_sub(start) + 1;
    let title = v
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let uploader = first_non_empty_str(v, &["uploader", "channel"])
        .unwrap_or("")
        .to_string();

    let mut items = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let entries = v.get("entries").and_then(Value::as_array);
    let raw_count = entries.map_or(0, |entries| entries.len() as u64);
    if let Some(entries) = entries {
        for entry in entries {
            if entry.get("_type").and_then(Value::as_str) == Some("playlist")
                || entry
                    .get("ie_key")
                    .and_then(Value::as_str)
                    .is_some_and(|key| key != "Youtube")
            {
                continue;
            }
            let Some(id) = entry
                .get("id")
                .and_then(Value::as_str)
                .filter(|id| crate::platform::is_youtube_video_id(id))
            else {
                continue;
            };
            if !seen.insert(id.to_string()) {
                continue;
            }
            let title = entry
                .get("title")
                .and_then(Value::as_str)
                .filter(|title| !title.is_empty())
                .unwrap_or(id)
                .to_string();
            items.push(YoutubeVideoItem {
                video_id: id.to_string(),
                title,
                duration_secs: entry_duration(entry),
                cover: entry_cover(entry),
                uploader: entry_uploader(entry),
            });
        }
    }

    let known_total = v.get("playlist_count").and_then(Value::as_u64);
    let full_page = raw_count >= page_size;
    let max_end = u64::from(MAX_YOUTUBE_LIST_PAGE) * u64::from(YOUTUBE_LIST_PAGE_SIZE);
    let has_more = end < max_end
        && match known_total {
            Some(count) => end < count,
            None => full_page,
        };
    Ok(YoutubeListPage {
        title,
        uploader,
        items,
        total: known_total,
        has_more,
    })
}

/// Fetch one page of a canonical playlist/channel URL through yt-dlp's
/// `--flat-playlist -J` path. Uses the bundled Deno runtime and never reads or
/// materializes Bilibili cookies.
pub async fn fetch_collection_via_ytdlp(
    children: &DownloadChildren,
    cfg: &YtDlpConfig,
    canonical_url: &str,
    start: u64,
    end: u64,
) -> AppResult<YoutubeListPage> {
    if !cfg.yt_dlp_path.exists() {
        return Err(AppError::Message(crate::ytdlp::missing_yt_dlp_message()));
    }
    crate::ytdlp::ensure_js_runtime_ready(cfg).await?;

    let mut cmd = crate::ytdlp::cfg_command(cfg, None, true);
    cmd.arg("--flat-playlist")
        .arg("-J")
        .arg("--playlist-items")
        .arg(format!("{start}:{end}"));
    crate::ytdlp::arg_url(&mut cmd, canonical_url);

    let output = crate::ytdlp::run_registered_output(
        children,
        "list:youtube",
        cmd,
        METADATA_TIMEOUT,
        WAIT_EXIT_GRACE,
    )
    .await?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        tracing::warn!(
            target: "core",
            "youtube list 原始错误: {}",
            crate::activity_log::clean_log_message(&stderr)
        );
        return Err(AppError::Message(crate::ytdlp::youtube_list_error_message(
            &stderr,
        )));
    }
    let value: Value = serde_json::from_slice(&output.stdout)
        .map_err(|_| AppError::Message("YouTube 列表响应解析失败，请重试".into()))?;
    parse_flat_playlist(&value, start, end)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn page_window_is_one_based_and_bounded() {
        assert_eq!(page_window(1).unwrap(), (1, 50));
        assert_eq!(page_window(2).unwrap(), (51, 100));
        assert_eq!(page_window(MAX_YOUTUBE_LIST_PAGE).unwrap(), (4951, 5000));
        assert!(page_window(0).is_err());
        assert!(page_window(MAX_YOUTUBE_LIST_PAGE + 1).is_err());
    }

    #[test]
    fn parses_playlist_entries_filters_bad_ids_dedupes_and_picks_cover_host() {
        let v = serde_json::json!({
            "title": "demo playlist",
            "uploader": "Demo Channel",
            "playlist_count": 120,
            "entries": [
                {
                    "id": "dQw4w9WgXcQ",
                    "title": "first",
                    "duration": 212,
                    "uploader": "Channel A",
                    "thumbnails": [
                        {"url": "https://i.ytimg.com/vi/dQw4w9WgXcQ/default.jpg"},
                        {"url": "http://i.ytimg.com/vi/dQw4w9WgXcQ/hqdefault.jpg"}
                    ]
                },
                {"id": "short", "title": "bad id"},
                {"_type": "playlist", "id": "abcdefghijk", "title": "nested playlist"},
                {"_type": "url", "ie_key": "YoutubeTab", "id": "ABCDEFGHIJL", "title": "nested tab"},
                {"id": "dQw4w9WgXcQ", "title": "duplicate"},
                {"id": "abcdefghijk", "title": "", "duration": 61.6, "uploader": null, "channel": "Channel B"},
                {"id": "ABCDEFGHIJK", "title": "case sensitive", "thumbnail": "//img.youtube.com/vi/ABCDEFGHIJK/0.jpg"}
            ]
        });
        let page = parse_flat_playlist(&v, 1, 50).unwrap();
        assert_eq!(page.title, "demo playlist");
        assert_eq!(page.uploader, "Demo Channel");
        assert_eq!(page.total, Some(120));
        assert!(page.has_more);
        assert_eq!(page.items.len(), 3);
        assert_eq!(page.items[0].video_id, "dQw4w9WgXcQ");
        assert_eq!(page.items[0].duration_secs, Some(212));
        assert_eq!(page.items[0].uploader.as_deref(), Some("Channel A"));
        assert_eq!(
            page.items[0].cover.as_deref(),
            Some("https://i.ytimg.com/vi/dQw4w9WgXcQ/hqdefault.jpg")
        );
        assert_eq!(page.items[1].title, "abcdefghijk");
        assert_eq!(page.items[1].duration_secs, Some(62));
        assert_eq!(page.items[1].uploader.as_deref(), Some("Channel B"));
        assert_eq!(
            page.items[2].cover.as_deref(),
            Some("https://img.youtube.com/vi/ABCDEFGHIJK/0.jpg")
        );
        let bad_cover = serde_json::json!({
            "entries": [{
                "id": "dQw4w9WgXcQ",
                "title": "x",
                "thumbnail": "https://evil.example/cover.jpg"
            }]
        });
        assert_eq!(
            parse_flat_playlist(&bad_cover, 1, 50).unwrap().items[0].cover,
            None
        );
        let mixed_thumbs = serde_json::json!({
            "entries": [{
                "id": "dQw4w9WgXcQ",
                "title": "x",
                "thumbnails": [
                    {"url": "https://i.ytimg.com/vi/dQw4w9WgXcQ/hqdefault.jpg"},
                    {"url": "https://evil.example/cover.jpg"}
                ]
            }]
        });
        assert_eq!(
            parse_flat_playlist(&mixed_thumbs, 1, 50).unwrap().items[0]
                .cover
                .as_deref(),
            Some("https://i.ytimg.com/vi/dQw4w9WgXcQ/hqdefault.jpg")
        );
    }

    #[test]
    fn missing_playlist_count_infers_has_more_from_full_window() {
        let full: Vec<Value> = (0..50)
            .map(|i| {
                serde_json::json!({
                    "id": format!("vid{i:08}"),
                    "title": format!("v{i}")
                })
            })
            .collect();
        let v = serde_json::json!({"title": "channel", "channel": "Uploader", "entries": full});
        let page = parse_flat_playlist(&v, 1, 50).unwrap();
        assert_eq!(page.total, None);
        assert_eq!(page.uploader, "Uploader");
        assert_eq!(page.items.len(), 50);
        assert!(page.has_more, "a full 50-item window implies more");

        let short = serde_json::json!({"entries": [{"id": "dQw4w9WgXcQ", "title": "one"}]});
        let page = parse_flat_playlist(&short, 1, 50).unwrap();
        assert_eq!(page.total, None);
        assert_eq!(page.items.len(), 1);
        assert!(!page.has_more);

        let exact = serde_json::json!({"playlist_count": 1, "entries": [{"id": "dQw4w9WgXcQ"}]});
        let page = parse_flat_playlist(&exact, 1, 50).unwrap();
        assert_eq!(page.items[0].title, "dQw4w9WgXcQ");
        assert!(!page.has_more);
        assert_eq!(page.items[0].cover, None);
        assert_eq!(page.items[0].duration_secs, None);
        assert_eq!(page.items[0].uploader, None);

        // A filtered/duplicate row still occupied a slot in the raw window:
        // a full 50-row page must keep has_more true.
        let mut full_with_dupes: Vec<Value> = (0..49)
            .map(|i| serde_json::json!({"id": format!("vid{i:08}")}))
            .collect();
        full_with_dupes.push(serde_json::json!({"id": "vid00000000"}));
        let v = serde_json::json!({"entries": full_with_dupes});
        let page = parse_flat_playlist(&v, 1, 50).unwrap();
        assert_eq!(page.items.len(), 49);
        assert!(page.has_more);

        let empty = serde_json::json!({"title": "empty", "entries": []});
        let page = parse_flat_playlist(&empty, 1, 50).unwrap();
        assert!(page.items.is_empty());
        assert!(!page.has_more);
        assert_eq!(page.title, "empty");

        let second = serde_json::json!({"playlist_count": 120, "entries": [{"id": "dQw4w9WgXcQ"}]});
        let page = parse_flat_playlist(&second, 51, 100).unwrap();
        assert_eq!(page.total, Some(120));
        assert!(page.has_more, "120 > 100 means another page exists");

        let exact_end = serde_json::json!({"playlist_count": 50, "entries": []});
        let page = parse_flat_playlist(&exact_end, 1, 50).unwrap();
        assert!(
            !page.has_more,
            "end == playlist_count must not advertise a next page"
        );

        let last = serde_json::json!({"playlist_count": 9999, "entries": []});
        let page = parse_flat_playlist(&last, 4951, 5000).unwrap();
        assert!(!page.has_more, "the page cap stops load-more at 5000 items");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn fetch_collection_passes_flat_playlist_args_and_no_cookies() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("fake-yt-dlp");
        let args_file = dir.path().join("args.txt");
        let deno = dir.path().join("deno");
        std::fs::write(&deno, b"x").unwrap();
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"{}\"\nprintf '%s' '{{\"title\":\"demo\",\"uploader\":\"up\",\"entries\":[{{\"id\":\"dQw4w9WgXcQ\",\"title\":\"one\"}}]}}'\n",
                args_file.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

        let children: DownloadChildren = Arc::new(crate::ytdlp::ChildRegistry::new());
        let cfg = YtDlpConfig {
            yt_dlp_path: script,
            ffmpeg_path: None,
            deno_path: Some(deno.clone()),
        };
        let page = fetch_collection_via_ytdlp(
            &children,
            &cfg,
            "https://www.youtube.com/playlist?list=PL123",
            1,
            50,
        )
        .await
        .unwrap();
        assert_eq!(page.items.len(), 1);
        let recorded = std::fs::read_to_string(&args_file).unwrap();
        let args: Vec<&str> = recorded.lines().collect();
        assert!(args.contains(&"--flat-playlist"));
        assert!(args.contains(&"-J"));
        assert!(args.windows(2).any(|w| w == ["--playlist-items", "1:50"]));
        assert!(!args.contains(&"--no-playlist"));
        assert!(!args.contains(&"--cookies"));
        assert!(args.contains(&"https://www.youtube.com/playlist?list=PL123"));
        let js_pos = args.iter().position(|a| *a == "--js-runtimes").unwrap();
        assert_eq!(args[js_pos + 1], format!("deno:{}", deno.display()));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn fetch_collection_maps_errors_and_requires_deno() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("fake-yt-dlp");
        std::fs::write(
            &script,
            "#!/bin/sh
echo 'ERROR: This playlist is private' >&2
exit 1
",
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let deno = dir.path().join("deno");
        std::fs::write(&deno, b"x").unwrap();
        let children: DownloadChildren = Arc::new(crate::ytdlp::ChildRegistry::new());
        let cfg = YtDlpConfig {
            yt_dlp_path: script,
            ffmpeg_path: None,
            deno_path: Some(deno),
        };
        let err = fetch_collection_via_ytdlp(
            &children,
            &cfg,
            "https://www.youtube.com/playlist?list=PL123",
            1,
            50,
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(err.contains("播放列表"), "got: {err}");
        assert!(!err.contains("ERROR:"), "raw stderr must not leak: {err}");

        let missing_deno = YtDlpConfig {
            yt_dlp_path: cfg.yt_dlp_path.clone(),
            ffmpeg_path: None,
            deno_path: None,
        };
        let err = fetch_collection_via_ytdlp(
            &children,
            &missing_deno,
            "https://www.youtube.com/playlist?list=PL123",
            1,
            50,
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(err.contains("Deno"), "got: {err}");

        let missing_ytdlp = YtDlpConfig {
            yt_dlp_path: dir.path().join("missing-yt-dlp"),
            ffmpeg_path: None,
            deno_path: Some(dir.path().join("deno")),
        };
        let err = fetch_collection_via_ytdlp(
            &children,
            &missing_ytdlp,
            "https://www.youtube.com/playlist?list=PL123",
            1,
            50,
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(err.contains("yt-dlp"), "got: {err}");
    }
}
