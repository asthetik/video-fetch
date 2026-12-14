import { Segmented } from "../Segmented";
import { useTheme } from "../../hooks/useTheme";

interface LookSectionProps {
  active: boolean;
}

export function LookSection({ active }: LookSectionProps) {
  const { mode, setMode } = useTheme();

  return (
    <section
      id="settings-section-look"
      className={`m-section${active ? " active" : ""}`}
      hidden={!active}
      aria-labelledby="settings-title-look"
    >
      <h2 className="m-section-title" id="settings-title-look">
        外观
      </h2>
      <div className="mcard">
        <div className="set-row">
          <div className="set-label">
            <div className="set-name">主题</div>
            <div className="set-desc">深浅色跟随系统或手动固定</div>
          </div>
          <div className="set-control">
            <Segmented
              options={[
                { value: "system", label: "跟随系统" },
                { value: "light", label: "浅色" },
                { value: "dark", label: "深色" },
              ]}
              value={mode}
              ariaLabel="主题"
              onChange={setMode}
            />
          </div>
        </div>
      </div>
    </section>
  );
}
