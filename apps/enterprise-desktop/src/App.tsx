import { useEffect, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { api, AppsUpdateEvent, ArtifactDto, SetupStateDto, VisionStatusDto } from "./api";
import { confirmAction } from "./utils/dialog";
import AgentRulesPage from "./pages/AgentRulesPage";
import AppManager from "./pages/AppManager";
import BusinessMcps from "./pages/BusinessMcps";
import ControlBoard from "./pages/ControlBoard";
import CopilotChat from "./pages/CopilotChat";
import FlowDesigner from "./pages/FlowDesigner";
import KnowledgePage from "./pages/KnowledgePage";
import Settings from "./pages/Settings";
import SetupWizard from "./pages/SetupWizard";
import SkillsPage from "./pages/SkillsPage";

type TabKey =
  | "board"
  | "flows"
  | "chat"
  | "knowledge"
  | "rules"
  | "skills"
  | "business_mcps"
  | "apps"
  | "settings";

const ACTIVE_CONV_STORAGE_KEY = "eaa_active_conversation_id";

export default function App() {
  const [setupState, setSetupState] = useState<SetupStateDto | null>(null);
  const [tab, setTab] = useState<TabKey>("board");
  const [paletteOpen, setPaletteOpen] = useState(false);
  const [paletteQuery, setPaletteQuery] = useState("");
  const [chatJobId, setChatJobId] = useState<string | null>(() => {
    try {
      return localStorage.getItem(ACTIVE_CONV_STORAGE_KEY);
    } catch {
      return null;
    }
  });
  const [flowIdToOpen, setFlowIdToOpen] = useState<string | null>(null);
  const [boardInitialView, setBoardInitialView] = useState<"kanban" | "swarm">("kanban");
  const [selectedSwarmId, setSelectedSwarmId] = useState<string | null>(null);
  const [focusedArtifactPath, setFocusedArtifactPath] = useState<string | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [globalError, setGlobalError] = useState<string | null>(null);
  const [paletteBusy, setPaletteBusy] = useState(false);
  const [paletteError, setPaletteError] = useState<string | null>(null);
  const [tabDirty, setTabDirty] = useState(false);
  const [appsUpdateBanner, setAppsUpdateBanner] = useState<{
    kind: "info" | "warn" | "error";
    text: string;
  } | null>(null);
  const [visionStatus, setVisionStatus] = useState<VisionStatusDto | null>(null);
  const [visionBannerDismissed, setVisionBannerDismissed] = useState(false);

  const loadSetup = async () => {
    try {
      const state = await api.getSetupState();
      setSetupState(state);
      if (state.completed) {
        api
          .checkVisionStatus()
          .then((vs) => {
            setVisionStatus(vs);
            setVisionBannerDismissed(false);
          })
          .catch(() => {
            // ignore non-fatal capability probe errors
          });
      }
    } catch (e) {
      setLoadError(String(e));
    }
  };

  useEffect(() => {
    loadSetup();
  }, []);

  useEffect(() => {
    try {
      if (chatJobId) {
        localStorage.setItem(ACTIVE_CONV_STORAGE_KEY, chatJobId);
      } else {
        localStorage.removeItem(ACTIVE_CONV_STORAGE_KEY);
      }
    } catch {
      // ignore storage errors
    }
  }, [chatJobId]);

  useEffect(() => {
    let active = true;
    const unlistenPromise = listen<AppsUpdateEvent>("apps-update-status", (event) => {
      if (!active) return;
      const payload = event.payload;
      if (payload.phase === "checking") {
        setAppsUpdateBanner({
          kind: "info",
          text: "Đang kiểm tra cập nhật Craft Apps...",
        });
      } else if (payload.phase === "completed" && payload.summary) {
        const s = payload.summary;
        if (s.updated.length > 0) {
          const names = s.updated.map((u) => `${u.displayName} v${u.toVersion}`).join(", ");
          setAppsUpdateBanner({
            kind: "info",
            text: `Đã tự động cập nhật ${s.updated.length} Craft App (${names}).`,
          });
        } else if (s.available.length > 0) {
          const names = s.available.map((u) => `${u.displayName} v${u.toVersion}`).join(", ");
          setAppsUpdateBanner({
            kind: "warn",
            text: `Có ${s.available.length} bản cập nhật Craft Apps mới (${names}).`,
          });
        } else if (s.failed.length > 0) {
          setAppsUpdateBanner({
            kind: "warn",
            text: `Kiểm tra cập nhật Craft Apps hoàn tất với ${s.failed.length} lỗi.`,
          });
        } else {
          setAppsUpdateBanner(null);
        }
      } else if (payload.phase === "error") {
        setAppsUpdateBanner({
          kind: "error",
          text: `Không thể kiểm tra cập nhật Craft Apps: ${payload.error ?? "lỗi không xác định"}`,
        });
      }
    });
    return () => {
      active = false;
      void unlistenPromise.then((unlisten) => unlisten());
    };
  }, []);

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if ((e.ctrlKey && e.code === "Space") || ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "k")) {
        e.preventDefault();
        setPaletteError(null);
        setPaletteOpen((v) => !v);
      } else if (e.key === "Escape") {
        setPaletteOpen(false);
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, []);

  const switchTab = async (next: TabKey) => {
    if (next === tab) return;
    if (
      tabDirty &&
      !(await confirmAction(
        "Bạn có thay đổi chưa lưu ở mục hiện tại. Rời khỏi mà không lưu?",
      ))
    ) {
      return;
    }
    setTabDirty(false);
    setGlobalError(null);
    setTab(next);
  };

  const handlePaletteSubmit = async () => {
    const text = paletteQuery.trim();
    if (!text || paletteBusy) return;
    setPaletteBusy(true);
    setPaletteError(null);
    try {
      const jid = await api.chatSend(text);
      setPaletteQuery("");
      setPaletteOpen(false);
      setChatJobId(jid);
      await switchTab("chat");
    } catch (e) {
      setPaletteError(String(e));
    } finally {
      setPaletteBusy(false);
    }
  };

  const handleEditArtifactInChat = async (
    jobId: string,
    artifact: ArtifactDto,
    instruction: string,
  ) => {
    setGlobalError(null);
    try {
      const resultJobId = await api.editArtifactWithEaa(
        artifact.filePath,
        instruction,
        jobId,
      );
      setChatJobId(resultJobId);
      setFocusedArtifactPath(artifact.filePath);
      await switchTab("chat");
    } catch (e) {
      setGlobalError(String(e));
      throw e;
    }
  };

  if (loadError) {
    return (
      <div style={{ padding: 24 }}>
        <div className="alert-box">Không thể khởi tạo ứng dụng: {loadError}</div>
      </div>
    );
  }

  if (!setupState) {
    return <div style={{ padding: 24 }}>Đang tải Enterprise AI Agent...</div>;
  }

  if (!setupState.completed) {
    return <SetupWizard onComplete={loadSetup} />;
  }

  return (
    <div className="app-shell">
      <aside className="sidebar">
        <div className="brand">
          Enterprise AI Agent
          <small>v0.4.0 • User-Space</small>
        </div>

        <button
          className={`nav-item ${tab === "board" ? "active" : ""}`}
          onClick={() => void switchTab("board")}
        >
          Control Board
        </button>
        <button
          className={`nav-item ${tab === "flows" ? "active" : ""}`}
          onClick={() => void switchTab("flows")}
        >
          Flow Designer
        </button>
        <button
          className={`nav-item ${tab === "chat" ? "active" : ""}`}
          onClick={() => void switchTab("chat")}
        >
          Copilot Chat
        </button>
        <button
          className={`nav-item ${tab === "knowledge" ? "active" : ""}`}
          onClick={() => void switchTab("knowledge")}
        >
          Source of Knowledge
        </button>
        <button
          className={`nav-item ${tab === "rules" ? "active" : ""}`}
          onClick={() => void switchTab("rules")}
        >
          Quy tắc Agent
        </button>
        <button
          className={`nav-item ${tab === "skills" ? "active" : ""}`}
          onClick={() => void switchTab("skills")}
        >
          Kỹ năng (Skills)
        </button>
        <button
          className={`nav-item ${tab === "business_mcps" ? "active" : ""}`}
          onClick={() => void switchTab("business_mcps")}
        >
          Business MCPs
        </button>
        <button
          className={`nav-item ${tab === "apps" ? "active" : ""}`}
          onClick={() => void switchTab("apps")}
        >
          Craft Apps
        </button>
        <button
          className={`nav-item ${tab === "settings" ? "active" : ""}`}
          onClick={() => void switchTab("settings")}
        >
          Cài đặt
        </button>

        <div className="sidebar-footer">
          <button
            type="button"
            style={{
              width: "100%",
              marginBottom: 8,
              padding: "6px 8px",
              fontSize: 12,
              background: "rgba(255,255,255,0.08)",
              color: "#e2e8f0",
              borderColor: "rgba(255,255,255,0.16)",
            }}
            onClick={() => {
              setPaletteError(null);
              setPaletteOpen(true);
            }}
          >
            ⚡ Lệnh nhanh (Ctrl+K)
          </button>
          <div>LLM: {setupState.model}</div>
        </div>
      </aside>

      <main className="main-area">
        {visionStatus && !visionStatus.effectiveVisionReady && !visionBannerDismissed && (
          <div
            className="warn-box"
            style={{
              marginBottom: 12,
              display: "flex",
              justifyContent: "space-between",
              alignItems: "center",
              gap: 12,
            }}
          >
            <div style={{ fontSize: 13, lineHeight: 1.45 }}>
              <strong>⚠️ {visionStatus.warningVi}</strong>
              {visionStatus.guidanceVi && (
                <div style={{ marginTop: 2 }}>{visionStatus.guidanceVi}</div>
              )}
            </div>
            <div style={{ display: "flex", gap: 6, flexShrink: 0 }}>
              {tab !== "settings" && (
                <button
                  className="primary"
                  onClick={() => void switchTab("settings")}
                  style={{ padding: "4px 10px", fontSize: 12 }}
                >
                  Cấu hình Vision Model
                </button>
              )}
              <button
                onClick={() => setVisionBannerDismissed(true)}
                style={{ padding: "4px 8px", fontSize: 12 }}
              >
                Đóng
              </button>
            </div>
          </div>
        )}
        {appsUpdateBanner && (
          <div
            className={appsUpdateBanner.kind === "error" ? "alert-box" : "warn-box"}
            style={{
              marginBottom: 12,
              display: "flex",
              justifyContent: "space-between",
              alignItems: "center",
              gap: 8,
            }}
          >
            <span>{appsUpdateBanner.text}</span>
            <div style={{ display: "flex", gap: 6, flexShrink: 0 }}>
              {tab !== "apps" && (
                <button
                  onClick={() => void switchTab("apps")}
                  style={{ padding: "2px 8px", fontSize: 12 }}
                >
                  Mở Craft Apps
                </button>
              )}
              <button
                onClick={() => setAppsUpdateBanner(null)}
                style={{ padding: "2px 8px", fontSize: 12 }}
              >
                Đóng
              </button>
            </div>
          </div>
        )}
        {globalError && (
          <div
            className="alert-box"
            style={{
              marginBottom: 12,
              display: "flex",
              justifyContent: "space-between",
              alignItems: "center",
              gap: 8,
            }}
          >
            <span>{globalError}</span>
            <button onClick={() => setGlobalError(null)} style={{ padding: "2px 8px", fontSize: 12 }}>
              Đóng
            </button>
          </div>
        )}
        {tab === "board" && (
          <ControlBoard
            initialViewMode={boardInitialView}
            initialSwarmId={selectedSwarmId}
            onViewModeChange={(mode) => setBoardInitialView(mode)}
            onOpenSkills={() => void switchTab("skills")}
            onOpenChatJob={(jobId) => {
              setChatJobId(jobId);
              void switchTab("chat");
            }}
            onEditArtifactInChat={handleEditArtifactInChat}
          />
        )}
        {tab === "flows" && (
          <FlowDesigner
            initialFlowId={flowIdToOpen}
            onFlowStarted={() => void switchTab("board")}
            onDirtyChange={setTabDirty}
          />
        )}
        <div style={{ display: tab === "chat" ? "block" : "none", height: "100%" }}>
          <CopilotChat
            activeConversationId={chatJobId}
            onSelectConversation={(id) => setChatJobId(id)}
            onOpenFlow={(flowId) => {
              setFlowIdToOpen(flowId);
              void switchTab("flows");
            }}
            onOpenSwarm={(swarmId) => {
              setSelectedSwarmId(swarmId);
              setBoardInitialView("swarm");
              void switchTab("board");
            }}
            focusedArtifactPath={focusedArtifactPath}
            onClearFocusedArtifact={() => setFocusedArtifactPath(null)}
          />
        </div>
        {tab === "knowledge" && <KnowledgePage />}
        {tab === "rules" && <AgentRulesPage onDirtyChange={setTabDirty} />}
        {tab === "skills" && <SkillsPage onDirtyChange={setTabDirty} />}
        {tab === "business_mcps" && <BusinessMcps />}
        {tab === "apps" && <AppManager />}
        {tab === "settings" && <Settings onSaved={loadSetup} onDirtyChange={setTabDirty} />}
      </main>

      {paletteOpen && (
        <div className="palette-backdrop" onClick={() => !paletteBusy && setPaletteOpen(false)}>
          <div className="palette-box" onClick={(e) => e.stopPropagation()}>
            <div style={{ fontWeight: 700, marginBottom: 8 }}>
              Command Palette (Ctrl+K / Ctrl+Space)
            </div>
            {paletteError && (
              <div className="alert-box" style={{ marginBottom: 8, fontSize: 12 }}>
                {paletteError}
              </div>
            )}
            <div style={{ display: "flex", gap: 8 }}>
              <input
                type="text"
                autoFocus
                disabled={paletteBusy}
                placeholder="Nhập lệnh cho Copilot Chat rồi nhấn Enter..."
                value={paletteQuery}
                onChange={(e) => setPaletteQuery(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === "Enter") void handlePaletteSubmit();
                }}
              />
              <button
                className="primary"
                disabled={paletteBusy || !paletteQuery.trim()}
                onClick={() => void handlePaletteSubmit()}
              >
                {paletteBusy ? "Đang gửi..." : "Chạy"}
              </button>
            </div>
          </div>
        </div>
      )}
    </div>
  );
}
