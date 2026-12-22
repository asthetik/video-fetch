import { useEffect, useLayoutEffect, useRef, useState, type ReactNode } from "react";
import {
  CirclePlus,
  FileText,
  History,
  Info,
  PanelLeft,
  Settings2,
} from "lucide-react";
import { BrandMark } from "./BrandMark";
import { isMacUserAgent } from "../lib/platform";
import { SOURCE_NAV, type SourceNavEntry } from "../lib/sources";
import type { UpdateBadge } from "../lib/updateUi";
import { SourceGlyph } from "./SourceGlyph";
import type { AppPage, GlobalPage } from "./PageTransition";
import type { SettingsSection } from "./settings/types";

interface SidebarProps {
  page: AppPage;
  collapsed: boolean;
  /** Update state badge on the 关于 row; null hides it. */
  updateBadge: UpdateBadge | null;
  onToggleCollapsed: (collapsed: boolean) => void;
  onNavigate: (page: AppPage) => void;
  onOpenSettings: (section: SettingsSection, opener: HTMLElement) => void;
  onNewDownload: () => void;
}

interface NavEntry {
  id: AppPage;
  label: string;
  icon: ReactNode;
}

function sourceNavIcon(entry: SourceNavEntry): ReactNode {
  return <SourceGlyph icon={entry.icon} className="nav-glyph" />;
}

const SOURCE_ENTRIES: NavEntry[] = SOURCE_NAV.map((entry) => ({
  ...entry,
  icon: sourceNavIcon(entry),
}));

const GLOBAL_NAV: { id: GlobalPage; label: string; icon: ReactNode }[] = [
  { id: "history", label: "历史记录", icon: <History size={17} strokeWidth={1.6} aria-hidden="true" /> },
  { id: "logs", label: "日志", icon: <FileText size={17} strokeWidth={1.6} aria-hidden="true" /> },
];

// Settings and about open the shared settings modal on the matching section.
const FOOT_NAV: {
  id: "settings" | "about";
  section: SettingsSection;
  label: string;
  icon: ReactNode;
}[] = [
  { id: "settings", section: "look", label: "设置", icon: <Settings2 size={17} strokeWidth={1.6} aria-hidden="true" /> },
  { id: "about", section: "about", label: "关于", icon: <Info size={17} strokeWidth={1.6} aria-hidden="true" /> },
];

const IS_MAC =
  typeof navigator !== "undefined" && isMacUserAgent(navigator.userAgent);
const SHORTCUT_LABEL = IS_MAC ? "⌘N" : "Ctrl+N";
/** aria-keyshortcuts takes WAI-ARIA key tokens, not the displayed glyph. */
const SHORTCUT_KEYS = IS_MAC ? "Meta+N" : "Control+N";

/** Wide-content fade-out length; the rail layout swaps in at settle, halfway
 * through the 300ms sidebar slide. */
const COLLAPSE_SETTLE_MS = 150;

