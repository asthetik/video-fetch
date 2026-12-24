import { useCallback, useEffect, useRef, useState } from "react";
import { openUrl } from "@tauri-apps/plugin-opener";
import { Download, ExternalLink, Info, Loader2, RefreshCw } from "lucide-react";
import { logUi } from "../../lib/activityLog";
import { toErrorMessage } from "../../lib/asyncAction";
import {
  AUTHOR_URL,
  LICENSE_URL,
  REPO_URL,
  releaseUrl,
  THIRD_PARTY_URL,
} from "../../lib/links";
import { api } from "../../lib/tauri";
import {
  describeUpdate,
  discardUpdateAction,
  discardUpdateLabel,
  showUpdateNotes,
  unsupportedUpdateHint,
  type UpdateAction,
} from "../../lib/updateUi";
import type { UpdateController } from "../../hooks/useUpdateStatus";
import type { EngineVersions } from "../../types";
import { BrandMark } from "../BrandMark";
import type { SettingsDraftController } from "./useSettingsDraft";

async function openExternal(url: string) {
  try {
    await openUrl(url);
  } catch (err) {
    logUi("about", `打开外部链接失败: ${toErrorMessage(err)}`, "warn");
  }
}

interface AboutLinkProps {
  label: string;
  value: string;
  /** Action phrase used for the tooltip and the accessible name. */
  title: string;
  url: string;
}

/** One compact external-link row: key on the left, blue value + arrow on the right. */
function AboutLink({ label, value, title, url }: AboutLinkProps) {
  return (
    <button
      type="button"
      className="about-row about-link"
      data-action="open-external"
      title={title}
      aria-label={`${label} ${value}，${title}`}
      onClick={() => void openExternal(url)}
    >
      <span className="about-key">{label}</span>
      <span className="about-val-wrap">
        <span className="about-val">{value}</span>
        <ExternalLink
          className="about-ext"
          size={12}
          strokeWidth={2}
          aria-hidden="true"
        />
      </span>
    </button>
  );
}

interface AboutSectionProps {
  active: boolean;
  draft: SettingsDraftController;
  update: UpdateController;
  /** Opens the restart confirmation (if needed) and starts installing. */
  onRequestInstall: (opener?: HTMLElement) => void;
}

