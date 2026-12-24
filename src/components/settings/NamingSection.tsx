import { useId, useState } from "react";
import { findNamingPreset, NAMING_PRESETS } from "../../lib/namingPresets";
import { NamingPreview } from "../NamingPreview";
import { SettingsGate } from "./SettingsGate";
import { validateFilenameTemplate } from "../../lib/namingTemplate";
import type { SettingsDraftController } from "./useSettingsDraft";

interface NamingSectionProps {
  active: boolean;
  draft: SettingsDraftController;
}

export function NamingSection({ active, draft }: NamingSectionProps) {
  const { state, patch, reload } = draft;
  const [customOpen, setCustomOpen] = useState(false);
  // Invalid intermediate text stays local: the shared draft keeps the last
  // valid template so nothing invalid is queued for save_settings.
  const [editingTemplate, setEditingTemplate] = useState<string | null>(null);
  const templateErrorId = useId();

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
          const template = editingTemplate ?? settings.filename_template;
          const validationError = validateFilenameTemplate(template);
          const activePreset = findNamingPreset(template);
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
                        onClick={() => {
                          setEditingTemplate(null);
                          patch({ filename_template: preset.template });
                        }}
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
                    value={template}
                    aria-label="自定义命名模板"
                    aria-invalid={validationError ? true : undefined}
                    aria-describedby={
                      validationError ? templateErrorId : undefined
                    }
                    onChange={(e) => {
                      const next = e.target.value;
                      setEditingTemplate(next);
                      if (validateFilenameTemplate(next) === null) {
                        patch(
                          { filename_template: next },
                          { debounce: true },
                        );
                      }
                    }}
                    spellCheck={false}
                  />
                  {validationError ? (
                    <p
                      className="url-hint error"
                      id={templateErrorId}
                      role="alert"
                    >
                      {validationError}
                    </p>
                  ) : null}
                </details>
              </div>

              <div className="set-row col">
                <NamingPreview
                  template={
                    validationError ? settings.filename_template : template
                  }
                />
              </div>
            </div>
          );
        }}
      </SettingsGate>
    </section>
  );
}
