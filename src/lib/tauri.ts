import { invoke } from "@tauri-apps/api/core";
import type {
  VideoMeta,
  DownloadJob,
  AppSettings,
  AuthStatus,
  CancelAllResult,
  ClearFinishedResult,
  LogFileInfo,
  UrlKind,
  SpacePage,
  SpaceInfo,
  FavoriteFolder,
  FavoritePage,
  WatchLaterPage,
  YoutubeListPage,
  YoutubePlaylistPage,
  YoutubeBatchItem,
  YoutubeBatchEnqueueResult,
  BatchEnqueueItem,
  BatchEnqueueResult,
  EngineVersions,
  PauseAllResult,
  ResumeAllResult, DownloadConflict, ResolveMetaEvent, UpdateStatus, InstallOutcome } from "../types";
export type { ResolveMetaEvent };

export interface EnqueueArgs {
  url: string;
  video_id: string;
  title?: string;
  page_indexes: number[];
  format_id: string;
  /** "m4a" | "mp3" | "flac" for audio-only jobs; omit/null for video. */
  audio_format?: string | null;
  output_template?: string | null;
  /** Save another copy with (n) suffix; never overwrite. */
  save_as_copy?: boolean;
  uploader?: string;
  /** Cover URL stored with the job for the history page. */
  thumbnail_url?: string | null;
  /** Source duration in seconds stored with the job for the history page. */
  duration_secs?: number | null;
}

export interface CheckConflictArgs {
  video_id: string;
  page_indexes: number[];
  format_id: string;
  title?: string;
  uploader?: string;
  audio_format?: string | null;
  /** Optional counterpart when older callers omit platform. */
  platform?: string;
  /** Authoritative canonical URL; backend derives the platform from it. */
  url?: string;
}

export interface ResolveFormatsFailedEvent {
  request_id: number;
  error: string;
}

