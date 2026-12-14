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

interface LinkCardProps {
  label: string;
  value: string;
  hint: string;
  url: string;
}

function LinkCard({ label, value, hint, url }: LinkCardProps) {
  return (
    <button
      type="button"
      className="link-card"
      data-action="open-external"
      onClick={() => void openExternal(url)}
    >
      <span className="lc-label">{label}</span>
      <span className="lc-value">{value}</span>
      <span className="lc-hint">
        {hint}
        <ExternalLink size={12} strokeWidth={2} aria-hidden="true" />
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
      className={`m-section${active ? " active" : ""}`}
      hidden={!active}
      aria-labelledby="settings-title-about"
    >
      <h2 className="m-section-title" id="settings-title-about">
        关于
      </h2>
      <div className="mcard">
        <div className="about-hero">
          <BrandMark className="brand-mark" />
          <div>
            <div className="about-name">影取 Video Fetch</div>
            <div className="about-tag">
              轻量桌面视频下载器；当前支持哔哩哔哩（B 站），下载引擎为 yt-dlp。
            </div>
          </div>
          <span className="ver-pill">{versionLabel}</span>
        </div>
      </div>

      <div className="about-links">
        <LinkCard label="作者" value="asthetik" hint="GitHub 主页" url={AUTHOR_URL} />
        <LinkCard
          label="版本"
          value={versionLabel}
          hint="发行说明"
          url={releaseUrl(version)}
        />
        <LinkCard label="许可证" value="Apache-2.0" hint="许可证全文" url={LICENSE_URL} />
        <LinkCard
          label="源码"
          value="asthetik/video-fetch"
          hint="GitHub 仓库"
          url={REPO_URL}
        />
      </div>

      <div className="set-group">
        <h3 className="set-group-title">第三方组件</h3>
        <div className="mcard">
          <div className="set-row">
            <div className="set-label">
              <div className="set-name">yt-dlp</div>
              <div className="set-desc">视频解析与下载引擎</div>
            </div>
            <span className="mono-val">{engineVersions?.ytDlp ?? "—"}</span>
          </div>
          <div className="set-row">
            <div className="set-label">
              <div className="set-name">ffmpeg</div>
              <div className="set-desc">音视频封装与转码</div>
            </div>
            <span className="mono-val">{engineVersions?.ffmpeg ?? "—"}</span>
          </div>
          <div className="set-row">
            <div className="set-label">
              <div className="set-name">开源许可</div>
              <div className="set-desc">
                发行包中的第三方组件各有独立许可证，详见仓库说明
              </div>
            </div>
            <div className="set-control">
              <button
                type="button"
                className="btn btn-outline"
                onClick={() => void openExternal(THIRD_PARTY_URL)}
              >
                打开 THIRD_PARTY.md
              </button>
            </div>
          </div>
        </div>
      </div>
    </section>
  );
}
