import { useCallback, useEffect, useRef, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import {
  api,
  AppsUpdateEvent,
  AppStatusDto,
  ArtifactDto,
  SetupStateDto,
  VisionStatusDto,
} from "./api";
import Sidebar, { MainTabKey } from "./components/Sidebar";
import ControlBoard from "./pages/ControlBoard";
import CopilotChat from "./pages/CopilotChat";
import SettingsHub, { SettingsTabKey } from "./pages/SettingsHub";
import { ProviderSettingsSubTab } from "./pages/Settings";
import SetupWizard from "./pages/SetupWizard";
import { confirmAction } from "./utils/dialog";

const ACTIVE_CONV_STORAGE_KEY = "eaa_active_conversation_id";

interface ToastItem {
  id: number;
  kind: "info" | "ok" | "error";
  text: string;
}

export default function App() {
  const [setupState, setSetupState] = useState<SetupStateDto | null>(null);
  const [tab, setTab] = useState<MainTabKey>("chat");
  const [settingsTab, setSettingsTab] = useState<SettingsTabKey>("general");
  const [providerSettingsSubTab, setProviderSettingsSubTab] =
    useState<ProviderSettingsSubTab | undefined>(undefined);
  const [apps, setApps] = useState<AppStatusDto[]>([]);
  const [launchingApp, setLaunchingApp] = useState<string | null>(null);
  const [toasts, setToasts] = useState<ToastItem[]>([]);
  const toastIdRef = useRef(0);
  const toastTimersRef = useRef<Map<number, number>>(new Map());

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

  const dismissToast = useCallback((id: number) => {
    const existingTimer = toastTimersRef.current.get(id);
    if (existingTimer !== undefined) {
      window.clearTimeout(existingTimer);
      toastTimersRef.current.delete(id);
    }
    setToasts((prev) => prev.filter((t) => t.id !== id));
  }, []);

  const scheduleToastDismiss = useCallback(
    (id: number, delayMs: number) => {
      const prevTimer = toastTimersRef.current.get(id);
      if (prevTimer !== undefined) {
        window.clearTimeout(prevTimer);
      }
      const timer = window.setTimeout(() => {
        toastTimersRef.current.delete(id);
        setToasts((prev) => prev.filter((t) => t.id !== id));
      }, delayMs);
      toastTimersRef.current.set(id, timer);
    },
    [],
  );

  const pushToast = useCallback(
    (kind: ToastItem["kind"], text: string, durationMs = 3600): number => {
      const id = ++toastIdRef.current;
      setToasts((prev) => [...prev.slice(-3), { id, kind, text }]);
      if (durationMs > 0) {
        scheduleToastDismiss(id, durationMs);
      }
      return id;
    },
    [scheduleToastDismiss],
  );

  const updateToast = useCallback(
    (id: number, kind: ToastItem["kind"], text: string, durationMs = 3800) => {
      setToasts((prev) =>
        prev.some((t) => t.id === id)
          ? prev.map((t) => (t.id === id ? { ...t, kind, text } : t))
          : [...prev.slice(-3), { id, kind, text }],
      );
      if (durationMs > 0) {
        scheduleToastDismiss(id, durationMs);
      }
    },
    [scheduleToastDismiss],
  );

  useEffect(() => {
    const timers = toastTimersRef.current;
    return () => {
      timers.forEach((timer) => window.clearTimeout(timer));
      timers.clear();
    };
  }, []);

  const refreshApps = useCallback(async () => {
    try {
      const list = await api.listApps();
      setApps(list);
    } catch {
      // ignore non-fatal app list refresh error
    }
  }, []);

  const loadSetup = useCallback(async () => {
    try {
      const state = await api.getSetupState();
      setSetupState(state);
      if (state.completed) {
        void refreshApps();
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
  }, [refreshApps]);

  useEffect(() => {
    void loadSetup();
  }, [loadSetup]);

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
        void refreshApps();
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
  }, [refreshApps]);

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

  const switchTab = async (next: MainTabKey, nextSettingsTab?: SettingsTabKey) => {
    const targetSettingsTab = nextSettingsTab ?? settingsTab;
    const sameMain = next === tab;
    const sameSub = next !== "settings" || targetSettingsTab === settingsTab;
    if (sameMain && sameSub) return;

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
    if (nextSettingsTab) {
      setSettingsTab(nextSettingsTab);
    }
    setTab(next);
  };

  const handleLaunchCraftApp = async (app: AppStatusDto) => {
    if (launchingApp === app.name) return;
    setLaunchingApp(app.name);
    const toastId = pushToast("info", `Đang mở ${app.displayName}...`, 0);
    try {
      const launchedName = await api.launchCraftApp(app.name);
      updateToast(toastId, "ok", `Đã mở ${launchedName || app.displayName}.`, 3500);
    } catch (e) {
      updateToast(toastId, "error", String(e), 5500);
    } finally {
      setLaunchingApp(null);
    }
  };

  const handlePaletteSubmit = async () => {
    const text = paletteQuery.trim();
    if (!text || paletteBusy) return;
    setPaletteBusy(true);
    setPaletteError(null);
    try {
      const resp = await api.sendMessage(text);
      setPaletteQuery("");
      setPaletteOpen(false);
      setChatJobId(resp.jobId);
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
      <Sidebar
        activeTab={tab}
        onSelectTab={(next) => void switchTab(next)}
        apps={apps}
        launchingApp={launchingApp}
        onLaunchApp={(app) => void handleLaunchCraftApp(app)}
        onOpenCraftAppsSettings={() => void switchTab("settings", "apps")}
        onOpenCommandPalette={() => {
          setPaletteError(null);
          setPaletteOpen(true);
        }}
        modelName={setupState.model}
      />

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
              {!(tab === "settings" && settingsTab === "general") && (
                <button
                  className="primary"
                  onClick={() => void switchTab("settings", "general")}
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
              {!(tab === "settings" && settingsTab === "apps") && (
                <button
                  onClick={() => void switchTab("settings", "apps")}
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
            onOpenSkills={() => void switchTab("settings", "skills")}
            onOpenChatJob={(jobId) => {
              setChatJobId(jobId);
              void switchTab("chat");
            }}
            onEditArtifactInChat={handleEditArtifactInChat}
          />
        )}
        <div
          style={{
            display: tab === "chat" ? "flex" : "none",
            flexDirection: "column",
            flex: 1,
            minHeight: 0,
          }}
        >
          <CopilotChat
            activeConversationId={chatJobId}
            onSelectConversation={(id) => setChatJobId(id)}
            onOpenFlow={(flowId) => {
              setFlowIdToOpen(flowId);
              void switchTab("settings", "flows");
            }}
            onOpenSwarm={(swarmId) => {
              setSelectedSwarmId(swarmId);
              setBoardInitialView("swarm");
              void switchTab("board");
            }}
            onOpenWebAccountsSettings={() => {
              setProviderSettingsSubTab("web_accounts");
              void switchTab("settings", "general");
            }}
            focusedArtifactPath={focusedArtifactPath}
            onClearFocusedArtifact={() => setFocusedArtifactPath(null)}
          />
        </div>
        {tab === "settings" && (
          <SettingsHub
            activeTab={settingsTab}
            onTabChange={(next) => setSettingsTab(next)}
            tabDirty={tabDirty}
            onDirtyChange={setTabDirty}
            onSettingsSaved={() => void loadSetup()}
            onAppsChanged={() => void refreshApps()}
            flowIdToOpen={flowIdToOpen}
            onFlowStarted={() => void switchTab("board")}
            initialProviderTab={providerSettingsSubTab}
          />
        )}
      </main>

      {toasts.length > 0 && (
        <div className="toast-stack" role="status" aria-live="polite">
          {toasts.map((toast) => (
            <div
              key={toast.id}
              className={`toast-item toast-${toast.kind}`}
              onClick={() => dismissToast(toast.id)}
              title="Nhấn để đóng"
            >
              {toast.text}
            </div>
          ))}
        </div>
      )}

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