export function AboutSection({
  active,
  draft,
  update,
  onRequestInstall,
}: AboutSectionProps) {
  const [engineVersions, setEngineVersions] = useState<EngineVersions>();
  const [started, setStarted] = useState(false);
  const requestedRef = useRef(false);

  // Another section may be the one the modal opened on: do not hit
  // getEngineVersions until About is actually visited.
  useEffect(() => {
    if (active && !requestedRef.current) {
      requestedRef.current = true;
      setStarted(true);
    }
  }, [active]);

  useEffect(() => {
    if (!started) {
      return;
    }
    let cancelled = false;
    api
      .getEngineVersions()
      .then((v) => {
        if (!cancelled) setEngineVersions(v);
      })
      .catch((err) => {
        if (!cancelled) {
          logUi("about", `获取引擎版本失败: ${toErrorMessage(err)}`, "warn");
        }
      });
    return () => {
      cancelled = true;
    };
  }, [started]);

  const status = update.status;
  const copy = describeUpdate(status);
  const settings = draft.state.status === "ready" ? draft.state.data : null;
  // An unsupported install cannot run auto-update: show the switch off so it
  // never reads "on but disabled" when shared settings come from another format.
  const autoUpdateOn =
    (settings?.auto_update_enabled ?? false) && status?.supported === true;
  const version = status?.availableVersion ?? null;
  const discardAction = discardUpdateAction(
    status,
    settings?.auto_update_enabled ?? null,
  );

  const runAction = useCallback(
    async (action: UpdateAction, opener?: HTMLElement) => {
      if (!status) return;
      if (action === "install") {
        onRequestInstall(opener);
        return;
      }
      if (action === "retry") {
        // The retry target is whichever operation failed last. Install keeps
        // its downloaded package; check and download re-run their requests.
        if (status.errorKind === "install") {
          onRequestInstall(opener);
          return;
        }
        if (status.errorKind === "check") {
          await update.check();
          return;
        }
        await update.download();
        return;
      }
      if (action === "check") {
        await update.check();
        return;
      }
      await update.download();
    },
    [onRequestInstall, status, update],
  );

  function toggleAutoUpdate() {
    if (!settings || !status?.supported) return;
    // Patch is immediate (no debounce): the backend starts or discards the
    // background download when save_settings applies the new value.
    draft.patch({ auto_update_enabled: !settings.auto_update_enabled });
  }

  function discardUpdate() {
    if (
      !settings ||
      !status?.supported ||
      settings.auto_update_enabled ||
      status.autoUpdateEnabled ||
      !discardAction
    ) {
      return;
    }
    // Discards the in-flight download or ready package directly; the switch
    // stays off and the returned snapshot updates the card.
    void update.discard();
  }

  let actionButton = null;
  if (status?.phase === "checking") {
    actionButton = (
      <button type="button" className="btn btn-outline" disabled>
        <Loader2
          className="update-spin"
          size={14}
          strokeWidth={2}
          aria-hidden="true"
        />
        检查更新
      </button>
    );
  } else if (copy.action === "check") {
    actionButton = (
      <button
        type="button"
        className="btn btn-outline"
        onClick={() => void runAction("check")}
      >
        <RefreshCw size={14} strokeWidth={2} aria-hidden="true" />
        检查更新
      </button>
    );
  } else if (copy.action === "download") {
    actionButton = (
      <button
        type="button"
        className="btn btn-primary"
        onClick={() => void runAction("download")}
      >
        <Download size={14} strokeWidth={2} aria-hidden="true" />
        下载更新
      </button>
    );
  } else if (copy.action === "install") {
    actionButton = (
      <button
        type="button"
        className="btn btn-primary"
        onClick={(event) => void runAction("install", event.currentTarget)}
      >
        重启并安装
      </button>
    );
  } else if (copy.action === "retry") {
    actionButton = (
      <button
        type="button"
        className="btn btn-outline"
        onClick={(event) => void runAction("retry", event.currentTarget)}
      >
        <RefreshCw size={14} strokeWidth={2} aria-hidden="true" />
        重试
      </button>
    );
  }

  return (
    <section
      id="settings-section-about"
      className={`m-section about-section${active ? " active" : ""}`}
      hidden={!active}
      aria-labelledby="settings-title-about"
    >
      <h2 className="m-section-title" id="settings-title-about">
        关于
      </h2>
      <div className="about-wrap">
        <div className="about-head">
          <BrandMark className="brand-mark" />
          <div className="about-head-text">
            <div className="about-name">影取 Video Fetch</div>
            <p className="about-tag">
              轻量桌面视频下载器；当前支持哔哩哔哩（B 站）与 YouTube，下载引擎为 yt-dlp。
            </p>
          </div>
        </div>

        <div className="mcard update-card">
          <div className="set-row update-block">
            <div className="update-top">
              <div className="set-label">
                <div className="set-name">版本</div>
                <div className="set-desc">{copy.desc}</div>
              </div>
              <div className="set-control">
                {discardAction ? (
                  <button
                    type="button"
                    className="btn btn-outline"
                    data-action="discard-update"
                    onClick={discardUpdate}
                  >
                    {discardUpdateLabel(discardAction)}
                  </button>
                ) : null}
                {actionButton}
              </div>
            </div>
            {status?.phase === "downloading" && status.progress !== null ? (
              <div className="progress">
                <span style={{ width: `${status.progress}%` }} />
              </div>
            ) : null}
            {copy.hint ? <p className="settings-hint warn">{copy.hint}</p> : null}
            {status && !status.supported ? (
              <p className="settings-hint">
                {unsupportedUpdateHint(status)}
              </p>
            ) : null}
            {status && version && showUpdateNotes(status) ? (
              <div className="update-notes">
                {status.notes ? (
                  <div
                    className="update-notes-scroll"
                    role="region"
                    aria-label="更新说明"
                    tabIndex={0}
                  >
                    <p className="update-notes-text">{status.notes}</p>
                  </div>
                ) : null}
                <button
                  type="button"
                  className="update-notes-link"
                  onClick={() => void openExternal(releaseUrl(version))}
                >
                  查看更新说明
                  <ExternalLink size={12} strokeWidth={2} aria-hidden="true" />
                </button>
              </div>
            ) : null}
          </div>
          <div className="set-row">
            <div className="set-label">
              <div className="set-name-row">
                <div className="set-name">自动更新</div>
                {/* The hint shows on hover or keyboard focus; Escape closes the
                    settings modal and unmounts it together with the hint. */}
                <span className="set-hint">
                  <button
                    type="button"
                    className="set-hint-trigger"
                    aria-label="自动更新说明"
                    aria-describedby="auto-update-hint"
                  >
                    <Info size={14} strokeWidth={1.8} aria-hidden="true" />
                  </button>
                  <span
                    className="set-hint-tip"
                    id="auto-update-hint"
                    role="tooltip"
                  >
                    检测到新版本后在后台自动下载；下载完成后提示你重启安装
                  </span>
                </span>
              </div>
            </div>
            <div className="set-control">
              <button
                type="button"
                role="switch"
                aria-checked={autoUpdateOn}
                aria-label="自动更新"
                aria-describedby="auto-update-hint"
                title="自动更新"
                className={`switch${autoUpdateOn ? " on" : ""}`}
                disabled={!settings || !status?.supported}
                onClick={toggleAutoUpdate}
              >
                <span className="switch-knob" />
              </button>
            </div>
          </div>
        </div>

        <div className="about-ghost">
          <div className="about-ghost-group">
            <h3 className="about-cap">应用</h3>
            <AboutLink
              label="作者"
              value="asthetik"
              title="打开 GitHub 主页"
              url={AUTHOR_URL}
            />
            <AboutLink
              label="源码"
              value="asthetik/video-fetch"
              title="打开 GitHub 仓库"
              url={REPO_URL}
            />
            <AboutLink
              label="许可证"
              value="Apache-2.0"
              title="打开许可证全文"
              url={LICENSE_URL}
            />
          </div>

          <div className="about-ghost-group">
            <h3 className="about-cap">引擎与许可</h3>
            <div className="about-row">
              <span className="about-key">yt-dlp</span>
              <span className="about-chip">内置</span>
              <span className="about-desc">视频解析与下载引擎</span>
              <span className="about-mono">{engineVersions?.ytDlp ?? "—"}</span>
            </div>
            <div className="about-row">
              <span className="about-key">ffmpeg</span>
              <span className="about-chip">内置</span>
              <span className="about-desc">音视频封装与转码</span>
              <span className="about-mono">{engineVersions?.ffmpeg ?? "—"}</span>
            </div>
            <div className="about-row">
              <span className="about-key">deno</span>
              <span className="about-chip">内置</span>
              <span className="about-desc">YouTube 解析 JavaScript 运行时</span>
              <span className="about-mono">{engineVersions?.deno ?? "—"}</span>
            </div>
            <AboutLink
              label="开源许可"
              value="THIRD_PARTY.md"
              title="打开仓库说明"
              url={THIRD_PARTY_URL}
            />
          </div>
        </div>

        <p className="about-note">
          发行包中的第三方组件各有独立许可证，详见仓库说明。
        </p>
      </div>
    </section>
  );
}
