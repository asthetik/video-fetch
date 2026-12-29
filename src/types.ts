export type JobStatus = "pending" | "running" | "done" | "failed" | "paused";
export type AuthStatus = "logged_out" | "logged_in" | "possibly_expired";
export type PackageArtifactKind = "subtitle" | "danmaku" | "cover" | "nfo";
export type PackageArtifactStatus = "done" | "skipped" | "failed";

/** One artifact's outcome in the Bilibili offline package manifest. */
export interface PackageArtifact {
  kind: PackageArtifactKind;
  status: PackageArtifactStatus;
  /** Bare file names beside the video (no directory). */
  files: string[];
  /** User-facing reason for a skip or failure; null when done. */
  message?: string | null;
}

/** Offline package manifest persisted with a Bilibili video job. */
export interface OfflinePackage {
  artifacts: PackageArtifact[];
  generated_at?: string | null;
}

/**
 * The structured error envelope the backend sends for errors the frontend
 * must branch on (B20): cancelled surfaces stay silent, io/db carry mapped
 * Chinese copy. Generic errors still arrive as bare strings.
 */
export type ApiErrorKind = "cancelled" | "auth_expired" | "db" | "io";

export interface ErrorEnvelope {
  kind: ApiErrorKind;
  message: string;
}

export interface ResolveMetaEvent {
  request_id: number;
  meta: VideoMeta;
}

export interface DownloadConflict {
  downloading: boolean;
  exists: boolean;
  file_exists: boolean;
}

export interface PageItem {
  index: number;
  title: string;
  page_id: string;
}

export interface FormatOption {
  format_id: string;
  label: string;
  height?: number | null;
  fps?: number | null;
  /** Approximate total bitrate (kbps); used for sort/default. */
  tbr?: number | null;
  /** True when this audio stream is lossless (FLAC). */
  hires?: boolean;
}

export interface VideoMeta {
  id: string;
  title: string;
  uploader?: string | null;
  thumbnail?: string | null;
  /** Source duration in seconds; stored on jobs for the history badge. */
  duration_secs?: number | null;
  webpage_url: string;
  pages: PageItem[];
  formats: FormatOption[];
  audio_formats: FormatOption[];
  platform: string;
}

/**
 * Job record from `list_jobs` / enqueue / cancel / retry.
 * `speed` / `eta` / byte fields are NOT persisted by the backend — they only
 * appear via `download://progress` events and are cleared on reload/done/failed
 * (and on paused: a paused row keeps progress but drops the live fields).
 */
export interface DownloadJob {
  id: string;
  url: string;
  video_id: string;
  page_index: number;
  format_id: string;
  audio_format?: string | null;
  title: string;
  /** Uploader name captured at enqueue time; empty for legacy rows. */
  uploader: string;
  output_template: string;
  status: JobStatus;
  progress: number;
  error?: string | null;
  output_path?: string | null;
  /** Cover URL captured at enqueue time; absent for legacy rows. */
  thumbnail_url?: string | null;
  duration_secs?: number | null;
  /** Filled when the job finishes. */
  file_size?: number | null;
  /** SQLite UTC datetime "YYYY-MM-DD HH:MM:SS". */
  created_at?: string | null;
  /**
   * Row's last write time (SQLite UTC datetime "YYYY-MM-DD HH:MM:SS.SSS";
   * legacy rows only carry second precision); for done and failed rows this
   * is the completion or failure time.
   */
  updated_at?: string | null;
  /** Batch id minted by the backend for multi-P or space-batch enqueues; null for single jobs and legacy rows. */
  batch_id: string | null;
  /** Source platform derived by the backend at enqueue time. */
  platform: string;
  /** Offline package outcome (Bilibili video jobs; null otherwise). */
  package?: OfflinePackage | null;
  /** Bytes/sec; live from progress events only. */
  speed?: number | null;
  /** Seconds remaining; live from progress events only. */
  eta?: number | null;
  downloaded_bytes?: number | null;
  total_bytes?: number | null;
}

/**
 * Wire-shape pin for `DownloadJob.uploader`: the indexed access fails `tsc`
 * if the field is dropped, keeping the TS shape mirroring the Rust struct.
 */
export type DownloadJobUploader = DownloadJob["uploader"];

export interface AppSettings {
  save_dir: string;
  concurrency: number;
  filename_template: string;
  skip_existing: boolean;
  /** Opt-in background download of new releases (设置 → 关于「自动更新」). */
  auto_update_enabled: boolean;
  /** Opt-in Bilibili offline package (设置 → 下载「离线包」). */
  offline_package_enabled: boolean;
}

