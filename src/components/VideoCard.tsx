import { Check, Download as DownloadIcon, RefreshCw } from "lucide-react";
import { toErrorMessage } from "../lib/asyncAction";
import { useEffect, useId, useMemo, useRef, useState } from "react";
import { logUi } from "../lib/activityLog";
import { videoFormatsHint } from "../lib/videoFormatsHint";
import { api } from "../lib/tauri";
import type { VideoMeta } from "../types";
import type { SourceRuntime } from "../lib/sources";
import {
  allowFlacForPlatform,
  pickDefaultFormat,
  sortFormats,
} from "../lib/formatSorting";
import { IconButton } from "./IconButton";
import { CoverThumb } from "./CoverThumb";

interface VideoCardProps {
  runtime: SourceRuntime;
  meta: VideoMeta;
  onEnqueued: (count: number) => void;
  onRefresh: () => void;
  active?: boolean;
  refreshing?: boolean;
  formatsLoading?: boolean;
  formatsError?: string | null;
}

export function VideoCard({
  runtime,
  meta,
  onEnqueued,
  onRefresh,
  active = true,
  refreshing = false,
  formatsLoading = false,
  formatsError = null,
}: VideoCardProps) {
  const idPrefix = useId();
  const formatSelectId = `${idPrefix}-format-select`;
  const audioFormatSelectId = `${idPrefix}-audio-format-select`;
  const audioContainerSelectId = `${idPrefix}-audio-container-select`;
  const [selectedFormatId, setSelectedFormatId] = useState("");
  const [mode, setMode] = useState<"video" | "audio">("video");
  const [selectedAudioId, setSelectedAudioId] = useState("");
  const [audioFormat, setAudioFormat] = useState<"m4a" | "mp3" | "flac">("m4a");
  const [selectedPages, setSelectedPages] = useState<Set<number>>(new Set());
  const [downloading, setDownloading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [info, setInfo] = useState<string | null>(null);
  const prevVideoIdRef = useRef<string | null>(null);
  const prevActiveRef = useRef(true);

  const sortedFormats = useMemo(
    () => sortFormats(meta.formats, meta.platform),
    [meta.formats, meta.platform],
  );
  const formatsHint = videoFormatsHint(
    meta.formats.length,
    meta.audio_formats.length,
  );
  const sortedAudioFormats = useMemo(
    () => sortFormats(meta.audio_formats, meta.platform),
    [meta.audio_formats, meta.platform],
  );
  const audioIsHires =
    sortedAudioFormats.find((f) => f.format_id === selectedAudioId)?.hires ??
    false;
  const allowFlac = allowFlacForPlatform(meta.platform);

  useEffect(() => {
    if ((!audioIsHires || !allowFlac) && audioFormat === "flac") {
      setAudioFormat("m4a");
    }
  }, [audioIsHires, allowFlac, audioFormat]);

  useEffect(() => {
    const videoChanged = prevVideoIdRef.current !== meta.id;
    prevVideoIdRef.current = meta.id;
    if (videoChanged) {
      setMode("video");
      setAudioFormat("m4a");
      setSelectedPages(new Set(meta.pages.map((p) => p.index)));
      setError(null);
      setInfo(null);
    }
    setSelectedFormatId((prev) => {
      if (!videoChanged && prev && meta.formats.some((f) => f.format_id === prev)) {
        return prev;
      }
      return pickDefaultFormat(meta.formats, meta.platform)?.format_id ?? "";
    });
    setSelectedAudioId((prev) => {
      if (!videoChanged && prev && meta.audio_formats.some((f) => f.format_id === prev)) {
        return prev;
      }
      return pickDefaultFormat(meta.audio_formats, meta.platform)?.format_id ?? "";
    });
  }, [meta]);

  useEffect(() => {
    const wasActive = prevActiveRef.current;
    prevActiveRef.current = active;
    if (!wasActive && active) {
      setError(null);
      setInfo(null);
    }
  }, [active]);

  const allSelected = selectedPages.size === meta.pages.length;
  const noneSelected = selectedPages.size === 0;

  function togglePage(index: number) {
    setSelectedPages((prev) => {
      const next = new Set(prev);
      if (next.has(index)) {
        next.delete(index);
      } else {
        next.add(index);
      }
      return next;
    });
  }

  function selectAll() {
    setSelectedPages(new Set(meta.pages.map((p) => p.index)));
  }

  function selectNone() {
    setSelectedPages(new Set());
  }

  function switchMode(next: "video" | "audio") {
    setMode(next);
    setError(null);
    setInfo(null);
  }

  function handleRefresh() {
    setError(null);
    setInfo(null);
    onRefresh();
  }

  async function handleDownload() {
    const selectedId = mode === "audio" ? selectedAudioId : selectedFormatId;
    if (!selectedId || selectedPages.size === 0) {
      const suffix = meta.pages.length > 1 ? "并至少勾选一个分 P" : "";
      setError(
        `${mode === "audio" ? "请选择音质" : "请选择清晰度"}${suffix}`,
      );
      setInfo(null);
      return;
    }

    setDownloading(true);
    setError(null);
    setInfo(null);
    try {
      const pageIndexes = [...selectedPages].sort((a, b) => a - b);
      const container =
        mode === "audio"
          ? audioFormat === "flac" && !audioIsHires
            ? "m4a"
            : audioFormat
          : null;
      const mediaLabel = mode === "audio" ? "音频" : "视频";
      const settings = await api.getSettings();
      const conflict = await runtime.checkDownloadConflict({
        video_id: meta.id,
        page_indexes: pageIndexes,
        format_id: selectedId,
        title: meta.title,
        uploader: meta.uploader ?? "",
        audio_format: container,
        url: meta.webpage_url,
      });

      if (conflict.downloading) {
        setError(`该${mediaLabel}已在下载队列中，请继续、等待或取消后再试`);
        return;
      }

      let saveAsCopy = false;
      if (conflict.file_exists) {
        if (settings.skip_existing) {
          // Skip decisions never reach the backend, so this frontend-only
          // outcome is the only trace of "why nothing downloaded".
          logUi(
            "download",
            `本地已存在，跳过 ${meta.id}${pageIndexes.length > 1 ? ` 的 ${pageIndexes.length} 个分 P` : ""}`,
            "warn",
          );
          setInfo(
            pageIndexes.length > 1
              ? "所选分 P 中已有本地文件，已跳过"
              : `本地已有该${mediaLabel}文件，已跳过`,
          );
          return;
        }
        saveAsCopy = true;
      }

      await runtime.enqueue({
        // The card is the meta's; the URL bar may already hold something else.
        // Downloading through the live input would pair that URL with this
        // meta's video id and title.
        url: meta.webpage_url,
        video_id: meta.id,
        title: meta.title,
        page_indexes: pageIndexes,
        format_id: selectedId,
        audio_format: container,
        save_as_copy: saveAsCopy,
        uploader: meta.uploader ?? "",
        thumbnail_url: meta.thumbnail ?? null,
        // Multi-P top-level duration is the playlist total, not per-page;
        // only single-P resolves carry a usable per-job duration.
        duration_secs: meta.pages.length === 1 ? meta.duration_secs ?? null : null,
      });
      onEnqueued(pageIndexes.length);
    } catch (err) {
      setError(toErrorMessage(err));
    } finally {
      setDownloading(false);
    }
  }

  return (
    <article className="video-card">
      <div className="video-top">
        <div className="video-thumb-wrap">
          <CoverThumb src={meta.thumbnail} variant="card" />
          {meta.pages.length > 1 && (
            <span className="thumb-badge">{meta.pages.length} P</span>
          )}
        </div>
        <div className="video-info">
          <h2>{meta.title}</h2>
          {meta.uploader && <p className="uploader">{meta.uploader}</p>}
          {meta.pages.length > 1 && (
            <p className="meta">
              {meta.pages.length} 个分 P · 已选 {selectedPages.size}
            </p>
          )}
        </div>
        <IconButton
          icon={RefreshCw}
          label="刷新"
          busy={refreshing}
          disabled={refreshing || downloading}
          onClick={handleRefresh}
        />
      </div>

      <div className="segmented" role="group" aria-label="下载类型">
        <button
          type="button"
          className={mode === "video" ? "segment-item on" : "segment-item"}
          aria-pressed={mode === "video"}
          onClick={() => switchMode("video")}
        >
          视频
        </button>
        <button
          type="button"
          className={mode === "audio" ? "segment-item on" : "segment-item"}
          aria-pressed={mode === "audio"}
          onClick={() => switchMode("audio")}
        >
          仅音频
        </button>
      </div>

      {mode === "video" ? (
        <div className="form-block">
          <div className="form-row">
            <label className="form-label" htmlFor={formatSelectId}>
              清晰度
            </label>
            {formatsLoading && meta.formats.length === 0 ? (
              <p className="loading-text">正在获取清晰度…</p>
            ) : (
              <select
                id={formatSelectId}
                className="format-select"
                value={selectedFormatId}
                onChange={(e) => setSelectedFormatId(e.target.value)}
                disabled={formatsLoading || meta.formats.length === 0}
              >
                {sortedFormats.map((f) => (
                  <option key={f.format_id} value={f.format_id}>
                    {f.label}
                  </option>
                ))}
              </select>
            )}
          </div>
          {!formatsLoading && !formatsError && formatsHint && (
            <p className="url-hint">{formatsHint}</p>
          )}
          {formatsError && (
            <p className="url-hint error">
              清晰度获取失败：{formatsError}
              <button
                type="button"
                className="btn btn-sm hint-action"
                onClick={handleRefresh}
                disabled={refreshing || downloading}
              >
                重试
              </button>
            </p>
          )}
        </div>
      ) : (
        <div className="audio-format-row">
          <div className="form-block">
            <label className="form-label" htmlFor={audioFormatSelectId}>
              音质
            </label>
            {formatsLoading && sortedAudioFormats.length === 0 ? (
              <p className="loading-text">正在获取音质…</p>
            ) : formatsError ? (
              <p className="url-hint error">
                音质获取失败：{formatsError}
                <button
                  type="button"
                  className="btn btn-sm hint-action"
                  onClick={handleRefresh}
                  disabled={refreshing || downloading}
                >
                  重试
                </button>
              </p>
            ) : sortedAudioFormats.length === 0 ? (
              <p className="loading-text">该视频暂无可下载的音频</p>
            ) : (
              <select
                id={audioFormatSelectId}
                className="format-select"
                value={selectedAudioId}
                onChange={(e) => setSelectedAudioId(e.target.value)}
              >
                {sortedAudioFormats.map((f) => (
                  <option key={f.format_id} value={f.format_id}>
                    {f.label}
                  </option>
                ))}
              </select>
            )}
          </div>
          <div className="form-block">
            <label className="form-label" htmlFor={audioContainerSelectId}>
              格式
            </label>
            <select
              id={audioContainerSelectId}
              className="format-select audio-container-select"
              value={audioFormat}
              disabled={sortedAudioFormats.length === 0}
              onChange={(e) =>
                setAudioFormat(e.target.value as "m4a" | "mp3" | "flac")
              }
            >
              {(["m4a", "mp3", "flac"] as const)
                .filter((fmt) => allowFlac || fmt !== "flac")
                .map((fmt) => (
                  <option
                    key={fmt}
                    value={fmt}
                    disabled={fmt === "flac" && !audioIsHires}
                  >
                    {fmt === "flac"
                      ? audioIsHires
                        ? "FLAC"
                        : "FLAC（需 Hi-Res）"
                      : fmt}
                  </option>
                ))}
            </select>
          </div>
        </div>
      )}

      {meta.pages.length > 1 && (
        <div className="parts">
          <div className="parts-head">
            <span className="parts-label">
              分 P <em>已选 {selectedPages.size} / {meta.pages.length}</em>
            </span>
            <div className="acts">
              <button
                type="button"
                className="btn btn-ghost"
                onClick={selectAll}
                disabled={allSelected}
              >
                全选
              </button>
              <button
                type="button"
                className="btn btn-ghost"
                onClick={selectNone}
                disabled={noneSelected}
              >
                全不选
              </button>
            </div>
          </div>
          <div className="parts-list" role="group" aria-label="分 P 列表">
            {meta.pages.map((page) => {
              const checked = selectedPages.has(page.index);
              return (
                <button
                  key={page.page_id}
                  type="button"
                  className="part"
                  aria-pressed={checked}
                  title={page.title}
                  onClick={() => togglePage(page.index)}
                >
                  <span
                    className={checked ? "check checked" : "check"}
                    aria-hidden="true"
                  >
                    {checked && <Check size={12} strokeWidth={2.4} />}
                  </span>
                  <span className="p-no">P{page.index}</span>
                  <span className="part-name">{page.title}</span>
                </button>
              );
            })}
          </div>
        </div>
      )}

      {info && <p className="url-hint">{info}</p>}
      {error && <p className="url-hint error">{error}</p>}

      <div className="card-foot">
        <span className="foot-note">共 {selectedPages.size} 项</span>
        <button
          type="button"
          data-action="download"
          className="btn btn-primary btn-download"
          onClick={() => void handleDownload()}
          disabled={
            refreshing ||
            downloading ||
            (mode === "video" &&
              (formatsLoading || !!formatsError || !selectedFormatId)) ||
            (mode === "audio" &&
              (formatsLoading ||
                !!formatsError ||
                !selectedAudioId ||
                sortedAudioFormats.length === 0)) ||
            noneSelected
          }
        >
          <DownloadIcon size={16} strokeWidth={2} />
          {downloading
            ? "加入队列…"
            : formatsLoading
              ? mode === "audio"
                ? "等待音质…"
                : "等待清晰度…"
              : selectedPages.size > 1
                ? `下载 ${selectedPages.size} 项`
                : "下载"}
        </button>
      </div>
    </article>
  );
}
