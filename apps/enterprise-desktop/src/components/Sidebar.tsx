import { useEffect, useMemo, useState } from "react";
import type { AppStatusDto } from "../api";
import { reportNonFatalError } from "../utils/errorReport";
import {
  BrandLogo,
  CraftAppIcon,
  IconBoard,
  IconChat,
  IconCommand,
  IconCpu,
  IconPanelLeftClose,
  IconPanelLeftOpen,
  IconPlus,
  IconRefresh,
  IconSettings,
} from "./Icons";

export type MainTabKey = "chat" | "board" | "settings";

const SIDEBAR_COLLAPSED_STORAGE_KEY = "eaa_sidebar_collapsed_v2";

const KNOWN_APP_TONES = new Set([
  "word",
  "grid",
  "deck",
  "pdf",
  "mail",
  "note",
  "cad",
  "solid",
  "photo",
  "vector",
  "fig",
  "film",
  "effect",
  "craft-anything",
  "skylark",
  "zalo",
]);

export function getAppToneClass(appName: string): string {
  const key = appName.trim().toLowerCase();
  return KNOWN_APP_TONES.has(key) ? `app-tone-${key}` : "app-tone-default";
}

export interface SidebarProps {
  activeTab: MainTabKey;
  onSelectTab: (tab: MainTabKey) => void;
  apps: AppStatusDto[];
  launchingApp: string | null;
  onLaunchApp: (app: AppStatusDto) => void;
  onOpenCraftAppsSettings: () => void;
  onOpenCommandPalette: () => void;
  modelName: string;
  appVersion?: string;
  updateAvailable?: boolean;
}

