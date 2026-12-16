import { useEffect, useRef, useState } from "react";
import { getVersion } from "@tauri-apps/api/app";
import { openUrl } from "@tauri-apps/plugin-opener";
import { ExternalLink } from "lucide-react";
import packageJson from "../../../package.json";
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
import type { EngineVersions } from "../../types";
import { BrandMark } from "../BrandMark";

/** Same source as release bumps (`package.json`); Tauri runtime may refine via getVersion(). */
const PKG_VERSION = packageJson.version;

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
}

export function AboutSection({ active }: AboutSectionProps) {
  const [version, setVersion] = useState(PKG_VERSION);
  const [engineVersions, setEngineVersions] = useState<EngineVersions>();
  const [started, setStarted] = useState(false);
  const requestedRef = useRef(false);

  // Another section may be the one the modal opened on: do not hit getVersion /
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
    void getVersion()
      .then((v) => {
        if (!cancelled) setVersion(v);
      })
      .catch(() => {
        if (!cancelled) setVersion(PKG_VERSION);
      });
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

  const versionLabel = `v${version}`;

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

        <div className="about-ghost">
          <div className="about-ghost-group">
            <h3 className="about-cap">应用</h3>
            <AboutLink
              label="版本"
              value={versionLabel}
              title="打开发行说明"
              url={releaseUrl(version)}
            />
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
