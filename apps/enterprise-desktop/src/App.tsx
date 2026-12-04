import { useEffect, useState } from "react";
import { api, SetupStateDto } from "./api";
import AppManager from "./pages/AppManager";
import BusinessMcps from "./pages/BusinessMcps";
import ControlBoard from "./pages/ControlBoard";
import CopilotChat from "./pages/CopilotChat";
import FlowDesigner from "./pages/FlowDesigner";
import KnowledgePage from "./pages/KnowledgePage";
import Settings from "./pages/Settings";
import SetupWizard from "./pages/SetupWizard";

type TabKey = "board" | "flows" | "chat" | "knowledge" | "business_mcps" | "apps" | "settings";

export default function App() {
  const [setupState, setSetupState] = useState<SetupStateDto | null>(null);
  const [tab, setTab] = useState<TabKey>("board");
  const [paletteOpen, setPaletteOpen] = useState(false);
  const [paletteQuery, setPaletteQuery] = useState("");
  const [chatJobId, setChatJobId] = useState<string | null>(null);
  const [flowIdToOpen, setFlowIdToOpen] = useState<string | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);

  const loadSetup = async () => {
    try {
      setSetupState(await api.getSetupState());
    } catch (e) {
      setLoadError(String(e));
    }
  };

  useEffect(() => {
    loadSetup();
  }, []);

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.ctrlKey && e.code === "Space") {
        e.preventDefault();
        setPaletteOpen((v) => !v);
      } else if (e.key === "Escape") {
        setPaletteOpen(false);
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, []);

  const handlePaletteSubmit = async () => {
    const text = paletteQuery.trim();
    if (!text) return;
    const jid = await api.chatSend(text);
    setPaletteQuery("");
    setPaletteOpen(false);
    setChatJobId(jid);
    setTab("chat");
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
          <small>v0.3.0 • User-Space</small>
        </div>

        <button
          className={`nav-item ${tab === "board" ? "active" : ""}`}
          onClick={() => setTab("board")}
        >
          Control Board
        </button>
        <button
          className={`nav-item ${tab === "flows" ? "active" : ""}`}
          onClick={() => setTab("flows")}
        >
          Flow Designer
        </button>
        <button
          className={`nav-item ${tab === "chat" ? "active" : ""}`}
          onClick={() => setTab("chat")}
        >
          Copilot Chat
        </button>
        <button
          className={`nav-item ${tab === "knowledge" ? "active" : ""}`}
          onClick={() => setTab("knowledge")}
        >
          Source of Knowledge
        </button>
        <button
          className={`nav-item ${tab === "business_mcps" ? "active" : ""}`}
          onClick={() => setTab("business_mcps")}
        >
          Business MCPs
        </button>
        <button
          className={`nav-item ${tab === "apps" ? "active" : ""}`}
          onClick={() => setTab("apps")}
        >
          Craft Apps
        </button>
        <button
          className={`nav-item ${tab === "settings" ? "active" : ""}`}
          onClick={() => setTab("settings")}
        >
          Cài đặt
        </button>

        <div className="sidebar-footer">
          <div>Command Palette: Ctrl+Space</div>
          <div>LLM: {setupState.model}</div>
        </div>
      </aside>

      <main className="main-area">
        {tab === "board" && <ControlBoard />}
        {tab === "flows" && (
          <FlowDesigner
            initialFlowId={flowIdToOpen}
            onFlowStarted={() => setTab("board")}
          />
        )}
        {tab === "chat" && (
          <CopilotChat
            initialJobId={chatJobId}
            onOpenFlow={(flowId) => {
              setFlowIdToOpen(flowId);
              setTab("flows");
            }}
          />
        )}
        {tab === "knowledge" && <KnowledgePage />}
        {tab === "business_mcps" && <BusinessMcps />}
        {tab === "apps" && <AppManager />}
        {tab === "settings" && <Settings />}
      </main>

      {paletteOpen && (
        <div className="palette-backdrop" onClick={() => setPaletteOpen(false)}>
          <div className="palette-box" onClick={(e) => e.stopPropagation()}>
            <div style={{ fontWeight: 700, marginBottom: 8 }}>
              Command Palette (Ctrl+Space)
            </div>
            <div style={{ display: "flex", gap: 8 }}>
              <input
                type="text"
                autoFocus
                placeholder="Nhập lệnh cho Copilot Chat rồi nhấn Enter..."
                value={paletteQuery}
                onChange={(e) => setPaletteQuery(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === "Enter") handlePaletteSubmit();
                }}
              />
              <button className="primary" onClick={handlePaletteSubmit}>
                Chạy
              </button>
            </div>
          </div>
        </div>
      )}
    </div>
  );
}
