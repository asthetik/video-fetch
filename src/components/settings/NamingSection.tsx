import { useState } from "react";
import { NamingPreview } from "../NamingPreview";
import { SettingsGate } from "./SettingsGate";
import type { SettingsDraftController } from "./useSettingsDraft";

const NAMING_PRESETS: { label: string; template: string }[] = [
  { label: "标题 + ID", template: "%(title)s [%(id)s].%(ext)s" },
  { label: "UP主 / 标题", template: "%(uploader)s/%(title)s [%(id)s].%(ext)s" },
  {
    label: "日期_标题",
    template: "%(timestamp>%Y-%m-%dT%H-%M-%S)s_%(title)s.%(ext)s",
  },
  {
    label: "日期_标题+ID",
    template: "%(timestamp>%Y-%m-%dT%H-%M-%S)s_%(title)s [%(id)s].%(ext)s",
  },
];

interface NamingSectionProps {
  active: boolean;
  draft: SettingsDraftController;
}

export function NamingSection({ active, draft }: NamingSectionProps) {
  const { state, patch, reload } = draft;
  const [customOpen, setCustomOpen] = useState(false);

  return (
    <section
      id="settings-section-naming"
      className={`m-section${active ? " active" : ""}`}
      hidden={!active}
      aria-labelledby="settings-title-naming"
    >
      <h2 className="m-section-title" id="settings-title-naming">
        文件命名
      </h2>
      <SettingsGate state={state} onRetry={() => void reload()}>
        {(settings) => {
          const activePreset = NAMING_PRESETS.find(
            (preset) => preset.template === settings.filename_template,
          );
          return (
            <div className="mcard">
              <div className="set-row col">
                <div className="set-label">
                  <div className="set-name">命名模板</div>
                  <div className="set-desc">
                    可用变量：title、id、uploader、timestamp / upload_date（本地时区）、ext
                  </div>
                </div>
                <div
                  className="preset-chips"
                  role="group"
                  aria-label="命名模板"
                >
                  {NAMING_PRESETS.map((preset) => {
                    const selected = activePreset?.template === preset.template;
                    return (
                      <button
                        key={preset.template}
                        type="button"
                        className={`preset-chip${selected ? " active" : ""}`}
                        aria-pressed={selected}
                        onClick={() => patch({ filename_template: preset.template })}
                      >
                        {preset.label}
                      </button>
                    );
                  })}
                </div>
              </div>

              <div className="set-row col">
                <details
                  className="custom-template"
                  open={customOpen}
                  onToggle={(e) =>
                    setCustomOpen((e.target as HTMLDetailsElement).open)
                  }
                >
                  <summary>自定义模板</summary>
                  <textarea
                    className="settings-textarea"
                    rows={2}
                    value={settings.filename_template}
                    aria-label="自定义命名模板"
                    onChange={(e) =>
                      patch(
                        { filename_template: e.target.value },
                        { debounce: true },
                      )
                    }
                    spellCheck={false}
                  />
                </details>
              </div>

              <div className="set-row col">
                <NamingPreview template={settings.filename_template} />
              </div>
            </div>
          );
        }}
      </SettingsGate>
    </section>
  );
}
