use serde_json::Value;

use crate::error::{AppError, AppResult};
use crate::models::{YoutubeListPage, YoutubePlaylistItem, YoutubePlaylistPage, YoutubeVideoItem};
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

/// Top-level title and uploader of a flat-playlist JSON payload.
fn flat_page_header(v: &Value) -> (String, String) {
    let title = v
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let uploader = first_non_empty_str(v, &["uploader", "channel"])
        .unwrap_or("")
        .to_string();
    (title, uploader)
}

/// Total and next-page flag for a flat page window. Without `playlist_count`,
/// `has_more` is inferred from whether the requested window came back full
/// (matching the Bilibili space flat-list fallback semantics).
fn page_extent(v: &Value, raw_count: u64, page_size: u64, end: u64) -> (Option<u64>, bool) {
    let known_total = v.get("playlist_count").and_then(Value::as_u64);
    let full_page = raw_count >= page_size;
    let max_end = u64::from(MAX_YOUTUBE_LIST_PAGE) * u64::from(YOUTUBE_LIST_PAGE_SIZE);
    let has_more = end < max_end
        && match known_total {
            Some(count) => end < count,
            None => full_page,
        };
    (known_total, has_more)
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
    let (title, uploader) = flat_page_header(v);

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

    let (total, has_more) = page_extent(v, raw_count, page_size, end);
    Ok(YoutubeListPage {
        title,
        uploader,
        items,
        total,
        has_more,
    })
}

/// List id of a playlist-tab entry. The entry id must pass playlist id
/// validation and its `url` must canonicalize to a YouTube playlist naming
/// that same list. Requiring the url keeps entries that only carry a
/// list-shaped id — an 11-character video id passes list-id validation —
/// from surfacing as playlist rows.
fn playlist_entry_list_id(entry: &Value) -> Option<&str> {
    let id = entry
        .get("id")
        .and_then(Value::as_str)
        .filter(|id| crate::platform::is_youtube_list_id(id))?;
    let url = entry.get("url").and_then(Value::as_str)?;
    match crate::platform::canonicalize_collection_url(url) {
        Ok(crate::platform::YoutubeCollection::Playlist { list_id }) if list_id == id => Some(id),
        _ => None,
    }
}

/// Parse the flat-playlist JSON of a channel's `/playlists` tab into one page
/// of playlist references: cover, title, and list id. Malformed entries are
/// dropped and repeated ids collapse to their first occurrence; page totals
/// and `has_more` follow the same rules as [`parse_flat_playlist`].
pub fn parse_flat_playlists(v: &Value, start: u64, end: u64) -> AppResult<YoutubePlaylistPage> {
    let page_size = end.saturating_sub(start) + 1;
    let (title, uploader) = flat_page_header(v);

    let mut items = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let entries = v.get("entries").and_then(Value::as_array);
    let raw_count = entries.map_or(0, |entries| entries.len() as u64);
    if let Some(entries) = entries {
        for entry in entries {
            let Some(list_id) = playlist_entry_list_id(entry) else {
                continue;
            };
            if !seen.insert(list_id.to_string()) {
                continue;
            }
            let title = entry
                .get("title")
                .and_then(Value::as_str)
                .filter(|title| !title.is_empty())
                .unwrap_or(list_id)
                .to_string();
            items.push(YoutubePlaylistItem {
                list_id: list_id.to_string(),
                title,
                cover: entry_cover(entry),
            });
        }
    }

    let (total, has_more) = page_extent(v, raw_count, page_size, end);
    Ok(YoutubePlaylistPage {
        title,
        uploader,
        items,
        total,
        has_more,
    })
}

/// Reject a list fetch superseded while the Deno runtime gate was awaited.
fn ensure_list_fetch_current(children: &DownloadChildren, generation: u64) -> AppResult<()> {
    if children.latest_list_fetch() == generation {
        Ok(())
    } else {
        Err(AppError::with_kind(
            crate::error::ErrorKind::Cancelled,
            "列表请求已取消（有更新的请求）",
        ))
    }
}

/// Run yt-dlp's `--flat-playlist -J` window extraction and return the parsed
/// JSON. Uses the bundled Deno runtime and never reads or materializes
/// Bilibili cookies.
async fn fetch_flat_json(
    children: &DownloadChildren,
    cfg: &YtDlpConfig,
    canonical_url: &str,
    start: u64,
    end: u64,
) -> AppResult<Value> {
    if !cfg.yt_dlp_path.exists() {
        return Err(AppError::Message(crate::ytdlp::missing_yt_dlp_message()));
    }
    // A newer list fetch supersedes any in-flight flat-playlist child so fast
    // tab/page switches do not stack 180s extractions. The snapshot precedes
    // the generation bump, so a concurrent newer fetch's child (registered
    // later) keeps its higher sequence and survives the sweep.
    let sweep_before = crate::ytdlp::meta_seq_snapshot();
    let generation = children.begin_list_fetch();
    crate::ytdlp::kill_stale_list_fetches(children, "youtube", Some(sweep_before)).await;
    crate::ytdlp::ensure_js_runtime_ready(cfg).await?;
    ensure_list_fetch_current(children, generation)?;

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
    serde_json::from_slice(&output.stdout)
        .map_err(|_| AppError::Message("YouTube 列表响应解析失败，请重试".into()))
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
    let value = fetch_flat_json(children, cfg, canonical_url, start, end).await?;
    parse_flat_playlist(&value, start, end)
}

