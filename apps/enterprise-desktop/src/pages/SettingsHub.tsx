import { lazy, Suspense, type ComponentType } from "react";
import { confirmAction } from "../utils/dialog";
import {
  IconBook,
  IconGlobe,
  IconGrid,
  IconPlug,
  IconShield,
  IconSliders,
  IconSparkles,
  IconWorkflow,
  type IconProps,
} from "../components/Icons";
import type { ProviderSettingsSubTab } from "./Settings";

const AgentRulesPage = lazy(() => import("./AgentRulesPage"));
const AppManager = lazy(() => import("./AppManager"));
const BusinessMcps = lazy(() => import("./BusinessMcps"));
const FlowDesigner = lazy(() => import("./FlowDesigner"));
const KnowledgePage = lazy(() => import("./KnowledgePage"));
const ResearchSettingsPage = lazy(() => import("./ResearchSettingsPage"));
const Settings = lazy(() => import("./Settings"));
const SkillsPage = lazy(() => import("./SkillsPage"));

export type SettingsTabKey =
  | "general"
  | "flows"
  | "knowledge"
  | "research"
  | "rules"
  | "skills"
  | "business_mcps"
  | "apps";

interface SettingsTabDef {
  key: SettingsTabKey;
  label: string;
  Icon: ComponentType<IconProps>;
}

const SETTINGS_TABS: SettingsTabDef[] = [
  { key: "general", label: "Chung & LLM", Icon: IconSliders },
  { key: "flows", label: "Flow Designer", Icon: IconWorkflow },
  { key: "knowledge", label: "Source of Knowledge", Icon: IconBook },
  { key: "research", label: "Tìm kiếm Web", Icon: IconGlobe },
  { key: "rules", label: "Quy tắc Agent", Icon: IconShield },
  { key: "skills", label: "Kỹ năng (Skills)", Icon: IconSparkles },
  { key: "business_mcps", label: "Business MCPs", Icon: IconPlug },
  { key: "apps", label: "Ứng dụng EAA", Icon: IconGrid },
];

export interface SettingsHubProps {
  activeTab: SettingsTabKey;
  onTabChange: (tab: SettingsTabKey) => void;
  tabDirty: boolean;
  onDirtyChange: (dirty: boolean) => void;
  onSettingsSaved: () => void;
  onAppsChanged: () => void;
  flowIdToOpen?: string | null;
  onFlowStarted: () => void;
  initialProviderTab?: ProviderSettingsSubTab;
}

export default function SettingsHub({
  activeTab,
  onTabChange,
  tabDirty,
  onDirtyChange,
  onSettingsSaved,
  onAppsChanged,
  flowIdToOpen,
  onFlowStarted,
  initialProviderTab,
}: SettingsHubProps) {
  const handleSelectTab = async (next: SettingsTabKey) => {
    if (next === activeTab) return;
    if (
      tabDirty &&
      !(await confirmAction(
        "Bạn có thay đổi chưa lưu ở mục hiện tại. Rời khỏi mà không lưu?",
      ))
    ) {
      return;
    }
    onDirtyChange(false);
    onTabChange(next);
  };

  return (
    <div className="settings-hub">
      <div className="settings-hub-header">
        <div>
          <h1>Cài đặt & Quản trị Hệ thống</h1>
          <p>Cấu hình mô hình LLM, quy trình tự động, tri thức, kỹ năng, MCP và Ứng dụng EAA.</p>
        </div>

        <nav className="settings-tabs" role="tablist" aria-label="Nhóm cài đặt">
          {SETTINGS_TABS.map(({ key, label, Icon }) => {
            const isActive = activeTab === key;
            return (
              <button
                key={key}
                type="button"
                role="tab"
                aria-selected={isActive}
                className={`settings-tab${isActive ? " active" : ""}`}
                onClick={() => void handleSelectTab(key)}
              >
                <span className="settings-tab-icon">
                  <Icon size={14} />
                </span>
                <span>{label}</span>
              </button>
            );
          })}
        </nav>
      </div>

      <div className="settings-hub-body">
        <Suspense
          fallback={
            <div role="status" style={{ padding: 24, color: "var(--muted)" }}>
              Đang tải mục cài đặt...
            </div>
          }
        >
          {activeTab === "general" && (
            <Settings
              embedded
              onSaved={onSettingsSaved}
              onDirtyChange={onDirtyChange}
              initialProviderTab={initialProviderTab}
            />
          )}
          {activeTab === "flows" && (
            <div className="embedded-page">
              <FlowDesigner
                initialFlowId={flowIdToOpen}
                onFlowStarted={onFlowStarted}
                onDirtyChange={onDirtyChange}
              />
            </div>
          )}
          {activeTab === "knowledge" && (
            <div className="embedded-page">
              <KnowledgePage />
            </div>
          )}
          {activeTab === "research" && (
            <div className="embedded-page">
              <ResearchSettingsPage onDirtyChange={onDirtyChange} />
            </div>
          )}
          {activeTab === "rules" && (
            <div className="embedded-page">
              <AgentRulesPage onDirtyChange={onDirtyChange} />
            </div>
          )}
          {activeTab === "skills" && (
            <div className="embedded-page">
              <SkillsPage onDirtyChange={onDirtyChange} />
            </div>
          )}
          {activeTab === "business_mcps" && (
            <div className="embedded-page">
              <BusinessMcps />
            </div>
          )}
          {activeTab === "apps" && (
            <AppManager embedded onAppsChanged={onAppsChanged} />
          )}
        </Suspense>
      </div>
    </div>
  );
}
