import { lazy, Suspense, useCallback, useEffect, useRef, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import {
  api,
  AppIndexUpdatedEvent,
  AppsUpdateEvent,
  AppStatusDto,
  ArtifactDto,
  EaaUpdateEvent,
  EaaUpdateSettingsDto,
  SetupStateDto,
  VisionStatusDto,
} from "./api";
import EaaUpdateNotice from "./components/EaaUpdateNotice";
import Sidebar, { MainTabKey } from "./components/Sidebar";
import CopilotChat from "./pages/CopilotChat";
import type { SettingsTabKey } from "./pages/SettingsHub";
import type { ProviderSettingsSubTab } from "./pages/Settings";
import { useDialogA11y } from "./hooks/useDialogA11y";
import { confirmAction } from "./utils/dialog";
import { reportNonFatalError } from "./utils/errorReport";

const ControlBoard = lazy(() => import("./pages/ControlBoard"));
const SettingsHub = lazy(() => import("./pages/SettingsHub"));
const SetupWizard = lazy(() => import("./pages/SetupWizard"));

const ACTIVE_CONV_STORAGE_KEY = "eaa_active_conversation_id";
const LAST_SEEN_VERSION_STORAGE_KEY = "eaa_last_seen_version";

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
    } catch (err) {
      reportNonFatalError("App.readActiveConversation", err);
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
  const [eaaUpdateEvent, setEaaUpdateEvent] = useState<EaaUpdateEvent | null>(null);
  const [eaaUpdateSettings, setEaaUpdateSettings] = useState<EaaUpdateSettingsDto | null>(null);
  const [eaaSessionDismissed, setEaaSessionDismissed] = useState(false);
  const [eaaManualTriggered, setEaaManualTriggered] = useState(false);
  const [eaaBusyAction, setEaaBusyAction] = useState<
    "checking" | "downloading" | "installing" | "dismissing" | null
  >(null);
  const checkedLastSeenVersionRef = useRef<string | null>(null);
  const lastSeenAvailableVersionRef = useRef<string | null>(null);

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

  const checkUpgradedVersionToast = useCallback(
    (currentVersion: string | null | undefined) => {
      const normalized = currentVersion?.trim();
      if (!normalized || checkedLastSeenVersionRef.current === normalized) return;
      checkedLastSeenVersionRef.current = normalized;
      try {
        const prev = localStorage.getItem(LAST_SEEN_VERSION_STORAGE_KEY);
        if (prev && prev !== normalized) {
          pushToast("ok", `Đã cập nhật EAA lên phiên bản v${normalized}!`, 7000);
        }
        localStorage.setItem(LAST_SEEN_VERSION_STORAGE_KEY, normalized);
      } catch (err) {
        reportNonFatalError("App.checkUpgradedVersionToast", err);
      }
    },
    [pushToast],
  );

  const refreshApps = useCallback(async () => {
    try {
      const list = await api.listApps();
      setApps(list);
    } catch (err) {
      reportNonFatalError("App.refreshApps", err);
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
          .catch((err) => {
            reportNonFatalError("App.checkVisionStatus", err);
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
    } catch (err) {
      reportNonFatalError("App.persistActiveConversation", err);
    }
  }, [chatJobId]);

  useEffect(() => {
    let active = true;
    void Promise.allSettled([
      api.eaaGetUpdateStatus(),
      api.eaaGetUpdateSettings(),
    ]).then(([statusRes, settingsRes]) => {
      if (!active) return;
      const status = statusRes.status === "fulfilled" ? statusRes.value : null;
      const settings = settingsRes.status === "fulfilled" ? settingsRes.value : null;
      if (status) {
        setEaaUpdateEvent(status);
        if (status.info?.latestVersion) {
          lastSeenAvailableVersionRef.current = status.info.latestVersion;
        }
      }
      if (settings) {
        setEaaUpdateSettings(settings);
      }
      checkUpgradedVersionToast(settings?.currentVersion ?? status?.info?.currentVersion);
    });

    const unlistenPromise = listen<EaaUpdateEvent>("eaa-update-status", (event) => {
      if (!active) return;
      const payload = event.payload;
      setEaaUpdateEvent(payload);
      if (payload.info?.currentVersion) {
        checkUpgradedVersionToast(payload.info.currentVersion);
      }
      if (payload.phase === "ready_to_install") {
        setEaaSessionDismissed(false);
      } else if (
        payload.phase === "available" &&
        payload.info?.latestVersion &&
        payload.info.latestVersion !== lastSeenAvailableVersionRef.current
      ) {
        lastSeenAvailableVersionRef.current = payload.info.latestVersion;
        setEaaSessionDismissed(false);
      }
    });

    const onManualTrigger = () => {
      setEaaManualTriggered(true);
      setEaaSessionDismissed(false);
    };
    const onSettingsChanged = (evt: Event) => {
      const custom = evt as CustomEvent<EaaUpdateSettingsDto>;
      if (custom.detail) {
        setEaaUpdateSettings(custom.detail);
      }
    };
    window.addEventListener("eaa-update-manual-trigger", onManualTrigger);
    window.addEventListener("eaa-update-settings-changed", onSettingsChanged);

    return () => {
      active = false;
      window.removeEventListener("eaa-update-manual-trigger", onManualTrigger);
      window.removeEventListener("eaa-update-settings-changed", onSettingsChanged);
      void unlistenPromise.then((unlisten) => unlisten());
    };
  }, [checkUpgradedVersionToast]);

  const handleEaaDownload = async () => {
    if (eaaBusyAction) return;
    setEaaBusyAction("downloading");
    setEaaManualTriggered(true);
    setEaaSessionDismissed(false);
    try {
      const updated = await api.eaaDownloadUpdate();
      setEaaUpdateEvent(updated);
    } catch (e) {
      pushToast("error", `Không thể tải bản cập nhật EAA: ${String(e)}`, 5500);
    } finally {
      setEaaBusyAction(null);
    }
  };

  const handleEaaInstall = async () => {
    if (eaaBusyAction) return;
    setEaaBusyAction("installing");
    setEaaManualTriggered(true);
    try {
      await api.eaaInstallUpdate();
    } catch (e) {
      pushToast("error", `Không thể cài đặt bản cập nhật EAA: ${String(e)}`, 6000);
    } finally {
      setEaaBusyAction(null);
    }
  };

  const handleEaaRetry = async () => {
    if (eaaBusyAction) return;
    if (
      eaaUpdateEvent?.info?.updateAvailable &&
      eaaUpdateEvent.info.assetDownloadUrl &&
      eaaUpdateEvent.info.sha256Expected
    ) {
      await handleEaaDownload();
      return;
    }
    setEaaBusyAction("checking");
    setEaaManualTriggered(true);
    setEaaSessionDismissed(false);
    try {
      const updated = await api.eaaCheckForUpdates(true);
      setEaaUpdateEvent(updated);
    } catch (e) {
      pushToast("error", `Kiểm tra cập nhật thất bại: ${String(e)}`, 5500);
    } finally {
      setEaaBusyAction(null);
    }
  };

  const handleEaaSkipVersion = async (version: string) => {
    if (eaaBusyAction) return;
    setEaaBusyAction("dismissing");
    try {
      const updatedSettings = await api.eaaDismissUpdateVersion(version);
      setEaaUpdateSettings(updatedSettings);
      setEaaSessionDismissed(true);
      pushToast("info", `Đã bỏ qua thông báo phiên bản v${version}.`, 3500);
    } catch (e) {
      pushToast("error", String(e), 5000);
    } finally {
      setEaaBusyAction(null);
    }
  };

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
    const unlistenIndexPromise = listen<AppIndexUpdatedEvent>(
      "app-index-updated",
      () => {
        if (!active) return;
        void refreshApps();
      },
    );
    return () => {
      active = false;
      void unlistenPromise.then((unlisten) => unlisten());
      void unlistenIndexPromise.then((unlisten) => unlisten());
    };
  }, [refreshApps]);

  const closePalette = useCallback(() => {
    if (!paletteBusy) setPaletteOpen(false);
  }, [paletteBusy]);
  const paletteDialogRef = useDialogA11y<HTMLDivElement>({
    open: paletteOpen,
    onClose: closePalette,
    canClose: !paletteBusy,
  });

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if ((e.ctrlKey && e.code === "Space") || ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "k")) {
        e.preventDefault();
        setPaletteError(null);
        setPaletteOpen((v) => !v);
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
    return (
      <Suspense fallback={<div role="status" style={{ padding: 24 }}>Đang tải trình thiết lập...</div>}>
        <SetupWizard onComplete={loadSetup} />
      </Suspense>
    );
  }

  const appVersion =
    eaaUpdateSettings?.currentVersion ||
    eaaUpdateEvent?.info?.currentVersion ||
    "0.4.0";
  const updateAvailable =
    Boolean(eaaUpdateEvent?.info?.updateAvailable) ||
    eaaUpdateEvent?.phase === "available" ||
    eaaUpdateEvent?.phase === "downloading" ||
    eaaUpdateEvent?.phase === "ready_to_install" ||
    eaaUpdateEvent?.phase === "installing";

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
        appVersion={appVersion}
        updateAvailable={updateAvailable}
      />

      <main className={`main-area${tab === "chat" ? " is-chat" : ""}`}>
        <EaaUpdateNotice
          event={eaaUpdateEvent}
          dismissedVersion={eaaUpdateSettings?.dismissedVersion ?? null}
          sessionDismissed={eaaSessionDismissed}
          manualTriggered={eaaManualTriggered}
          busyAction={eaaBusyAction}
          onDownload={() => void handleEaaDownload()}
          onInstall={() => void handleEaaInstall()}
          onRetry={() => void handleEaaRetry()}
          onDismissForSession={() => setEaaSessionDismissed(true)}
          onSkipVersion={(version) => void handleEaaSkipVersion(version)}
        />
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
          <Suspense fallback={<div role="status" style={{ padding: 24 }}>Đang tải Control Board...</div>}>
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
          </Suspense>
        )}
        <div
          style={{
            display: tab === "chat" ? "flex" : "none",
            flexDirection: "column",
            flex: 1,
            minWidth: 0,
            minHeight: 0,
            overflow: "hidden",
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
          <Suspense fallback={<div role="status" style={{ padding: 24 }}>Đang tải Cài đặt...</div>}>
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
          </Suspense>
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
        <div
          className="palette-backdrop"
          role="dialog"
          aria-modal="true"
          aria-labelledby="command-palette-title"
          onClick={closePalette}
        >
          <div
            ref={paletteDialogRef}
            className="palette-box"
            onClick={(e) => e.stopPropagation()}
          >
            <div className="palette-header">
              <div className="palette-title">
                <span id="command-palette-title">Command Palette</span>
                <kbd className="palette-kbd">Ctrl+K</kbd>
              </div>
              <button
                type="button"
                className="palette-close-btn"
                disabled={paletteBusy}
                onClick={closePalette}
                aria-label="Đóng Command Palette"
                title="Đóng (Esc)"
              >
                ×
              </button>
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
                aria-label="Lệnh cho Copilot Chat"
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
            <div className="palette-footer">
              <span>
                <kbd className="palette-kbd">Enter</kbd> để chạy
              </span>
              <span>
                <kbd className="palette-kbd">Esc</kbd> để đóng
              </span>
            </div>
          </div>
        </div>
      )}
    </div>
  );
}