export const api = {
  nextResolveId: () => invoke<number>("next_resolve_id"),
  resolveUrl: (url: string, force = false, requestId?: number) =>
    invoke<VideoMeta>("resolve_url", {
      url,
      force,
      requestId: requestId ?? null,
    }),
  checkDownloadConflict: (args: CheckConflictArgs) =>
    invoke<DownloadConflict>("check_download_conflict", { args }),
  enqueue: (args: EnqueueArgs) => invoke<DownloadJob>("enqueue_download", { args }),
  listJobs: () => invoke<DownloadJob[]>("list_jobs"),
  cancelJob: (id: string) => invoke<DownloadJob>("cancel_job", { id }),
  cancelAllJobs: (platform?: string | null) =>
    invoke<CancelAllResult>("cancel_all_jobs", { platform: platform ?? null }),
  clearFinishedJobs: (
    platform?: string | null,
    status?: "done" | "failed" | null,
  ) =>
    invoke<ClearFinishedResult>("clear_finished_jobs", {
      platform: platform ?? null,
      status: status ?? null,
    }),
  listLogFiles: () => invoke<[string, LogFileInfo[]]>("list_log_files"),
  readLogTail: (name: string) => invoke<string[]>("read_log_tail", { name }),
  clearLogs: () => invoke<number>("clear_logs"),
  retryJob: (id: string) => invoke<DownloadJob>("retry_job", { id }),
  pauseJob: (id: string) => invoke<DownloadJob>("pause_job", { id }),
  resumeJob: (id: string) => invoke<DownloadJob>("resume_job", { id }),
  pauseAllJobs: (platform?: string | null) =>
    invoke<PauseAllResult>("pause_all_jobs", { platform: platform ?? null }),
  resumeAllJobs: (platform?: string | null) =>
    invoke<ResumeAllResult>("resume_all_jobs", { platform: platform ?? null }),
  deleteJob: (id: string, deleteFile = false) =>
    invoke<void>("delete_job", { args: { id, deleteFile } }),
  /** Undo a record-only delete from the toast action; only rows this session deleted qualify. */
  restoreDeletedJob: (id: string) => invoke<DownloadJob>("restore_deleted_job", { id }),
  /** Re-generate the Bilibili offline package beside a finished download and return the updated row. */
  backfillOfflinePackage: (id: string) =>
    invoke<DownloadJob>("backfill_offline_package", { id }),
  getSettings: () => invoke<AppSettings>("get_settings"),
  /** Startup notice: set when the save dir was unusable and this session's downloads were redirected. */
  getSaveDirNotice: () => invoke<string | null>("get_save_dir_notice"),
  /** Startup notice: set when login cookies could not be materialized at launch. */
  getCookieNotice: () => invoke<string | null>("get_cookie_notice"),
  getDbNotice: () => invoke<string | null>("get_db_notice"),
  getEngineVersions: () => invoke<EngineVersions>("get_engine_versions"),
  getUpdateStatus: () => invoke<UpdateStatus>("get_update_status"),
  checkUpdate: () => invoke<UpdateStatus>("check_update"),
  startUpdateDownload: () => invoke<UpdateStatus>("start_update_download"),
  discardUpdate: () => invoke<UpdateStatus>("discard_update"),
  installUpdate: (force: boolean) =>
    invoke<InstallOutcome>("install_update", { force }),
  saveSettings: (settings: AppSettings) => invoke<void>("save_settings", { settings }),
  getAuthStatus: () => invoke<AuthStatus>("get_auth_status"),
  importCookiesPath: (path: string) =>
    invoke<AuthStatus>("import_cookies_path", { path }),
  clearAuth: () => invoke<void>("clear_auth"),
  startBilibiliLogin: () => invoke<AuthStatus>("start_bilibili_login"),
  previewName: (
    template: string,
    title: string,
    id: string,
    uploader: string,
    ext: string,
    index: number,
  ) =>
    invoke<string>("preview_name", {
      template,
      title,
      id,
      uploader,
      ext,
      index,
    }),
  openPath: (path: string) => invoke<void>("open_path", { path }),
  pickSaveDir: () => invoke<string>("pick_save_dir"),
  pickCookiesFile: () => invoke<string>("pick_cookies_file"),
  detectUrl: (url: string) => invoke<UrlKind>("detect_url", { url }),
  spaceInfo: (mid: number) => invoke<SpaceInfo>("space_info", { mid }),
  spaceListVideos: (
    mid: number,
    pn: number,
    keyword: string,
    order: string,
    requestId: number,
  ) =>
    invoke<SpacePage>("space_list_videos", {
      mid,
      pn,
      keyword,
      order,
      requestId,
    }),
  bilibiliFavoritesFolders: () =>
    invoke<FavoriteFolder[]>("bilibili_favorites_folders"),
  bilibiliFavoriteVideos: (
    mediaId: number,
    pn: number,
    order: string,
    keyword: string,
  ) =>
    invoke<FavoritePage>("bilibili_favorite_videos", {
      mediaId,
      pn,
      order,
      keyword,
    }),
  bilibiliWatchlater: (order: string, keyword: string) =>
    invoke<WatchLaterPage>("bilibili_watchlater", { order, keyword }),
  bilibiliEnqueueBatch: (args: {
    items: BatchEnqueueItem[];
    format_id: string;
    audio_format?: string | null;
    /** Batch-level uploader fallback for items without their own uploader. */
    uploader?: string;
    /** Queue label source; defaults to the space batch label. */
    source?: "space" | "favorites" | "watchlater";
  }) => invoke<BatchEnqueueResult>("bilibili_enqueue_batch", { args }),
  youtubeListVideos: (url: string, page: number, requestId: number) =>
    invoke<YoutubeListPage>("youtube_list_videos", { url, page, requestId }),
  youtubeListPlaylists: (url: string, page: number, requestId: number) =>
    invoke<YoutubePlaylistPage>("youtube_list_playlists", {
      url,
      page,
      requestId,
    }),
  youtubeEnqueueBatch: (args: {
    items: YoutubeBatchItem[];
    format_id: string;
    audio_format?: string | null;
    uploader?: string;
  }) => invoke<YoutubeBatchEnqueueResult>("youtube_enqueue_batch", { args }),
};
