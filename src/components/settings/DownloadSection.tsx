import { FolderOpen } from "lucide-react";
import { toast } from "sonner";
import { api } from "../../lib/tauri";
import { toApiError, withToast } from "../../lib/asyncAction";
import { saveDirPlaceholder } from "../../lib/saveDirDisplay";
import { saveDirRowHint } from "../../lib/saveDirNotice";
import type { AppSettings } from "../../types";
import { SettingsGate } from "./SettingsGate";
import type { SettingsDraftController } from "./useSettingsDraft";

const CONCURRENCY_MIN = 1;
const CONCURRENCY_MAX = 16;

interface DownloadSectionProps {
  active: boolean;
  draft: SettingsDraftController;
}

export function DownloadSection({ active, draft }: DownloadSectionProps) {
  const { state, patch, saveDirNotice, reload } = draft;
  const saveDirHint = saveDirRowHint(saveDirNotice);

  async function handlePickDir() {
    try {
      const dir = await api.pickSaveDir();
      patch({ save_dir: dir });
    } catch (err) {
      // Cancel stays silent; anything else (e.g. a path we cannot persist)
      // must surface so the user can pick another folder.
      const { message, kind } = toApiError(err);
      if (kind !== "cancelled") {
        toast.error(message);
      }
    }
  }

  async function handleOpenSaveDir(settings: AppSettings) {
    const dir = settings.save_dir;
    if (!dir) {
      return;
    }
    await withToast(
      () => api.openPath(dir),
      (message) => toast.error(message),
    );
  }

  return (
    <section
      id="settings-section-download"
      className={`m-section${active ? " active" : ""}`}
      hidden={!active}
      aria-labelledby="settings-title-download"
    >
      <h2 className="m-section-title" id="settings-title-download">
        下载
      </h2>
      <SettingsGate state={state} onRetry={() => void reload()}>
        {(settings) => (
          <div className="mcard">
            <div className="set-row col">
              <div className="set-label">
                <label className="set-name" htmlFor="settings-save-dir">
                  保存目录
                </label>
                <div className="set-desc">下载完成的文件保存到这里</div>
              </div>
              <div className="set-control">
                <input
                  id="settings-save-dir"
                  type="text"
                  className="field-input"
                  value={settings.save_dir}
                  // A mounted settings modal always runs under a backend
                  // session that has an effective save dir; an empty setting
                  // means that dir cannot cross IPC as a String, not "not
                  // configured". With the unavailability hint shown the
                  // session fell back to the app-data dir, so the placeholder
                  // stands down and lets the hint below speak (see
                  // saveDirDisplay.ts).
                  placeholder={saveDirPlaceholder(settings.save_dir, saveDirHint !== null)}
                  readOnly
                />
                <button
                  type="button"
                  className="btn btn-outline"
                  onClick={() => void handlePickDir()}
                >
                  更改…
                </button>
                <button
                  type="button"
                  className="btn btn-outline"
                  // Nothing to open while an unprintable path stands in: the
                  // action would be an enabled no-op.
                  disabled={!settings.save_dir}
                  onClick={() => void handleOpenSaveDir(settings)}
                >
                  <FolderOpen size={14} strokeWidth={2} aria-hidden="true" />
                  打开
                </button>
              </div>
              {saveDirHint ? <p className="settings-hint warn">{saveDirHint}</p> : null}
            </div>

            <div className="set-row">
              <div className="set-label">
                <div className="set-name">同时下载数</div>
                <div className="set-desc">
                  同时进行的下载任务数；过高可能触发平台风控
                </div>
              </div>
              <div className="set-control">
                <input
                  type="range"
                  className="range"
                  min={CONCURRENCY_MIN}
                  max={CONCURRENCY_MAX}
                  step={1}
                  value={settings.concurrency}
                  aria-label="同时下载数"
                  onChange={(e) =>
                    patch({ concurrency: Number(e.target.value) }, { debounce: true })
                  }
                />
                <span className="range-val">{settings.concurrency}</span>
              </div>
            </div>

            <div className="set-row">
              <div className="set-label">
                <div className="set-name">跳过本地已有文件</div>
                <div className="set-desc">
                  开启后，主页点下载若检测到本地文件则直接跳过；关闭后，检测到本地文件会自动另存一份（不覆盖原文件）。
                </div>
              </div>
              <button
                type="button"
                role="switch"
                aria-checked={settings.skip_existing}
                aria-label="跳过本地已有文件"
                className={`switch${settings.skip_existing ? " on" : ""}`}
                onClick={() => patch({ skip_existing: !settings.skip_existing })}
              >
                <span className="switch-knob" />
              </button>
            </div>

            <div className="set-row">
              <div className="set-label">
                <div className="set-name">B 站离线包</div>
                <div className="set-desc">
                  下载 B 站视频完成后，在视频旁保存字幕、弹幕（ASS）、封面与 NFO 元数据；字幕需要登录 B 站，未登录时自动跳过。
                </div>
              </div>
              <button
                type="button"
                role="switch"
                aria-checked={settings.offline_package_enabled}
                aria-label="B 站离线包"
                className={`switch${settings.offline_package_enabled ? " on" : ""}`}
                onClick={() =>
                  patch({ offline_package_enabled: !settings.offline_package_enabled })
                }
              >
                <span className="switch-knob" />
              </button>
            </div>
          </div>
        )}
      </SettingsGate>
    </section>
  );
}