export default function Sidebar({
  activeTab,
  onSelectTab,
  apps,
  launchingApp,
  onLaunchApp,
  onOpenCraftAppsSettings,
  onOpenCommandPalette,
  modelName,
  appVersion = "0.4.0",
  updateAvailable = false,
}: SidebarProps) {
  const [collapsed, setCollapsed] = useState<boolean>(() => {
    try {
      const saved = localStorage.getItem(SIDEBAR_COLLAPSED_STORAGE_KEY);
      return saved === null ? true : saved === "true";
    } catch {
      return true;
    }
  });
  const [floatingTooltip, setFloatingTooltip] = useState<{
    text: string;
    top: number;
    left: number;
  } | null>(null);

  useEffect(() => {
    if (!collapsed) {
      setFloatingTooltip(null);
    }
  }, [collapsed]);

  const showCollapsedTooltip = (el: HTMLElement | null) => {
    if (!collapsed || !el) return;
    const text = el.getAttribute("data-tooltip");
    if (!text) return;
    const rect = el.getBoundingClientRect();
    setFloatingTooltip({
      text,
      top: rect.top + rect.height / 2,
      left: rect.right + 10,
    });
  };

  const hideCollapsedTooltip = () => {
    setFloatingTooltip(null);
  };

  useEffect(() => {
    try {
      localStorage.setItem(SIDEBAR_COLLAPSED_STORAGE_KEY, String(collapsed));
    } catch (err) {
      reportNonFatalError("Sidebar.persistCollapsedState", err);
    }
  }, [collapsed]);

  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if ((e.ctrlKey || e.metaKey) && !e.shiftKey && !e.altKey && e.key.toLowerCase() === "b") {
        e.preventDefault();
        setCollapsed((v) => !v);
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, []);

  const installedApps = useMemo(
    () => apps.filter((a) => a.status === "Ready" || a.status === "Running"),
    [apps],
  );

  const toggleLabel = collapsed
    ? "Mở rộng thanh điều hướng (Ctrl+B)"
    : "Thu gọn thanh điều hướng (Ctrl+B)";

  return (
    <aside
      className={`sidebar${collapsed ? " collapsed" : ""}`}
      aria-label="Điều hướng chính"
      onMouseOver={(e) => {
        if (!collapsed) return;
        const target = (e.target as HTMLElement | null)?.closest("[data-tooltip]") as HTMLElement | null;
        if (target) {
          showCollapsedTooltip(target);
        } else {
          hideCollapsedTooltip();
        }
      }}
      onMouseLeave={hideCollapsedTooltip}
      onFocusCapture={(e) => {
        if (!collapsed) return;
        const target = (e.target as HTMLElement | null)?.closest("[data-tooltip]") as HTMLElement | null;
        if (target) showCollapsedTooltip(target);
      }}
      onBlurCapture={hideCollapsedTooltip}
    >
      <div className="sidebar-header">
        <div className="sidebar-brand" title="Enterprise AI Agent">
          <div className="brand-mark">
            <BrandLogo size={20} />
          </div>
          <div className="brand-text">
            <div className="brand-title">Enterprise AI</div>
            <div className="brand-sub">
              <span>v{appVersion} • User-Space</span>
              {updateAvailable && (
                <span className="brand-update-dot" title="Có bản cập nhật EAA mới" />
              )}
            </div>
          </div>
        </div>
        <button
          type="button"
          className="sidebar-toggle-btn"
          onClick={() => setCollapsed((v) => !v)}
          title={toggleLabel}
          aria-label={toggleLabel}
          data-tooltip={collapsed ? "Mở rộng (Ctrl+B)" : "Thu gọn (Ctrl+B)"}
        >
          {collapsed ? <IconPanelLeftOpen size={17} /> : <IconPanelLeftClose size={17} />}
        </button>
      </div>

      <div className="sidebar-scroll" onScroll={hideCollapsedTooltip}>
        <div className="sidebar-section">
          <div className="sidebar-section-header">
            <span className="sidebar-section-label">Không gian làm việc</span>
          </div>

          <button
            type="button"
            className={`nav-item${activeTab === "chat" ? " active" : ""}`}
            onClick={() => onSelectTab("chat")}
            title="Copilot Chat"
            data-tooltip="Copilot Chat"
          >
            <span className="nav-item-icon">
              <IconChat size={18} />
            </span>
            <span className="nav-item-label">Copilot Chat</span>
          </button>

          <button
            type="button"
            className={`nav-item${activeTab === "board" ? " active" : ""}`}
            onClick={() => onSelectTab("board")}
            title="Control Board — Dashboard theo dõi"
            data-tooltip="Control Board • Dashboard theo dõi"
          >
            <span className="nav-item-icon">
              <IconBoard size={18} />
            </span>
            <span className="nav-item-label">Control Board</span>
            <span className="nav-item-badge">Dashboard</span>
          </button>
        </div>

        <div className="sidebar-section">
          <div className="sidebar-section-header">
            <span className="sidebar-section-label">Ứng dụng</span>
            <button
              type="button"
              className="sidebar-section-action"
              onClick={onOpenCraftAppsSettings}
              title="Quản lý & cài đặt Ứng dụng EAA"
              aria-label="Quản lý & cài đặt Ứng dụng EAA"
            >
              <IconPlus size={14} />
            </button>
          </div>

          {installedApps.length > 0 ? (
            installedApps.map((app) => {
              const isBusy = launchingApp === app.name;
              const isRunning = app.status === "Running";
              const tooltipText = isBusy
                ? `Đang mở ${app.displayName}...`
                : isRunning
                  ? `${app.displayName} (Đang chạy)`
                  : `Mở ${app.displayName}`;

              return (
                <button
                  type="button"
                  key={app.name}
                  className="nav-item app-launcher-item"
                  disabled={isBusy}
                  onClick={() => onLaunchApp(app)}
                  title={tooltipText}
                  data-tooltip={tooltipText}
                >
                  <span className={`nav-item-icon app-icon-pill ${getAppToneClass(app.name)}`}>
                    {isBusy ? (
                      <IconRefresh size={15} className="spin" />
                    ) : (
                      <CraftAppIcon appId={app.name} size={15} />
                    )}
                    {isRunning && <span className="app-status-dot" aria-label="Đang chạy" />}
                  </span>
                  <span className="nav-item-label">{app.displayName}</span>
                  {isBusy ? (
                    <span className="nav-item-badge">Đang mở...</span>
                  ) : isRunning ? (
                    <span className="nav-item-badge">Running</span>
                  ) : null}
                </button>
              );
            })
          ) : (
            <button
              type="button"
              className="sidebar-empty-apps"
              onClick={onOpenCraftAppsSettings}
              title="Mở Cài đặt → Ứng dụng EAA để cài đặt ứng dụng"
              data-tooltip="Cài ứng dụng EAA"
            >
              + Cài ứng dụng EAA
            </button>
          )}
        </div>
      </div>

      <div className="sidebar-bottom">
        <button
          type="button"
          className="nav-item sidebar-quick-cmd"
          onClick={onOpenCommandPalette}
          title="Lệnh nhanh (Ctrl+K)"
          data-tooltip="Lệnh nhanh (Ctrl+K)"
        >
          <span className="nav-item-icon">
            <IconCommand size={17} />
          </span>
          <span className="nav-item-label">Lệnh nhanh</span>
          <span className="nav-item-badge">Ctrl+K</span>
        </button>

        <button
          type="button"
          className={`nav-item${activeTab === "settings" ? " active" : ""}`}
          onClick={() => onSelectTab("settings")}
          title={updateAvailable ? "Cài đặt (Có bản cập nhật EAA mới)" : "Cài đặt"}
          data-tooltip={updateAvailable ? "Cài đặt • Có bản cập nhật" : "Cài đặt"}
        >
          <span className="nav-item-icon sidebar-settings-icon-wrap">
            <IconSettings size={18} />
            {updateAvailable && (
              <span className="sidebar-update-dot" aria-label="Có bản cập nhật mới" />
            )}
          </span>
          <span className="nav-item-label">Cài đặt</span>
          {updateAvailable && (
            <span className="nav-item-badge sidebar-update-badge">Mới</span>
          )}
        </button>

        <div
          className="sidebar-model-pill"
          title={`Model LLM: ${modelName}`}
          data-tooltip={`LLM: ${modelName}`}
        >
          <span className="nav-item-icon">
            <IconCpu size={15} />
          </span>
          <span className="nav-item-label">{modelName}</span>
        </div>
      </div>
      {collapsed && floatingTooltip && (
        <div
          className="sidebar-floating-tooltip"
          style={{ top: floatingTooltip.top, left: floatingTooltip.left }}
          role="tooltip"
        >
          {floatingTooltip.text}
        </div>
      )}
    </aside>
  );
}