/// Fetch one page of a canonical channel `/playlists` tab URL through the
/// same flat-playlist extraction path as [`fetch_collection_via_ytdlp`].
pub async fn fetch_playlists_via_ytdlp(
    children: &DownloadChildren,
    cfg: &YtDlpConfig,
    canonical_url: &str,
    start: u64,
    end: u64,
) -> AppResult<YoutubePlaylistPage> {
    let value = fetch_flat_json(children, cfg, canonical_url, start, end).await?;
    parse_flat_playlists(&value, start, end)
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

    #[test]
    fn parses_playlist_tab_entries_keeps_playlist_refs_and_picks_cover_host() {
        let v = serde_json::json!({
            "title": "码农高天 - Playlists",
            "uploader": "码农高天",
            "entries": [
                {
                    "id": "PLSo-C2L8kdSNq9lwnW_w9StHNPk13FS3F",
                    "title": "辞职环游世界",
                    "ie_key": "YoutubeTab",
                    "_type": "url",
                    "url": "https://www.youtube.com/playlist?list=PLSo-C2L8kdSNq9lwnW_w9StHNPk13FS3F",
                    "channel": "Playlist",
                    "uploader": "Playlist",
                    "thumbnails": [
                        {"url": "https://i.ytimg.com/vi/3T52mAOSX0E/hqdefault.jpg?sqp=abc&rs=xyz"}
                    ]
                },
                {
                    "id": "PLSo-C2L8kdSNq9lwnW_w9StHNPk13FS3F",
                    "title": "duplicate",
                    "url": "https://www.youtube.com/playlist?list=PLSo-C2L8kdSNq9lwnW_w9StHNPk13FS3F"
                },
                {
                    "id": "dQw4w9WgXcQ",
                    "title": "a video id can pass list-id syntax",
                    "_type": "url",
                    "ie_key": "Youtube",
                    "url": "https://www.youtube.com/watch?v=dQw4w9WgXcQ"
                },
                {
                    "id": "dQw4w9WgXcQ",
                    "title": "a list-shaped id without any url is not a playlist ref"
                },
                {
                    "id": "PLother",
                    "title": "url names a different list",
                    "url": "https://www.youtube.com/playlist?list=PLdifferent"
                },
                {
                    "id": "PL bad/id",
                    "title": "invalid characters",
                    "url": "https://www.youtube.com/playlist?list=PL%20bad%2Fid"
                },
                {"id": "--exec", "title": "option-shaped id"},
                {
                    "id": "OLAK5uy_abcdef",
                    "title": "",
                    "url": "https://music.youtube.com/playlist?list=OLAK5uy_abcdef",
                    "thumbnails": [{"url": "https://evil.example/cover.jpg"}]
                }
            ]
        });
        let page = parse_flat_playlists(&v, 1, 50).unwrap();
        assert_eq!(page.title, "码农高天 - Playlists");
        assert_eq!(page.uploader, "码农高天");
        assert_eq!(page.total, None);
        assert!(!page.has_more);
        assert_eq!(page.items.len(), 2);
        assert_eq!(page.items[0].list_id, "PLSo-C2L8kdSNq9lwnW_w9StHNPk13FS3F");
        assert_eq!(page.items[0].title, "辞职环游世界");
        assert_eq!(
            page.items[0].cover.as_deref(),
            Some("https://i.ytimg.com/vi/3T52mAOSX0E/hqdefault.jpg?sqp=abc&rs=xyz")
        );
        assert_eq!(page.items[1].list_id, "OLAK5uy_abcdef");
        assert_eq!(page.items[1].title, "OLAK5uy_abcdef");
        assert_eq!(page.items[1].cover, None);
    }

    #[test]
    fn playlist_tab_has_more_follows_window_and_count_rules() {
        let make_entry = |i: usize| {
            let id = format!("PL{i:032}");
            serde_json::json!({
                "id": id,
                "title": format!("list {i}"),
                "url": format!("https://www.youtube.com/playlist?list={id}")
            })
        };
        let full: Vec<Value> = (0..50).map(make_entry).collect();
        let v = serde_json::json!({
            "title": "channel - Playlists",
            "channel": "Uploader",
            "entries": full
        });
        let page = parse_flat_playlists(&v, 1, 50).unwrap();
        assert_eq!(page.total, None);
        assert_eq!(page.uploader, "Uploader");
        assert_eq!(page.items.len(), 50);
        assert!(page.has_more, "a full 50-item window implies more");

        let short = serde_json::json!({"entries": [make_entry(0)]});
        let page = parse_flat_playlists(&short, 1, 50).unwrap();
        assert_eq!(page.items.len(), 1);
        assert!(!page.has_more);
        assert_eq!(page.title, "");

        let empty = serde_json::json!({"title": "empty", "entries": []});
        let page = parse_flat_playlists(&empty, 1, 50).unwrap();
        assert!(page.items.is_empty());
        assert!(!page.has_more);

        // A filtered or duplicate row still occupied a slot in the raw window:
        // a full 50-row page must keep has_more true.
        let mut full_with_dupes: Vec<Value> = (0..49).map(make_entry).collect();
        full_with_dupes.push(make_entry(0));
        let v = serde_json::json!({"entries": full_with_dupes});
        let page = parse_flat_playlists(&v, 1, 50).unwrap();
        assert_eq!(page.items.len(), 49);
        assert!(page.has_more);

        let counted = serde_json::json!({"playlist_count": 120, "entries": [make_entry(0)]});
        assert!(parse_flat_playlists(&counted, 1, 50).unwrap().has_more);
        let page = parse_flat_playlists(&counted, 51, 100).unwrap();
        assert_eq!(page.total, Some(120));
        assert!(page.has_more, "120 > 100 means another page exists");
        let exact_end = serde_json::json!({"playlist_count": 50, "entries": []});
        assert!(!parse_flat_playlists(&exact_end, 1, 50).unwrap().has_more);
        let last = serde_json::json!({"playlist_count": 9999, "entries": []});
        assert!(
            !parse_flat_playlists(&last, 4951, 5000).unwrap().has_more,
            "the page cap stops load-more at 5000 entries"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn fetch_playlists_passes_flat_playlist_args_and_parses_playlist_entries() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("fake-yt-dlp");
        let args_file = dir.path().join("args.txt");
        let deno = dir.path().join("deno");
        std::fs::write(&deno, b"x").unwrap();
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"{}\"\nprintf '%s' '{{\"title\":\"up - Playlists\",\"uploader\":\"up\",\"entries\":[{{\"id\":\"PL123\",\"title\":\"one\",\"url\":\"https://www.youtube.com/playlist?list=PL123\"}}]}}'\n",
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
        let page = fetch_playlists_via_ytdlp(
            &children,
            &cfg,
            "https://www.youtube.com/@up/playlists",
            1,
            50,
        )
        .await
        .unwrap();
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.items[0].list_id, "PL123");
        let recorded = std::fs::read_to_string(&args_file).unwrap();
        let args: Vec<&str> = recorded.lines().collect();
        assert!(args.contains(&"--flat-playlist"));
        assert!(args.contains(&"-J"));
        assert!(args.windows(2).any(|w| w == ["--playlist-items", "1:50"]));
        assert!(!args.contains(&"--no-playlist"));
        assert!(!args.contains(&"--cookies"));
        assert!(args.contains(&"https://www.youtube.com/@up/playlists"));
        let js_pos = args.iter().position(|a| *a == "--js-runtimes").unwrap();
        assert_eq!(args[js_pos + 1], format!("deno:{}", deno.display()));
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

    /// R1-5: a new list fetch supersedes the in-flight flat-playlist child so
    /// fast tab/page switches cannot stack 180s yt-dlp extractions.
    #[cfg(unix)]
    #[tokio::test]
    async fn new_list_fetch_supersedes_the_in_flight_list_child() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("fake-yt-dlp");
        let deno = dir.path().join("deno");
        std::fs::write(&deno, b"x").unwrap();
        std::fs::write(
            &script,
            "#!/bin/sh\n\
             d=$(dirname \"$0\")\n\
             n=0\n\
             while [ -e \"$d/spawn-$n.done\" ]; do n=$((n+1)); done\n\
             : > \"$d/spawn-$n.done\"\n\
             if [ \"$n\" = \"0\" ]; then sleep 30; fi\n\
             printf '%s' '{\"title\":\"demo\",\"uploader\":\"up\",\"entries\":[]}'\n",
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

        let children: DownloadChildren = Arc::new(crate::ytdlp::ChildRegistry::new());
        let cfg = YtDlpConfig {
            yt_dlp_path: script,
            ffmpeg_path: None,
            deno_path: Some(deno),
        };
        let first_children = Arc::clone(&children);
        let first_cfg = cfg.clone();
        let first = tokio::spawn(async move {
            fetch_collection_via_ytdlp(
                &first_children,
                &first_cfg,
                "https://www.youtube.com/playlist?list=PL123",
                1,
                50,
            )
            .await
        });
        let mut waited = 0;
        let first_started = dir.path().join("spawn-0.done");
        while !first_started.exists()
            || !children
                .lock()
                .unwrap()
                .keys()
                .any(|key| key.starts_with("meta:list:youtube:"))
        {
            assert!(
                waited < 300,
                "the first list fetch never registered its yt-dlp child"
            );
            waited += 1;
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }

        let second = fetch_playlists_via_ytdlp(
            &children,
            &cfg,
            "https://www.youtube.com/@up/playlists",
            1,
            50,
        )
        .await
        .unwrap();
        assert!(second.items.is_empty());

        let first_err = tokio::time::timeout(std::time::Duration::from_secs(5), first)
            .await
            .expect("the superseded list child must be killed promptly, not run its 30s sleep")
            .expect("join the first list fetch")
            .unwrap_err()
            .to_string();
        assert!(first_err.contains("yt-dlp"), "got: {first_err}");
        assert!(
            children.lock().unwrap().is_empty(),
            "no list child may remain registered"
        );
    }

    /// R1-4 / R1-6: list commands surface the channel guidance for a missing
    /// playlists tab and the shared missing-channel-or-playlist copy, not the
    /// generic list retry failure.
    #[cfg(unix)]
    #[tokio::test]
    async fn list_fetch_maps_missing_tab_and_missing_collection() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("fake-yt-dlp");
        let deno = dir.path().join("deno");
        std::fs::write(&deno, b"x").unwrap();
        std::fs::write(
            &script,
            "#!/bin/sh\necho 'ERROR: This channel does not have a playlists tab' >&2\nexit 1\n",
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let children: DownloadChildren = Arc::new(crate::ytdlp::ChildRegistry::new());
        let cfg = YtDlpConfig {
            yt_dlp_path: script.clone(),
            ffmpeg_path: None,
            deno_path: Some(deno),
        };

        let no_tab = fetch_playlists_via_ytdlp(
            &children,
            &cfg,
            "https://www.youtube.com/@up/playlists",
            1,
            50,
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(no_tab.contains("频道"), "got: {no_tab}");
        assert!(!no_tab.contains("列表获取失败"), "got: {no_tab}");

        std::fs::write(
            &script,
            "#!/bin/sh\necho 'ERROR: The channel/playlist does not exist and the URL redirected to youtube.com home page' >&2\nexit 1\n",
        )
        .unwrap();
        let missing =
            fetch_collection_via_ytdlp(&children, &cfg, "https://www.youtube.com/@typo", 1, 50)
                .await
                .unwrap_err()
                .to_string();
        assert!(missing.contains("频道或播放列表"), "got: {missing}");
        assert!(
            !missing.contains("播放列表不可访问"),
            "a missing channel must not get playlist-only copy: {missing}"
        );
    }

    #[test]
    fn a_superseded_list_fetch_generation_is_cancelled() {
        let children: DownloadChildren = Arc::new(crate::ytdlp::ChildRegistry::new());
        let generation = children.begin_list_fetch();
        assert!(ensure_list_fetch_current(&children, generation).is_ok());
        let newer = children.begin_list_fetch();
        let err = ensure_list_fetch_current(&children, generation).unwrap_err();
        assert!(
            matches!(
                err,
                AppError::Ipc {
                    kind: crate::error::ErrorKind::Cancelled,
                    ..
                }
            ),
            "a superseded list fetch must be cancelled, got: {err:?}"
        );
        assert!(ensure_list_fetch_current(&children, newer).is_ok());

        let other: DownloadChildren = Arc::new(crate::ytdlp::ChildRegistry::new());
        let other_generation = other.begin_list_fetch();
        assert!(ensure_list_fetch_current(&other, other_generation).is_ok());
        assert_eq!(
            children.latest_list_fetch(),
            newer,
            "independent registries must not supersede each other"
        );
    }

    #[test]
    fn the_list_fetch_generation_gate_runs_after_the_runtime_gate() {
        let src = include_str!("youtube_list.rs").replace("\r\n", "\n");
        let body = src
            .split("async fn fetch_flat_json(")
            .nth(1)
            .expect("fetch_flat_json present")
            .split("\n}\n")
            .next()
            .expect("fetch_flat_json body");
        let runtime_pos = body
            .find("ensure_js_runtime_ready(cfg).await?")
            .expect("the runtime digest gate must be awaited");
        let check_pos = body
            .find("ensure_list_fetch_current(children, generation)?")
            .expect("the generation gate must run");
        assert!(
            runtime_pos < check_pos,
            "the generation check must follow the awaited runtime gate"
        );
    }
}