export type UpdatePhase = "idle" | "checking" | "up_to_date" | "available" | "downloading" | "ready" | "error" | "installing";

export type UpdateErrorKind = "check" | "download" | "install";

/** Backend `UpdateStatus` snapshot (`updater::UpdateStatus`, camelCase). */
export interface UpdateStatus {
  /** Monotonic snapshot revision; older snapshots are dropped by the UI. */
  revision: number;
  phase: UpdatePhase;
  errorKind: UpdateErrorKind | null;
  currentVersion: string;
  availableVersion: string | null;
  notes: string | null;
  /** 0-100 while downloading with a known total; null otherwise. */
  progress: number | null;
  autoUpdateEnabled: boolean;
  /** False on debug builds and Linux installs that are not an AppImage. */
  supported: boolean;
  activeJobs: number;
}

/** Backend `InstallOutcome` (tagged union on `kind`). */
export type InstallOutcome =
  | { kind: "started" }
  | { kind: "blocked"; activeJobs: number };

export interface CancelAllResult {
  cancelled: number;
  errors?: string[];
}

export interface PauseAllResult {
  paused: number;
  errors?: string[];
}

export interface ResumeAllResult {
  resumed: number;
  errors?: string[];
}

export interface ClearFinishedResult {
  cleared: number;
}

export interface LogFileInfo {
  name: string;
  size: number;
  modified_secs: number;
}

/** Channel tabs the collection view can list; `playlists` is a playlist listing. */
export type YoutubeChannelTab = "videos" | "shorts" | "streams" | "playlists";

export type UrlKind =
  | { kind: "video" }
  | { kind: "space"; mid: number }
  | { kind: "invalid_space" }
  | { kind: "youtube_playlist"; list_id: string }
  | {
      kind: "youtube_channel";
      channel: string;
      tab: YoutubeChannelTab;
    }
  | { kind: "invalid_youtube_link" }
  | { kind: "unknown" };

export interface SpaceVideoItem {
  bvid: string;
  title: string;
  duration_secs: number;
  play: number | null;
  pubdate: number;
  cover: string | null;
}

export interface SpacePage {
  items: SpaceVideoItem[];
  total: number;
  degraded: boolean;
  has_more: boolean;
}

export interface SpaceInfo {
  name: string;
}

export interface FavoriteFolder {
  id: number;
  title: string;
  media_count: number;
  is_private: boolean;
  cover: string | null;
}

export interface CollectionVideoItem {
  bvid: string;
  title: string;
  cover: string | null;
  duration_secs: number;
  uploader: string | null;
  play: number | null;
  timestamp: number | null;
}

export interface FavoritePage {
  items: CollectionVideoItem[];
  folder_total: number;
  has_more: boolean;
  limit_reached: boolean;
  skipped_count: number;
}

export interface WatchLaterPage {
  items: CollectionVideoItem[];
  total: number;
  skipped_count: number;
}

export interface YoutubeVideoItem {
  video_id: string;
  title: string;
  duration_secs: number | null;
  cover: string | null;
  uploader: string | null;
}

export interface YoutubeListPage {
  title: string;
  uploader: string;
  items: YoutubeVideoItem[];
  total: number | null;
  has_more: boolean;
}

/** One playlist reference from a channel's `/playlists` tab. */
export interface YoutubePlaylistItem {
  list_id: string;
  title: string;
  cover: string | null;
}

/** One page of a channel's `/playlists` tab: playlist references, not videos. */
export interface YoutubePlaylistPage {
  title: string;
  uploader: string;
  items: YoutubePlaylistItem[];
  total: number | null;
  has_more: boolean;
}

export interface YoutubeBatchItem {
  video_id: string;
  title: string;
  cover?: string | null;
  duration_secs?: number | null;
  uploader?: string | null;
}

export interface YoutubeBatchEnqueueFailed {
  video_id: string;
  error: string;
}

export interface YoutubeBatchEnqueueResult {
  enqueued: number;
  skipped_existing: number;
  skipped_active: number;
  failed: YoutubeBatchEnqueueFailed[];
}

export interface BatchEnqueueItem {
  bvid: string;
  title: string;
  /** Cover image URL stored with the job for the history page. */
  cover?: string | null;
  /** Source duration in seconds stored with the job for the history page. */
  duration_secs?: number | null;
  /** Per-item uploader for mixed-creator batches. */
  uploader?: string | null;
}

export interface BatchEnqueueResult {
  enqueued: number;
  skipped_existing: number;
  skipped_active: number;
  failed: { bvid: string; error: string }[];
}

export interface EngineVersions {
  ytDlp: string;
  ffmpeg: string;
  deno: string;
}