export function Sidebar({
  page,
  collapsed,
  updateBadge,
  onToggleCollapsed,
  onNavigate,
  onOpenSettings,
  onNewDownload,
}: SidebarProps) {
  const collapseBtnRef = useRef<HTMLButtonElement>(null);
  const expandBtnRef = useRef<HTMLButtonElement>(null);
  const moveFocusRef = useRef(false);

  // Keep the expanded content mounted and frozen at its expanded width while
  // it fades out; only a settled collapse swaps to the rail layout.
  const [settled, setSettled] = useState(collapsed);
  useLayoutEffect(() => {
    if (!collapsed) {
      setSettled(false);
      return;
    }
    const calm =
      typeof window.matchMedia === "function" &&
      window.matchMedia("(prefers-reduced-motion: reduce)").matches;
    if (calm) {
      setSettled(true);
      return;
    }
    const timer = window.setTimeout(() => setSettled(true), COLLAPSE_SETTLE_MS);
    return () => window.clearTimeout(timer);
  }, [collapsed]);
  const wide = !collapsed || !settled;
  // Only a live collapse fades the rail in; a cold collapsed start stays still.
  const animateRail = useRef(!collapsed);
  if (!collapsed) {
    animateRail.current = true;
  }
  const innerClass = [
    "sidebar-inner",
    !wide ? "rail" : "",
    !wide && animateRail.current ? "rail-in" : "",
    collapsed && wide ? "fading" : "",
  ]
    .filter(Boolean)
    .join(" ");

  // Collapsing hides the button that was just pressed: hand focus to the
  // counterpart so keyboard users stay inside the sidebar. The rail toggle
  // only exists once the collapse settles, and the delayed handoff must not
  // steal focus the user moved elsewhere during the fade.
  useEffect(() => {
    if (!moveFocusRef.current) {
      return;
    }
    if (collapsed && !settled) {
      return;
    }
    moveFocusRef.current = false;
    const active = document.activeElement;
    const pressed = collapsed ? collapseBtnRef.current : expandBtnRef.current;
    const counterpart = collapsed ? expandBtnRef.current : collapseBtnRef.current;
    if (
      active &&
      active !== document.body &&
      active !== pressed &&
      active !== counterpart
    ) {
      return;
    }
    const target = collapsed ? expandBtnRef.current : collapseBtnRef.current;
    target?.focus({ preventScroll: true });
  }, [collapsed, settled]);

  function toggle(next: boolean) {
    moveFocusRef.current = true;
    onToggleCollapsed(next);
  }

  function renderItem(entry: NavEntry) {
    const active = page === entry.id;
    return (
      <button
        key={entry.id}
        type="button"
        className={`nav-item${active ? " active" : ""}`}
        data-nav={entry.id}
        title={entry.label}
        aria-label={entry.label}
        aria-current={active ? "page" : undefined}
        onClick={() => onNavigate(entry.id)}
      >
        {entry.icon}
        <span>{entry.label}</span>
      </button>
    );
  }

  function renderFootItem(entry: (typeof FOOT_NAV)[number]) {
    // Only the 关于 row carries the update badge; the whole row stays the
    // single interactive control that opens the About section.
    const badge = entry.id === "about" ? updateBadge : null;
    return (
      <button
        key={entry.id}
        type="button"
        className="nav-item"
        data-nav={entry.id}
        title={entry.label}
        aria-label={badge ? `${entry.label}，${badge.title}` : entry.label}
        aria-haspopup="dialog"
        onClick={(e) => onOpenSettings(entry.section, e.currentTarget)}
      >
        {entry.icon}
        <span>{entry.label}</span>
        {badge ? (
          <span className="nav-badge" title={badge.title}>
            {badge.text}
          </span>
        ) : null}
      </button>
    );
  }

  return (
    <aside
      id="app-sidebar"
      className={`sidebar${collapsed ? " collapsed" : ""}`}
    >
      <div className={innerClass}>
        <div
          className="logo-row"
          data-tauri-drag-region={IS_MAC ? "deep" : undefined}
        >
          <span className="brand">
            <BrandMark className="brand-mark" />
            <span className="brand-name">影取</span>
          </span>
          <button
            ref={collapseBtnRef}
            type="button"
            className="icon-btn sidebar-toggle"
            aria-label="收起侧栏"
            title="收起侧栏"
            aria-controls="app-sidebar"
            aria-expanded={!collapsed}
            onClick={() => toggle(true)}
          >
            <PanelLeft size={16} strokeWidth={1.75} aria-hidden="true" />
          </button>
          <button
            ref={expandBtnRef}
            type="button"
            className="rail-expand"
            aria-label="展开侧栏"
            title="展开侧栏"
            aria-controls="app-sidebar"
            aria-expanded={!collapsed}
            onClick={() => toggle(false)}
          >
            <PanelLeft size={18} strokeWidth={1.75} aria-hidden="true" />
          </button>
        </div>

        <div className="new-task-row">
          <button
            type="button"
            className="new-task"
            aria-label="新建下载"
            aria-keyshortcuts={SHORTCUT_KEYS}
            title="新建下载"
            onClick={onNewDownload}
          >
            <CirclePlus size={14} strokeWidth={1.6} aria-hidden="true" />
            <span className="new-task-label">新建下载</span>
            <span className="new-task-shortcut" aria-hidden="true">
              {SHORTCUT_LABEL}
            </span>
          </button>
        </div>

        <nav className="nav" aria-label="主导航">
          <div className="nav-group">{SOURCE_ENTRIES.map(renderItem)}</div>
          <div className="nav-group">{GLOBAL_NAV.map(renderItem)}</div>
        </nav>

        <nav className="foot-area" aria-label="辅助导航">
          <div className="nav-group">{FOOT_NAV.map(renderFootItem)}</div>
        </nav>
      </div>
    </aside>
  );
}
