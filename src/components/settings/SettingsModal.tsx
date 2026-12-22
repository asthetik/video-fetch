import { useId, useRef, type ReactNode } from "react";
import { createPortal } from "react-dom";
import {
  Download,
  FileCode2,
  Info,
  Palette,
  UserRound,
  X,
} from "lucide-react";
import { useModalFocus } from "../../lib/useModalFocus";
import type { UpdateController } from "../../hooks/useUpdateStatus";
import { AboutSection } from "./AboutSection";
import { DownloadSection } from "./DownloadSection";
import { LoginSection } from "./LoginSection";
import { LookSection } from "./LookSection";
import { NamingSection } from "./NamingSection";
import { useSettingsDraft } from "./useSettingsDraft";
import type { SettingsModalState, SettingsSection } from "./types";

interface SettingsModalProps {
  state: SettingsModalState;
  opener?: HTMLElement | null;
  update: UpdateController;
  onRequestInstall: (opener?: HTMLElement) => void;
  onSectionChange: (section: SettingsSection) => void;
  onClose: () => void;
}

const SECTIONS: {
  id: SettingsSection;
  label: string;
  icon: ReactNode;
}[] = [
  {
    id: "look",
    label: "外观",
    icon: <Palette size={16} strokeWidth={1.6} aria-hidden="true" />,
  },
  {
    id: "download",
    label: "下载",
    icon: <Download size={16} strokeWidth={1.6} aria-hidden="true" />,
  },
  {
    id: "naming",
    label: "文件命名",
    icon: <FileCode2 size={16} strokeWidth={1.6} aria-hidden="true" />,
  },
  {
    id: "login",
    label: "B 站登录",
    icon: <UserRound size={16} strokeWidth={1.6} aria-hidden="true" />,
  },
  {
    id: "about",
    label: "关于",
    icon: <Info size={16} strokeWidth={1.6} aria-hidden="true" />,
  },
];

export function SettingsModal({
  state,
  opener,
  update,
  onRequestInstall,
  onSectionChange,
  onClose,
}: SettingsModalProps) {
  // Mount the body only while open so the draft hook's unmount cleanup flushes
  // the last debounced edit and useModalFocus restores the opener's focus.
  if (!state.open) {
    return null;
  }
  return (
    <SettingsModalBody
      section={state.section}
      opener={opener}
      update={update}
      onRequestInstall={onRequestInstall}
      onSectionChange={onSectionChange}
      onClose={onClose}
    />
  );
}

interface SettingsModalBodyProps {
  section: SettingsSection;
  opener?: HTMLElement | null;
  update: UpdateController;
  onRequestInstall: (opener?: HTMLElement) => void;
  onSectionChange: (section: SettingsSection) => void;
  onClose: () => void;
}

function SettingsModalBody({
  section,
  opener,
  update,
  onRequestInstall,
  onSectionChange,
  onClose,
}: SettingsModalBodyProps) {
  const titleId = useId();
  const panelRef = useRef<HTMLDivElement>(null);
  const optionsRef = useRef<HTMLDivElement>(null);
  useModalFocus(true, panelRef, opener, onClose);
  // One draft controller for the whole modal: sections are never gated on
  // separate copies, so switching tabs neither flushes nor loses edits.
  const draft = useSettingsDraft();

  return createPortal(
    <div
      className="settings-overlay"
      role="presentation"
    >
      <div
        className="settings-mask"
        aria-hidden="true"
        onClick={onClose}
      />
      <div
        className="settings-panel"
        role="dialog"
        aria-modal="true"
        aria-labelledby={titleId}
        tabIndex={-1}
        ref={panelRef}
        onClick={(e) => e.stopPropagation()}
      >
        <div className="m-title" id={titleId}>
          设置
        </div>
        {/* v1 has no header actions: D5.1 removed the prototype's restore
            button because settings have no backend reset semantics. */}
        <div className="m-header">
          <button
            type="button"
            className="m-close"
            aria-label="关闭设置"
            title="关闭设置"
            onClick={onClose}
          >
            <X size={16} strokeWidth={1.75} aria-hidden="true" />
          </button>
        </div>
        <nav className="m-nav" aria-label="设置分类">
          <div className="m-nav-list">
            {SECTIONS.map((entry) => {
              const active = section === entry.id;
              return (
                <button
                  key={entry.id}
                  type="button"
                  className={`m-cell${active ? " active" : ""}`}
                  data-section={entry.id}
                  aria-pressed={active}
                  aria-controls={`settings-section-${entry.id}`}
                  onClick={() => {
                    onSectionChange(entry.id);
                    if (optionsRef.current) {
                      optionsRef.current.scrollTop = 0;
                    }
                  }}
                >
                  {entry.icon}
                  <span>{entry.label}</span>
                </button>
              );
            })}
          </div>
        </nav>
        <div className="m-options" ref={optionsRef}>
          <LookSection active={section === "look"} />
          <DownloadSection active={section === "download"} draft={draft} />
          <NamingSection active={section === "naming"} draft={draft} />
          <LoginSection active={section === "login"} />
          <AboutSection
            active={section === "about"}
            draft={draft}
            update={update}
            onRequestInstall={onRequestInstall}
          />
        </div>
      </div>
    </div>,
    document.body,
  );
}
