import { useEffect, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { open } from "@tauri-apps/plugin-dialog";
import {
  api,
  EaaUpdateEvent,
  EaaUpdateSettingsDto,
  formatCostUsd,
  formatTokens,
  HitlLevel,
  LlmGatewayStatusDto,
  LlmModelProfile,
  ProviderMode,
  RoleId,
  RolePack,
  VisionStatusDto,
  WebAccountInfo,
} from "../api";
import {
  extractChangelogItems,
  formatUpdateBytes,
  openExternalReleaseUrl,
} from "../components/EaaUpdateNotice";
import { IconExternalLink, IconRefresh } from "../components/Icons";
import LocalReadinessCard from "../components/LocalReadinessCard";
import { reportNonFatalError } from "../utils/errorReport";
import WebAccountsPanel, {
  DEFAULT_WEB_ACCOUNTS,
  getWebProviderByAlias,
  isWebRouteOrModel,
  mergeWebAccounts,
  WEB_PROVIDER_LIST,
} from "../components/WebAccountsPanel";

export type ProviderSettingsSubTab = "api" | "local" | "web_accounts";

interface SettingsProps {
  onSaved?: () => void;
  onDirtyChange?: (dirty: boolean) => void;
  embedded?: boolean;
  initialProviderTab?: ProviderSettingsSubTab;
}

const KNOWN_SETTINGS_PROVIDERS = new Set([
  "ollama_cloud",
  "ollama_local",
  "scripted",
  "openai",
  "anthropic",
  "gemini",
  "local_bridge",
  "gateway",
  "chatgpt_web",
  "claude_web",
  "gemini_web",
]);

function isLocalProviderMode(mode: ProviderMode): boolean {
  return mode === "ollama_local" || mode === "local_bridge";
}

function getProviderDisplayName(mode: ProviderMode): string {
  switch (mode) {
    case "ollama_cloud":
      return "Ollama Cloud";
    case "ollama_local":
      return "Local Ollama";
    case "openai":
      return "OpenAI / Compatible";
    case "anthropic":
      return "Anthropic (Claude)";
    case "gemini":
      return "Google Gemini";
    case "local_bridge":
      return "Local Bridge";
    case "gateway":
      return "LLM Gateway";
    case "scripted":
      return "Scripted (Offline Test)";
    case "chatgpt_web":
      return "ChatGPT Web";
    case "claude_web":
      return "Claude Web";
    case "gemini_web":
      return "Gemini Web";
    default:
      return mode;
  }
}

const MAX_LLM_MODELS = 3;

const MODEL_PRESET_CHIPS = [
  "gpt-oss:120b",
  "gemma4:31b",
  "deepseek-v4.1-flash",
  "kimi-k3",
  "glm-5.4",
  "mistral-large-4",
  "web/chatgpt-default",
  "web/claude-default",
  "web/gemini-default",
];

const FALLBACK_ROUTE_PRESETS: { id: string; label: string; group: "web" | "cloud" | "local" }[] = [
  { id: "web/chatgpt-default", label: "ChatGPT Web (web/chatgpt-default)", group: "web" },
  { id: "web/claude-default", label: "Claude Web (web/claude-default)", group: "web" },
  { id: "web/gemini-default", label: "Gemini Web (web/gemini-default)", group: "web" },
  { id: "ollama_cloud", label: "Ollama Cloud", group: "cloud" },
  { id: "openai", label: "OpenAI API", group: "cloud" },
  { id: "anthropic", label: "Anthropic API", group: "cloud" },
  { id: "gemini", label: "Google Gemini API", group: "cloud" },
  { id: "ollama_local", label: "Local Ollama", group: "local" },
];

const MODEL_ROLE_OPTIONS: { value: string; label: string }[] = [
  { value: "reasoning", label: "reasoning — Suy luận sâu & Lập kế hoạch" },
  { value: "vision", label: "vision — Đọc ảnh, PDF & Visual Verifier" },
  { value: "fast", label: "fast — Tốc độ cao, phân loại & tóm tắt" },
  { value: "coding", label: "coding — Lập trình & Kỹ thuật" },
  { value: "general", label: "general — Đa năng / Tổng quát" },
];

function isLikelyVisionModel(modelName: string): boolean {
  const lower = modelName.trim().toLowerCase();
  if (!lower) return false;
  return (
    lower.includes("gemma4") ||
    lower.includes("kimi") ||
    lower.includes("glm") ||
    lower.includes("mistral") ||
    lower.includes("vision") ||
    lower.includes("-vl") ||
    lower.includes("vl:") ||
    lower.includes("llava") ||
    lower.includes("pixtral") ||
    lower.includes("minicpm-v")
  );
}

function defaultSlotTemplate(index: number, existing: LlmModelProfile[]): LlmModelProfile {
  const hasVision = existing.some((m) => m.supportsVision || m.role === "vision");
  if (index === 1 && !hasVision) {
    return {
      id: "model-2",
      label: "Vision / Đọc ảnh",
      model: "gemma4:31b",
      provider: null,
      baseUrl: null,
      role: "vision",
      strengths: "Đọc ảnh chụp màn hình, bản vẽ PDF/CAD & kiểm tra trực quan",
      supportsVision: true,
    };
  }
  return {
    id: `model-${index + 1}`,
    label: index === 1 ? "Model phụ 2" : "Tốc độ cao",
    model: "deepseek-v4.1-flash",
    provider: null,
    baseUrl: null,
    role: "fast",
    strengths: "Xử lý nhanh, phân loại, tóm tắt & định dạng tài liệu",
    supportsVision: false,
  };
}

function normalizeInitialModels(
  rawModels: LlmModelProfile[] | undefined,
  fallbackModel: string,
): LlmModelProfile[] {
  if (rawModels && rawModels.length > 0) {
    return rawModels.slice(0, MAX_LLM_MODELS).map((m, idx) => ({
      id: m.id?.trim() || `model-${idx + 1}`,
      label: m.label?.trim() || (idx === 0 ? "Model chính" : `Model ${idx + 1}`),
      model: m.model ?? "",
      provider: m.provider ?? null,
      baseUrl: m.baseUrl ?? null,
      role: m.role?.trim() || "general",
      strengths: m.strengths ?? "",
      supportsVision: Boolean(m.supportsVision),
    }));
  }
  const primary = fallbackModel.trim() || "gpt-oss:120b";
  return [
    {
      id: "model-1",
      label: "Model chính",
      model: primary,
      provider: null,
      baseUrl: null,
      role: "reasoning",
      strengths: "Suy luận sâu, lập kế hoạch & điều phối tổng hợp",
      supportsVision: isLikelyVisionModel(primary),
    },
  ];
}

function findSyncedVisionModel(profiles: LlmModelProfile[]): string {
  const found = profiles.find(
    (m) => (m.supportsVision || m.role === "vision") && m.model.trim().length > 0,
  );
  return found ? found.model.trim() : "";
}

export default function Settings({
  onSaved,
  onDirtyChange,
  embedded = false,
  initialProviderTab,
}: SettingsProps) {
  const [providerSubTab, setProviderSubTab] = useState<ProviderSettingsSubTab>(
    initialProviderTab ?? "api",
  );
  const [webAccounts, setWebAccounts] = useState<WebAccountInfo[]>(DEFAULT_WEB_ACCOUNTS);
  const [fallbackRoutes, setFallbackRoutes] = useState<string[]>([]);
  const [customFallbackInput, setCustomFallbackInput] = useState("");
  const [provider, setProvider] = useState<ProviderMode>("ollama_cloud");
  const [baseUrl, setBaseUrl] = useState("https://ollama.com");
  const [model, setModel] = useState("gpt-oss:120b");
  const [visionModel, setVisionModel] = useState("");
  const [models, setModels] = useState<LlmModelProfile[]>(() =>
    normalizeInitialModels(undefined, "gpt-oss:120b"),
  );
  const [visionStatus, setVisionStatus] = useState<VisionStatusDto | null>(null);
  const [gatewayStatus, setGatewayStatus] = useState<LlmGatewayStatusDto | null>(null);
  const [pollSecs, setPollSecs] = useState(60);
  const [apiKey, setApiKey] = useState("");
  const [hasApiKey, setHasApiKey] = useState(false);
  const [roles, setRoles] = useState<RolePack[]>([]);
  const [selectedRoles, setSelectedRoles] = useState<RoleId[]>([]);
  const [allowExternalRead, setAllowExternalRead] = useState(false);
  const [allowedReadDirs, setAllowedReadDirs] = useState<string[]>([]);
  const [workspacesDir, setWorkspacesDir] = useState("");
  const [manifestUrl, setManifestUrl] = useState("");
  const [autoUpdateOnStartup, setAutoUpdateOnStartup] = useState(true);
  const [eaaUpdateEnabled, setEaaUpdateEnabled] = useState(true);
  const [eaaAutoDownload, setEaaAutoDownload] = useState(false);
  const [eaaCheckIntervalMins, setEaaCheckIntervalMins] = useState(360);
  const [eaaGithubRepo, setEaaGithubRepo] = useState("");
  const [eaaCurrentVersion, setEaaCurrentVersion] = useState("0.4.0");
  const [eaaUpdateLoaded, setEaaUpdateLoaded] = useState(false);
  const [eaaUpdateDirty, setEaaUpdateDirty] = useState(false);
  const [eaaUpdateEvent, setEaaUpdateEvent] = useState<EaaUpdateEvent | null>(null);
  const [eaaActionBusy, setEaaActionBusy] = useState<
    "checking" | "downloading" | "installing" | null
  >(null);
  const [eaaActionError, setEaaActionError] = useState<string | null>(null);
  const [eaaChangelogExpanded, setEaaChangelogExpanded] = useState(false);
  const [hitlLevel, setHitlLevel] = useState<HitlLevel>("balanced");
  const [dirty, setDirty] = useState(false);
  const [saving, setSaving] = useState(false);
  const [statusMsg, setStatusMsg] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    onDirtyChange?.(dirty);
  }, [dirty, onDirtyChange]);

  useEffect(() => {
    if (initialProviderTab) {
      setProviderSubTab(initialProviderTab);
    }
  }, [initialProviderTab]);

  useEffect(() => {
    Promise.all([api.getSettings(), api.listRoles()])
      .then(([s, r]) => {
        setProvider(s.providerMode);
        if (!initialProviderTab) {
          if (s.providerMode === "ollama_local" || s.providerMode === "local_bridge") {
            setProviderSubTab("local");
          } else if (isWebRouteOrModel(s.providerMode) || isWebRouteOrModel(s.model)) {
            setProviderSubTab("web_accounts");
          }
        }
        setBaseUrl(s.baseUrl);
        setModel(s.model);
        const initialModels = normalizeInitialModels(s.models, s.model);
        setModels(initialModels);
        const syncedVision = findSyncedVisionModel(initialModels);
        setVisionModel(s.visionModel ?? syncedVision);
        setPollSecs(s.pollSecs);
        setHasApiKey(s.hasApiKey);
        setSelectedRoles(s.roles);
        setAllowExternalRead(s.allowExternalRead);
        setAllowedReadDirs(s.allowedReadDirs ?? []);
        setWorkspacesDir(s.workspacesDir ?? "");
        setManifestUrl(s.manifestUrl ?? "");
        setAutoUpdateOnStartup(s.autoUpdateOnStartup ?? true);
        setHitlLevel(s.hitlLevel ?? "balanced");
        setFallbackRoutes(s.fallbackRoutes ?? []);
        setRoles(r);
        setDirty(false);
        api.checkVisionStatus().then(setVisionStatus).catch((err) => {
          reportNonFatalError("Settings.loadVisionStatus", err);
        });
        api
          .getLlmGatewayStatus()
          .then(setGatewayStatus)
          .catch((err) => {
            reportNonFatalError("Settings.loadLlmGatewayStatus", err);
          });
        api
          .getAllWebProvidersStatus()
          .then((list) => setWebAccounts(mergeWebAccounts(list)))
          .catch((err) => {
            reportNonFatalError("Settings.loadWebProviders", err);
          });
      })
      .catch((e) => setError(String(e)));

    let active = true;
    void Promise.allSettled([
      api.eaaGetUpdateSettings(),
      api.eaaGetUpdateStatus(),
    ]).then(([settingsRes, statusRes]) => {
      if (!active) return;
      if (settingsRes.status === "fulfilled") {
        const u = settingsRes.value;
        setEaaUpdateEnabled(u.enabled);
        setEaaAutoDownload(u.autoDownload);
        setEaaCheckIntervalMins(u.checkIntervalMins);
        setEaaGithubRepo(u.githubRepo);
        setEaaCurrentVersion(u.currentVersion);
        setEaaUpdateLoaded(true);
        setEaaUpdateDirty(false);
      }
      if (statusRes.status === "fulfilled") {
        setEaaUpdateEvent(statusRes.value);
        if (statusRes.value.info?.currentVersion) {
          setEaaCurrentVersion(statusRes.value.info.currentVersion);
        }
      }
    });

    const unlistenPromise = listen<EaaUpdateEvent>("eaa-update-status", (event) => {
      if (!active) return;
      setEaaUpdateEvent(event.payload);
      if (event.payload.info?.currentVersion) {
        setEaaCurrentVersion(event.payload.info.currentVersion);
      }
    });

    return () => {
      active = false;
      void unlistenPromise.then((unlisten) => unlisten());
    };
  }, [initialProviderTab]);

  const applyModelsChange = (nextModels: LlmModelProfile[]) => {
    const clamped = nextModels.slice(0, MAX_LLM_MODELS);
    setModels(clamped);
    if (clamped[0]) {
      setModel(clamped[0].model);
    }
    setVisionModel(findSyncedVisionModel(clamped));
    setDirty(true);
  };

  const updateModelSlot = (index: number, patch: Partial<LlmModelProfile>) => {
    const next = models.map((item, i) => (i === index ? { ...item, ...patch } : item));
    applyModelsChange(next);
  };

  const handleAddModelSlot = () => {
    if (models.length >= MAX_LLM_MODELS) return;
    const nextSlot = defaultSlotTemplate(models.length, models);
    applyModelsChange([...models, nextSlot]);
  };

  const handleRemoveModelSlot = (index: number) => {
    if (index === 0 || models.length <= 1) return;
    applyModelsChange(models.filter((_, i) => i !== index));
  };

  const handleProviderChange = (next: ProviderMode) => {
    setProvider(next);
    setDirty(true);
    if (next === "ollama_cloud") {
      if (!baseUrl.trim() || baseUrl.includes("localhost") || baseUrl.includes("127.0.0.1")) {
        setBaseUrl("https://ollama.com");
      }
      if (!model.trim() || model === "llama3.2") {
        setModel("gpt-oss:120b");
        setModels((prev) =>
          prev.map((m, i) => (i === 0 ? { ...m, model: "gpt-oss:120b" } : m)),
        );
      }
    } else if (next === "ollama_local") {
      if (!baseUrl.trim() || baseUrl.includes("ollama.com")) {
        setBaseUrl("http://localhost:11434");
      }
      if (!model.trim() || model === "gpt-oss:120b") {
        setModel("llama3.2");
        setModels((prev) =>
          prev.map((m, i) => (i === 0 ? { ...m, model: "llama3.2" } : m)),
        );
      }
    } else if (next === "openai") {
      if (!baseUrl.trim() || baseUrl.includes("ollama.com") || baseUrl.includes("11434")) {
        setBaseUrl("https://api.openai.com");
      }
    } else if (next === "anthropic") {
      if (!baseUrl.trim() || baseUrl.includes("ollama.com") || baseUrl.includes("11434")) {
        setBaseUrl("https://api.anthropic.com");
      }
    } else if (next === "gemini") {
      if (!baseUrl.trim() || baseUrl.includes("ollama.com") || baseUrl.includes("11434")) {
        setBaseUrl("https://generativelanguage.googleapis.com");
      }
    } else if (next === "local_bridge") {
      if (!baseUrl.trim() || baseUrl.includes("ollama.com")) {
        setBaseUrl("http://127.0.0.1:11434");
      }
    }
  };

  const handleSave = async (): Promise<boolean> => {
    setError(null);
    setStatusMsg(null);
    setSaving(true);
    const preparedModels: LlmModelProfile[] = models
      .slice(0, MAX_LLM_MODELS)
      .map((m, idx) => ({
        ...m,
        id: m.id.trim() || `model-${idx + 1}`,
        label: m.label.trim() || (idx === 0 ? "Model chính" : `Model ${idx + 1}`),
        model: (idx === 0 ? m.model.trim() || model.trim() : m.model.trim()),
        role: m.role.trim() || "general",
        strengths: m.strengths.trim(),
        supportsVision: Boolean(m.supportsVision || m.role === "vision"),
      }))
      .filter((m, idx) => idx === 0 || m.model.length > 0);
    const effectivePrimaryModel = preparedModels[0]?.model || model.trim();
    const effectiveVisionModel = findSyncedVisionModel(preparedModels) || visionModel.trim();
    try {
      const updated = await api.saveSettings({
        provider,
        baseUrl,
        model: effectivePrimaryModel,
        visionModel: effectiveVisionModel,
        models: preparedModels,
        pollSecs: Number(pollSecs) || 0,
        apiKey: apiKey.trim() ? apiKey.trim() : undefined,
        roles: selectedRoles,
        allowExternalRead,
        allowedReadDirs,
        workspacesDir: workspacesDir.trim(),
        manifestUrl: manifestUrl.trim(),
        autoUpdateOnStartup,
        hitlLevel,
        fallbackRoutes,
      });
      setProvider(updated.providerMode);
      setBaseUrl(updated.baseUrl);
      setModel(updated.model);
      const savedModels = normalizeInitialModels(updated.models, updated.model);
      setModels(savedModels);
      setVisionModel(updated.visionModel ?? findSyncedVisionModel(savedModels));
      setHasApiKey(updated.hasApiKey);
      setAllowExternalRead(updated.allowExternalRead);
      setAllowedReadDirs(updated.allowedReadDirs);
      setWorkspacesDir(updated.workspacesDir);
      setManifestUrl(updated.manifestUrl ?? "");
      setAutoUpdateOnStartup(updated.autoUpdateOnStartup);
      setHitlLevel(updated.hitlLevel ?? "balanced");
      setFallbackRoutes(updated.fallbackRoutes ?? fallbackRoutes);
      if (eaaUpdateLoaded && eaaUpdateDirty) {
        const savedEaa = await api.eaaSaveUpdateSettings({
          enabled: eaaUpdateEnabled,
          autoDownload: eaaAutoDownload,
          checkIntervalMins: eaaCheckIntervalMins,
          githubRepo: eaaGithubRepo,
        });
        setEaaUpdateEnabled(savedEaa.enabled);
        setEaaAutoDownload(savedEaa.autoDownload);
        setEaaCheckIntervalMins(savedEaa.checkIntervalMins);
        setEaaGithubRepo(savedEaa.githubRepo);
        setEaaCurrentVersion(savedEaa.currentVersion);
        setEaaUpdateDirty(false);
        window.dispatchEvent(
          new CustomEvent<EaaUpdateSettingsDto>("eaa-update-settings-changed", {
            detail: savedEaa,
          }),
        );
      }
      setApiKey("");
      setDirty(false);
      setStatusMsg("Đã lưu cấu hình.");
      api.checkVisionStatus().then(setVisionStatus).catch((err) => {
        reportNonFatalError("Settings.refreshVisionStatusAfterSave", err);
      });
      onSaved?.();
      return true;
    } catch (e) {
      setError(String(e));
      return false;
    } finally {
      setSaving(false);
    }
  };

  const handlePing = async () => {
    const savedOk = await handleSave();
    if (!savedOk) return;
    setError(null);
    setStatusMsg(null);
    try {
      const res = await api.llmPing();
      setStatusMsg(`Ping thành công (${res.model}): ${res.reply}`);
    } catch (e) {
      setError(`Ping thất bại: ${String(e)}`);
    }
  };

  const toggleRole = (r: RoleId) => {
    setDirty(true);
    setSelectedRoles((prev) =>
      prev.includes(r) ? prev.filter((x) => x !== r) : [...prev, r],
    );
  };

  const handleAddReadDir = async () => {
    const selected = await open({ directory: true, multiple: false });
    if (typeof selected === "string" && !allowedReadDirs.includes(selected)) {
      setAllowedReadDirs((prev) => [...prev, selected]);
      setDirty(true);
    }
  };

  const handleRemoveReadDir = (dir: string) => {
    setAllowedReadDirs((prev) => prev.filter((d) => d !== dir));
    setDirty(true);
  };

  const handleBrowseWorkspacesDir = async () => {
    const selected = await open({ directory: true, multiple: false });
    if (typeof selected === "string") {
      setWorkspacesDir(selected);
      setDirty(true);
    }
  };

  const handleAddFallbackRoute = (routeId: string) => {
    const trimmed = routeId.trim();
    if (!trimmed) return;
    if (fallbackRoutes.some((r) => r.toLowerCase() === trimmed.toLowerCase())) return;
    setFallbackRoutes((prev) => [...prev, trimmed]);
    setDirty(true);
  };

  const handleRemoveFallbackRoute = (routeId: string) => {
    setFallbackRoutes((prev) => prev.filter((r) => r !== routeId));
    setDirty(true);
  };

  const handleMoveFallbackRoute = (index: number, delta: -1 | 1) => {
    const nextIdx = index + delta;
    if (nextIdx < 0 || nextIdx >= fallbackRoutes.length) return;
    setFallbackRoutes((prev) => {
      const copy = [...prev];
      const [item] = copy.splice(index, 1);
      copy.splice(nextIdx, 0, item);
      return copy;
    });
    setDirty(true);
  };

  const handleCheckEaaUpdatesNow = async () => {
    if (eaaActionBusy) return;
    setEaaActionBusy("checking");
    setEaaActionError(null);
    window.dispatchEvent(new CustomEvent("eaa-update-manual-trigger"));
    try {
      const ev = await api.eaaCheckForUpdates(true);
      setEaaUpdateEvent(ev);
      if (ev.phase === "error" && ev.error) {
        setEaaActionError(ev.error);
      }
    } catch (e) {
      setEaaActionError(String(e));
    } finally {
      setEaaActionBusy(null);
    }
  };

  const handleDownloadEaaUpdate = async () => {
    if (eaaActionBusy) return;
    setEaaActionBusy("downloading");
    setEaaActionError(null);
    window.dispatchEvent(new CustomEvent("eaa-update-manual-trigger"));
    try {
      const ev = await api.eaaDownloadUpdate();
      setEaaUpdateEvent(ev);
      if (ev.phase === "error" && ev.error) {
        setEaaActionError(ev.error);
      }
    } catch (e) {
      setEaaActionError(String(e));
    } finally {
      setEaaActionBusy(null);
    }
  };

  const handleInstallEaaUpdate = async () => {
    if (eaaActionBusy) return;
    setEaaActionBusy("installing");
    setEaaActionError(null);
    window.dispatchEvent(new CustomEvent("eaa-update-manual-trigger"));
    try {
      await api.eaaInstallUpdate();
    } catch (e) {
      setEaaActionError(String(e));
    } finally {
      setEaaActionBusy(null);
    }
  };

  const connectedWebCount = webAccounts.filter((a) => a.status === "connected").length;
  const primarySlot = models[0];
  const primarySupportsVision = Boolean(
    primarySlot?.supportsVision || primarySlot?.role === "vision",
  );
  const visionSlotIndex = models.findIndex(
    (m) => (m.supportsVision || m.role === "vision") && m.model.trim().length > 0,
  );
  const hasVisionSlot = visionSlotIndex >= 0;
  const activeVisionLabel =
    visionSlotIndex >= 0
      ? `Slot ${visionSlotIndex + 1} • ${models[visionSlotIndex].model.trim()}`
      : visionModel.trim() || null;
  const effectiveVisionReady = dirty
    ? hasVisionSlot || Boolean(visionModel.trim())
    : (visionStatus?.effectiveVisionReady ?? (hasVisionSlot || Boolean(visionModel.trim())));

  return (
    <div className={embedded ? "embedded-page" : undefined}>
      <div className="page-header">
        <div style={{ display: "flex", alignItems: "center", gap: 10 }}>
          {embedded ? (
            <h2 style={{ margin: 0, fontSize: 17 }}>Cấu hình Hệ thống & LLM</h2>
          ) : (
            <h1>Cài đặt Hệ thống & LLM</h1>
          )}
          {dirty && <span className="badge warn">Chưa lưu thay đổi</span>}
        </div>
      </div>

      {error && (
        <div className="alert-box" style={{ marginBottom: 12 }}>
          {error}
        </div>
      )}
      {statusMsg && (
        <div className="warn-box" style={{ marginBottom: 12 }}>
          {statusMsg}
        </div>
      )}

      <div style={{ maxWidth: 820, marginBottom: 14 }}>
        <LocalReadinessCard />
      </div>

      {gatewayStatus && (
        <section
          className="settings-telemetry-card"
          aria-label="Thống kê LLM Gateway và Telemetry"
          style={{ maxWidth: 820, marginBottom: 14 }}
        >
          <div className="settings-telemetry-head">
            <div>
              <div className="settings-telemetry-title">LLM Gateway &amp; Telemetry</div>
              <div className="settings-telemetry-sub">
                {gatewayStatus.gatewayEnabled ? "Gateway Enabled" : "Direct Provider"} •{" "}
                <code>{gatewayStatus.activeModel || model}</code> • {gatewayStatus.ledgerCalls}{" "}
                calls
              </div>
            </div>
            <span className="badge primary">{gatewayStatus.activeProvider}</span>
          </div>
          <div className="settings-telemetry-grid">
            <div className="inspector-telemetry-cell">
              <span className="inspector-tel-label">Input / Output</span>
              <strong className="inspector-tel-val">
                {formatTokens(gatewayStatus.totalInputTokens)} /{" "}
                {formatTokens(gatewayStatus.totalOutputTokens)}
              </strong>
            </div>
            <div className="inspector-telemetry-cell">
              <span className="inspector-tel-label">Total Tokens</span>
              <strong className="inspector-tel-val">
                {formatTokens(
                  gatewayStatus.totalInputTokens + gatewayStatus.totalOutputTokens,
                )}
              </strong>
            </div>
            <div className="inspector-telemetry-cell">
              <span className="inspector-tel-label">Est. Cost</span>
              <strong className="inspector-tel-val">
                {formatCostUsd(gatewayStatus.totalCostUsd)}
              </strong>
            </div>
            <div className="inspector-telemetry-cell">
              <span className="inspector-tel-label">
                {gatewayStatus.costPerTaskUsd != null ? "Cost / Task" : "Cost / Call"}
              </span>
              <strong className="inspector-tel-val">
                {gatewayStatus.costPerTaskUsd != null
                  ? formatCostUsd(gatewayStatus.costPerTaskUsd)
                  : gatewayStatus.ledgerCalls > 0
                    ? formatCostUsd(gatewayStatus.totalCostUsd / gatewayStatus.ledgerCalls)
                    : "—"}
              </strong>
            </div>
            {gatewayStatus.passK != null && Number.isFinite(gatewayStatus.passK) && (
              <div className="inspector-telemetry-cell">
                <span className="inspector-tel-label">
                  {gatewayStatus.passKTrials ? `pass^${gatewayStatus.passKTrials}` : "pass^k"}
                </span>
                <strong className="inspector-tel-val">
                  {(gatewayStatus.passK <= 1
                    ? gatewayStatus.passK * 100
                    : gatewayStatus.passK
                  ).toFixed(1)}
                  %
                </strong>
              </div>
            )}
          </div>
        </section>
      )}

      <div className="card" style={{ maxWidth: 820 }}>
        {/* Provider Mode Sub-Tabs: API Keys | Local (Ollama) | Tài khoản Web (Không cần API Key) */}
        <div
          className="provider-subtabs"
          role="tablist"
          aria-label="Nguồn nhà cung cấp AI"
        >
          <button
            type="button"
            role="tab"
            aria-selected={providerSubTab === "api"}
            className={`provider-subtab${providerSubTab === "api" ? " active" : ""}`}
            onClick={() => setProviderSubTab("api")}
          >
            <span>API Keys</span>
            {hasApiKey && <span className="badge ok">Đã cấu hình</span>}
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={providerSubTab === "local"}
            className={`provider-subtab${providerSubTab === "local" ? " active" : ""}`}
            onClick={() => setProviderSubTab("local")}
          >
            <span>Local (Ollama)</span>
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={providerSubTab === "web_accounts"}
            className={`provider-subtab${providerSubTab === "web_accounts" ? " active" : ""}`}
            onClick={() => setProviderSubTab("web_accounts")}
          >
            <span>Tài khoản Web (Không cần API Key)</span>
            <span className={`badge ${connectedWebCount > 0 ? "ok" : "primary"}`}>
              {connectedWebCount > 0 ? `${connectedWebCount} kết nối • $0` : "$0"}
            </span>
          </button>
        </div>

        {providerSubTab === "web_accounts" && (
          <div style={{ marginBottom: 16 }}>
            <WebAccountsPanel onAccountsChange={setWebAccounts} />
          </div>
        )}

        {providerSubTab !== "web_accounts" && (
          <>
        {providerSubTab === "local" && !isLocalProviderMode(provider) && (
          <div className="provider-subtab-hint">
            <span>
              Đang cấu hình <strong>{getProviderDisplayName(provider)}</strong> (
              <code>{baseUrl}</code>). Chọn nhà cung cấp bên dưới hoặc bấm để chuyển sang chạy
              cục bộ.
            </span>
            <button
              type="button"
              onClick={() => handleProviderChange("ollama_local")}
            >
              Chuyển sang Local Ollama
            </button>
          </div>
        )}
        {providerSubTab === "api" && isLocalProviderMode(provider) && (
          <div className="provider-subtab-hint">
            <span>
              Đang cấu hình <strong>{getProviderDisplayName(provider)}</strong> (
              <code>{baseUrl}</code>). Chọn nhà cung cấp bên dưới hoặc bấm để chuyển sang API
              Cloud.
            </span>
            <button
              type="button"
              onClick={() => handleProviderChange("ollama_cloud")}
            >
              Chuyển sang Ollama Cloud
            </button>
          </div>
        )}
        <div className="form-field">
          <label htmlFor="settings-provider">Nhà cung cấp LLM</label>
          <select
            id="settings-provider"
            value={provider}
            onChange={(e) => handleProviderChange(e.target.value as ProviderMode)}
          >
            {providerSubTab === "local" ? (
              <>
                <option value="ollama_local">Local Ollama</option>
                <option value="local_bridge">Local Bridge</option>
                <option value="scripted">Scripted (Offline Test)</option>
                {provider !== "ollama_local" &&
                  provider !== "local_bridge" &&
                  provider !== "scripted" && (
                    <option value={provider}>
                      Đang dùng: {getProviderDisplayName(provider)}
                    </option>
                  )}
              </>
            ) : (
              <>
                <option value="ollama_cloud">Ollama Cloud</option>
                <option value="ollama_local">Local Ollama</option>
                <option value="openai">OpenAI / Compatible</option>
                <option value="anthropic">Anthropic (Claude)</option>
                <option value="gemini">Google Gemini</option>
                <option value="local_bridge">Local Bridge</option>
                <option value="gateway">LLM Gateway</option>
                <option value="scripted">Scripted (Offline Test)</option>
                {!KNOWN_SETTINGS_PROVIDERS.has(provider) && (
                  <option value={provider}>{provider}</option>
                )}
              </>
            )}
          </select>
        </div>

        <div className="form-field">
          <label htmlFor="settings-base-url">Endpoint URL</label>
          <input
            id="settings-base-url"
            type="text"
            value={baseUrl}
            onChange={(e) => {
              setBaseUrl(e.target.value);
              setDirty(true);
            }}
          />
        </div>

        <div className="form-field">
          <label htmlFor="settings-primary-model">
            Model chính (Slot 1)
            {primarySupportsVision && (
              <span className="badge ok" style={{ marginLeft: 6 }}>
                ✅ Sẵn sàng đọc ảnh (Vision)
              </span>
            )}
          </label>
          <input
            id="settings-primary-model"
            type="text"
            value={model}
            onChange={(e) => {
              const val = e.target.value;
              setModel(val);
              setModels((prev) =>
                prev.map((item, idx) => (idx === 0 ? { ...item, model: val } : item)),
              );
              setDirty(true);
            }}
          />
        </div>

        {/* Multi-Model Configuration Section (Max 3 LLMs) */}
        <div
          className="form-field"
          style={{
            border: "1px solid var(--border)",
            borderRadius: 10,
            padding: 12,
            background: "var(--surface-alt)",
          }}
        >
          <div
            style={{
              display: "flex",
              justifyContent: "space-between",
              alignItems: "center",
              gap: 8,
              flexWrap: "wrap",
              marginBottom: 8,
            }}
          >
            <div>
              <div style={{ fontWeight: 600, marginBottom: 2 }}>
                Cấu hình Đa Model LLM (Tối đa 3 model)
              </div>
              <div style={{ fontSize: 12, color: "var(--muted)" }}>
                Kết hợp tối đa 3 model bổ trợ nhau (suy luận sâu, Vision đọc ảnh, tốc độ cao) để
                Orchestrator phân công tự động cho các Subagent.
              </div>
            </div>
            <button
              type="button"
              disabled={models.length >= MAX_LLM_MODELS}
              onClick={handleAddModelSlot}
              style={{ whiteSpace: "nowrap" }}
            >
              + Thêm Model (tối đa 3)
            </button>
          </div>

          <div style={{ display: "flex", flexDirection: "column", gap: 10 }}>
            {models.map((slot, idx) => (
              <div
                key={`${slot.id}-${idx}`}
                style={{
                  border: "1px solid var(--border)",
                  borderRadius: 8,
                  padding: 10,
                  background: "var(--surface)",
                  display: "flex",
                  flexDirection: "column",
                  gap: 8,
                }}
              >
                <div
                  style={{
                    display: "flex",
                    justifyContent: "space-between",
                    alignItems: "center",
                    gap: 8,
                  }}
                >
                  <div style={{ display: "flex", alignItems: "center", gap: 6, flexWrap: "wrap" }}>
                    <span className="badge primary">
                      Slot {idx + 1} {idx === 0 ? "• Model chính" : ""}
                    </span>
                    <span className="badge">{slot.role || "general"}</span>
                    {(slot.supportsVision || slot.role === "vision") && (
                      <span className="badge ok">👁️ Vision</span>
                    )}
                  </div>
                  {idx > 0 && (
                    <button
                      type="button"
                      className="danger"
                      style={{ padding: "3px 10px", fontSize: 12 }}
                      onClick={() => handleRemoveModelSlot(idx)}
                    >
                      Xóa
                    </button>
                  )}
                </div>

                <div
                  style={{
                    display: "grid",
                    gridTemplateColumns: "1fr 1fr",
                    gap: 8,
                  }}
                >
                  <div>
                    <label htmlFor={`settings-model-label-${idx}`} style={{ fontSize: 12 }}>Tên hiển thị (`label`)</label>
                    <input
                      id={`settings-model-label-${idx}`}
                      type="text"
                      value={slot.label}
                      placeholder={idx === 0 ? "Model chính" : `Model ${idx + 1}`}
                      onChange={(e) => updateModelSlot(idx, { label: e.target.value })}
                    />
                  </div>
                  <div>
                    <label htmlFor={`settings-model-role-${idx}`} style={{ fontSize: 12 }}>Vai trò (`role`)</label>
                    <select
                      id={`settings-model-role-${idx}`}
                      value={slot.role}
                      onChange={(e) => {
                        const nextRole = e.target.value;
                        updateModelSlot(idx, {
                          role: nextRole,
                          supportsVision:
                            nextRole === "vision" ? true : slot.supportsVision,
                        });
                      }}
                    >
                      {MODEL_ROLE_OPTIONS.map((opt) => (
                        <option key={opt.value} value={opt.value}>
                          {opt.label}
                        </option>
                      ))}
                    </select>
                  </div>
                </div>

                <div>
                  <label htmlFor={`settings-model-name-${idx}`} style={{ fontSize: 12 }}>Tên model (`model`)</label>
                  <input
                    id={`settings-model-name-${idx}`}
                    type="text"
                    value={slot.model}
                    placeholder="Ví dụ: gpt-oss:120b, gemma4:31b, deepseek-v4.1-flash"
                    onChange={(e) => updateModelSlot(idx, { model: e.target.value })}
                  />
                  <div
                    style={{
                      display: "flex",
                      gap: 5,
                      flexWrap: "wrap",
                      marginTop: 5,
                      alignItems: "center",
                    }}
                  >
                    <span style={{ fontSize: 11, color: "var(--muted)" }}>Chọn nhanh:</span>
                    {MODEL_PRESET_CHIPS.map((preset) => {
                      const active = slot.model.trim() === preset;
                      return (
                        <button
                          key={preset}
                          type="button"
                          onClick={() =>
                            updateModelSlot(idx, {
                              model: preset,
                              supportsVision: isLikelyVisionModel(preset)
                                ? true
                                : slot.supportsVision,
                            })
                          }
                          style={{
                            padding: "2px 8px",
                            fontSize: 11,
                            borderRadius: 999,
                            background: active ? "#dbeafe" : "var(--surface-alt)",
                            color: active ? "#1e40af" : "var(--text)",
                            borderColor: active ? "#93c5fd" : "var(--border)",
                          }}
                        >
                          {preset}
                        </button>
                      );
                    })}
                  </div>
                </div>

                <div>
                  <label htmlFor={`settings-model-strengths-${idx}`} style={{ fontSize: 12 }}>
                    Điểm mạnh để Orchestrator phân công (`strengths`)
                  </label>
                  <input
                    id={`settings-model-strengths-${idx}`}
                    type="text"
                    value={slot.strengths}
                    placeholder="Ví dụ: Suy luận sâu, đọc bản vẽ kỹ thuật, hoặc phản hồi nhanh..."
                    onChange={(e) => updateModelSlot(idx, { strengths: e.target.value })}
                  />
                </div>

                <label
                  htmlFor={`settings-model-vision-${idx}`}
                  style={{
                    fontWeight: 500,
                    fontSize: 12,
                    display: "flex",
                    alignItems: "center",
                    gap: 6,
                    marginBottom: 0,
                  }}
                >
                  <input
                    id={`settings-model-vision-${idx}`}
                    type="checkbox"
                    checked={slot.supportsVision}
                    onChange={(e) =>
                      updateModelSlot(idx, { supportsVision: e.target.checked })
                    }
                  />
                  Hỗ trợ Vision / đọc ảnh (`supportsVision`)
                </label>
              </div>
            ))}
          </div>
        </div>

        <div className="form-field">
          <label htmlFor="settings-vision-model">
            Vision Model dự phòng / đồng bộ (đọc ảnh, bản vẽ PDF/CAD, Visual Verifier){" "}
            <span
              className={`badge ${effectiveVisionReady ? "ok" : "warn"}`}
              style={{ marginLeft: 6 }}
            >
              {effectiveVisionReady
                ? activeVisionLabel
                  ? `✅ Sẵn sàng đọc ảnh (Vision: ${activeVisionLabel})`
                  : "✅ Sẵn sàng đọc ảnh (Vision)"
                : "⚠️ Chưa có Vision Model"}
            </span>
          </label>
          <input
            id="settings-vision-model"
            type="text"
            placeholder="Ví dụ: gemma4:31b (Ollama Cloud) — tự đồng bộ với slot hỗ trợ Vision"
            value={visionModel}
            onChange={(e) => {
              setVisionModel(e.target.value);
              setDirty(true);
            }}
          />
          <div style={{ display: "flex", gap: 6, flexWrap: "wrap", marginTop: 6, alignItems: "center" }}>
            <span style={{ fontSize: 12, color: "var(--muted)" }}>Gợi ý Ollama Cloud Vision:</span>
            {(
              visionStatus?.recommendedCloudModels ?? [
                "gemma4:31b",
                "kimi-k3",
                "glm-5.4",
                "mistral-large-4",
                "deepseek-v4.1-flash",
              ]
            ).map((m) => (
              <button
                key={m}
                type="button"
                style={{ padding: "2px 8px", fontSize: 11 }}
                onClick={() => {
                  setVisionModel(m);
                  setDirty(true);
                }}
              >
                {m}
              </button>
            ))}
          </div>
          {!effectiveVisionReady && (
            <div className="warn-box" style={{ marginTop: 8, fontSize: 12 }}>
              <strong>
                {visionStatus?.warningVi ??
                  "⚠️ Chưa có model nào được cấu hình khả năng Vision (đọc ảnh/bản vẽ)."}
              </strong>
              <div style={{ marginTop: 4 }}>
                {visionStatus?.guidanceVi ??
                  "Hãy thêm một model hỗ trợ Vision (ví dụ: gemma4:31b) và bật checkbox 'Hỗ trợ Vision / đọc ảnh' hoặc điền Vision Model."}
              </div>
            </div>
          )}
        </div>

        <form className="form-field" onSubmit={(e) => e.preventDefault()}>
          <label htmlFor="settings-api-key">
            API Key (OS Keychain){" "}
            {hasApiKey ? (
              <span className="badge ok">Đã lưu trong Keychain</span>
            ) : (
              <span className="badge">Chưa lưu</span>
            )}
          </label>
          <input
            id="settings-api-key"
            type="password"
            autoComplete="off"
            placeholder="Nhập key mới để cập nhật vào OS Keychain (để trống nếu giữ nguyên)"
            value={apiKey}
            onChange={(e) => {
              setApiKey(e.target.value);
              setDirty(true);
            }}
          />
        </form>
          </>
        )}

        {/* Fallback Model Chain (supports web/*, cloud API, and local Ollama routes) */}
        <div
          className="form-field"
          style={{
            border: "1px solid var(--border)",
            borderRadius: 10,
            padding: 12,
            background: "var(--surface-alt)",
          }}
        >
          <div style={{ fontWeight: 600, marginBottom: 2 }}>
            Chuỗi Model Dự phòng (Fallback Chain)
          </div>
          <div style={{ fontSize: 12, color: "var(--muted)", marginBottom: 8 }}>
            Tự động chuyển sang model tiếp theo khi model chính gặp giới hạn tốc độ (Rate Limit)
            hoặc hết phiên đăng nhập. Hỗ trợ cả các tài khoản Web (<code>web/chatgpt-default</code>,{" "}
            <code>web/claude-default</code>, <code>web/gemini-default</code>).
          </div>

          <div className="fallback-chain-list">
            {fallbackRoutes.length === 0 ? (
              <div style={{ fontSize: 12, color: "var(--muted)" }}>
                Chưa cấu hình model dự phòng. Chọn nhanh bên dưới để thêm vào chuỗi fallback.
              </div>
            ) : (
              fallbackRoutes.map((routeId, idx) => {
                const webMeta = getWebProviderByAlias(routeId);
                const webAcc = webMeta
                  ? webAccounts.find((a) => a.provider === webMeta.provider)
                  : undefined;
                return (
                  <div key={`${routeId}-${idx}`} className="fallback-chain-row">
                    <div style={{ display: "flex", alignItems: "center", gap: 6, minWidth: 0 }}>
                      <span className="badge primary">#{idx + 1}</span>
                      <code style={{ fontSize: 12 }}>{routeId}</code>
                      {webMeta && <span className="web-cost-badge compact">Gói Web • $0</span>}
                      {webAcc && webAcc.status !== "connected" && (
                        <span className="badge warn">Chưa kết nối</span>
                      )}
                    </div>
                    <div style={{ display: "flex", gap: 4, flexShrink: 0 }}>
                      <button
                        type="button"
                        disabled={idx === 0}
                        onClick={() => handleMoveFallbackRoute(idx, -1)}
                        style={{ padding: "2px 7px", fontSize: 11 }}
                        title="Đưa lên ưu tiên cao hơn"
                      >
                        ↑
                      </button>
                      <button
                        type="button"
                        disabled={idx === fallbackRoutes.length - 1}
                        onClick={() => handleMoveFallbackRoute(idx, 1)}
                        style={{ padding: "2px 7px", fontSize: 11 }}
                        title="Đưa xuống ưu tiên thấp hơn"
                      >
                        ↓
                      </button>
                      <button
                        type="button"
                        className="danger"
                        onClick={() => handleRemoveFallbackRoute(routeId)}
                        style={{ padding: "2px 8px", fontSize: 11 }}
                      >
                        Xóa
                      </button>
                    </div>
                  </div>
                );
              })
            )}
          </div>

          <div className="fallback-quick-add">
            <span style={{ fontSize: 11.5, color: "var(--muted)", marginRight: 4 }}>
              Thêm nhanh:
            </span>
            {FALLBACK_ROUTE_PRESETS.map((preset) => {
              const alreadyAdded = fallbackRoutes.some(
                (r) => r.toLowerCase() === preset.id.toLowerCase(),
              );
              const webMeta = WEB_PROVIDER_LIST.find((w) => w.modelAlias === preset.id);
              const webAcc = webMeta
                ? webAccounts.find((a) => a.provider === webMeta.provider)
                : undefined;
              return (
                <button
                  key={preset.id}
                  type="button"
                  disabled={alreadyAdded}
                  onClick={() => handleAddFallbackRoute(preset.id)}
                  className="fallback-preset-chip"
                  title={preset.label}
                >
                  <span>+ {preset.id}</span>
                  {webMeta && (
                    <span
                      className={`fallback-chip-dot ${
                        webAcc?.status === "connected" ? "ok" : "muted"
                      }`}
                    />
                  )}
                </button>
              );
            })}
          </div>

          <div style={{ display: "flex", gap: 6, marginTop: 8 }}>
            <input
              type="text"
              aria-label="Route hoặc model ID dự phòng tùy chỉnh"
              placeholder="Hoặc nhập route/model ID tùy chỉnh (VD: web/claude-default, openai)..."
              value={customFallbackInput}
              onChange={(e) => setCustomFallbackInput(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === "Enter" && customFallbackInput.trim()) {
                  e.preventDefault();
                  handleAddFallbackRoute(customFallbackInput);
                  setCustomFallbackInput("");
                }
              }}
              style={{ fontSize: 12, padding: "6px 9px" }}
            />
            <button
              type="button"
              disabled={!customFallbackInput.trim()}
              onClick={() => {
                handleAddFallbackRoute(customFallbackInput);
                setCustomFallbackInput("");
              }}
              style={{ whiteSpace: "nowrap", fontSize: 12 }}
            >
              + Thêm vào Fallback
            </button>
          </div>
        </div>

        <div className="form-field">
          <label htmlFor="settings-workspaces-dir">Thư mục Workspace mặc định (nơi lưu tệp kết quả của Agent)</label>
          <div style={{ display: "flex", gap: 8 }}>
            <input
              id="settings-workspaces-dir"
              type="text"
              placeholder="Để trống để dùng thư mục mặc định trong AppData"
              value={workspacesDir}
              onChange={(e) => {
                setWorkspacesDir(e.target.value);
                setDirty(true);
              }}
            />
            <button onClick={handleBrowseWorkspacesDir}>Chọn thư mục...</button>
          </div>
        </div>

        <div className="form-field">
          <label htmlFor="settings-manifest-url">ArtCraft Manifest URL (tùy chọn)</label>
          <input
            id="settings-manifest-url"
            type="text"
            placeholder="Để trống để dùng Manifest tích hợp sẵn / tự tìm CLI cục bộ"
            value={manifestUrl}
            onChange={(e) => {
              setManifestUrl(e.target.value);
              setDirty(true);
            }}
          />
        </div>

        <div className="form-field">
          <label htmlFor="settings-auto-update-apps" style={{ fontWeight: 400, display: "flex", gap: 8, alignItems: "center" }}>
            <input
              id="settings-auto-update-apps"
              type="checkbox"
              checked={autoUpdateOnStartup}
              onChange={(e) => {
                setAutoUpdateOnStartup(e.target.checked);
                setDirty(true);
              }}
            />
            Tự động kiểm tra và cập nhật Craft Apps khi khởi động EAA
          </label>
        </div>

        {/* EAA Desktop Self-Updater Section */}
        <div
          className="form-field eaa-update-settings-card"
          style={{
            border: "1px solid var(--border)",
            borderRadius: 10,
            padding: 12,
            background: "var(--surface-alt)",
          }}
        >
          <div className="eaa-update-settings-head">
            <div>
              <div style={{ fontWeight: 600, marginBottom: 2 }}>Cập nhật ứng dụng EAA</div>
              <div style={{ fontSize: 12, color: "var(--muted)" }}>
                Phiên bản hiện tại: <code>v{eaaCurrentVersion}</code>
              </div>
            </div>
            <div className="eaa-update-settings-btns">
              <button
                type="button"
                disabled={eaaActionBusy !== null || eaaUpdateEvent?.phase === "checking"}
                onClick={() => void handleCheckEaaUpdatesNow()}
              >
                {eaaActionBusy === "checking" || eaaUpdateEvent?.phase === "checking" ? (
                  <>
                    <IconRefresh size={13} className="spin" /> Đang kiểm tra...
                  </>
                ) : (
                  "Kiểm tra cập nhật ngay"
                )}
              </button>
              {eaaUpdateEvent?.phase === "available" && (
                <button
                  type="button"
                  className="primary"
                  disabled={eaaActionBusy !== null}
                  onClick={() => void handleDownloadEaaUpdate()}
                >
                  Tải & Cập nhật
                </button>
              )}
              {eaaUpdateEvent?.phase === "ready_to_install" && (
                <button
                  type="button"
                  className="primary"
                  disabled={eaaActionBusy !== null}
                  onClick={() => void handleInstallEaaUpdate()}
                >
                  Cài đặt & Khởi động lại
                </button>
              )}
            </div>
          </div>

          <div className="eaa-update-settings-toggles">
            <label htmlFor="settings-eaa-update-enabled" style={{ fontWeight: 400, display: "flex", gap: 8, alignItems: "center", marginBottom: 6 }}>
              <input
                id="settings-eaa-update-enabled"
                type="checkbox"
                checked={eaaUpdateEnabled}
                onChange={(e) => {
                  setEaaUpdateEnabled(e.target.checked);
                  setEaaUpdateDirty(true);
                  setDirty(true);
                }}
              />
              Tự động kiểm tra cập nhật khi khởi động & định kỳ
            </label>
            <label htmlFor="settings-eaa-auto-download" style={{ fontWeight: 400, display: "flex", gap: 8, alignItems: "center", marginBottom: 0 }}>
              <input
                id="settings-eaa-auto-download"
                type="checkbox"
                checked={eaaAutoDownload}
                disabled={!eaaUpdateEnabled}
                onChange={(e) => {
                  setEaaAutoDownload(e.target.checked);
                  setEaaUpdateDirty(true);
                  setDirty(true);
                }}
              />
              Tự động tải sẵn bản cập nhật mới
            </label>
          </div>

          {(eaaUpdateEvent || eaaActionError) && (() => {
            const phase = eaaUpdateEvent?.phase ?? "idle";
            const info = eaaUpdateEvent?.info ?? null;
            const changelogItems = extractChangelogItems(info);
            const inlineItems = changelogItems.slice(0, 3);
            const totalBytes = eaaUpdateEvent?.totalBytes ?? info?.assetSizeBytes ?? null;
            const downloadedBytes = eaaUpdateEvent?.downloadedBytes ?? 0;
            const pct =
              totalBytes && totalBytes > 0
                ? Math.min(100, Math.round((downloadedBytes / totalBytes) * 100))
                : null;
            const errMsg = eaaActionError || eaaUpdateEvent?.error;

            if (phase === "idle" && !errMsg) return null;

            return (
              <div className="eaa-update-settings-status">
                <div className="eaa-update-settings-status-row">
                  {phase === "checking" && (
                    <span className="badge">Đang kiểm tra phiên bản mới từ GitHub...</span>
                  )}
                  {phase === "up_to_date" && (
                    <span className="badge ok">
                      Đang dùng phiên bản mới nhất (v{info?.currentVersion ?? eaaCurrentVersion})
                    </span>
                  )}
                  {phase === "available" && info && (
                    <span className="badge primary">
                      Có bản mới: v{info.currentVersion} → v{info.latestVersion}
                    </span>
                  )}
                  {phase === "downloading" && (
                    <span className="badge primary">
                      Đang tải: {formatUpdateBytes(downloadedBytes)}
                      {totalBytes ? ` / ${formatUpdateBytes(totalBytes)}` : ""}
                      {pct !== null ? ` (${pct}%)` : ""}
                    </span>
                  )}
                  {phase === "ready_to_install" && info && (
                    <span className="badge ok">
                      Đã tải xong v{info.latestVersion} — sẵn sàng cài đặt
                    </span>
                  )}
                  {phase === "installing" && (
                    <span className="badge primary">Đang cài đặt & khởi động lại...</span>
                  )}
                  {(phase === "error" || errMsg) && (
                    <span className="badge danger">
                      Lỗi: {errMsg || "Không thể kiểm tra cập nhật"}
                    </span>
                  )}

                  {info?.releaseUrl && (
                    <button
                      type="button"
                      className="eaa-update-link-btn"
                      onClick={() => void openExternalReleaseUrl(info.releaseUrl)}
                    >
                      <span>GitHub Release</span>
                      <IconExternalLink size={12} />
                    </button>
                  )}
                </div>

                {phase === "downloading" && (
                  <div className="eaa-update-progress-track" style={{ marginTop: 6 }}>
                    <div
                      className={`eaa-update-progress-fill${pct === null ? " indeterminate" : ""}`}
                      style={pct !== null ? { width: `${pct}%` } : undefined}
                    />
                  </div>
                )}

                {inlineItems.length > 0 &&
                  (phase === "available" ||
                    phase === "downloading" ||
                    phase === "ready_to_install") && (
                    <div className="eaa-update-changelog" style={{ marginTop: 6 }}>
                      <ul className="eaa-update-changelog-list">
                        {(eaaChangelogExpanded ? changelogItems : inlineItems).map(
                          (item, idx) => (
                            <li key={`${idx}-${item.slice(0, 20)}`}>{item}</li>
                          ),
                        )}
                      </ul>
                      {changelogItems.length > 3 && (
                        <button
                          type="button"
                          className="eaa-update-changelog-toggle"
                          onClick={() => setEaaChangelogExpanded((v) => !v)}
                        >
                          {eaaChangelogExpanded ? "Thu gọn changelog" : "Xem thêm changelog"}
                        </button>
                      )}
                    </div>
                  )}
              </div>
            );
          })()}
        </div>

        <div className="form-field">
          <label htmlFor="settings-poll-secs">Chu kỳ kiểm tra MailCraft tự động (giây, 0 = tắt)</label>
          <input
            id="settings-poll-secs"
            type="number"
            min={0}
            value={pollSecs}
            onChange={(e) => {
              setPollSecs(Number(e.target.value));
              setDirty(true);
            }}
          />
        </div>

        <div className="form-field">
          <div id="settings-roles-group-label" style={{ fontWeight: 600, marginBottom: 6 }}>Vai trò hoạt động</div>
          <div role="group" aria-labelledby="settings-roles-group-label" style={{ display: "flex", gap: 12, flexWrap: "wrap" }}>
            {roles.map((r) => (
              <label key={r.role} htmlFor={`settings-role-${r.role}`} style={{ fontWeight: 400, display: "flex", gap: 6 }}>
                <input
                  id={`settings-role-${r.role}`}
                  type="checkbox"
                  checked={selectedRoles.includes(r.role)}
                  onChange={() => toggleRole(r.role)}
                />
                {r.nameVi}
              </label>
            ))}
          </div>
        </div>

        <div
          className="form-field"
          style={{ borderTop: "1px solid var(--border)", paddingTop: 12, marginTop: 12 }}
        >
          <div style={{ fontWeight: 600, marginBottom: 6 }}>Quyền đọc tệp ngoài Sandbox (Read-Only)</div>
          <label
            htmlFor="settings-allow-external-read"
            style={{
              fontWeight: 400,
              display: "flex",
              gap: 8,
              alignItems: "center",
              marginBottom: 8,
            }}
          >
            <input
              id="settings-allow-external-read"
              type="checkbox"
              checked={allowExternalRead}
              onChange={(e) => {
                setAllowExternalRead(e.target.checked);
                setDirty(true);
              }}
            />
            Cho phép Agent đọc tệp ngoài thư mục workspace (chỉ đọc, không được ghi ngoài sandbox)
          </label>

          <div style={{ fontSize: 12, color: "var(--muted)", marginBottom: 6 }}>
            Thư mục ngoài được phép đọc (để trống nếu cho phép đọc mọi tệp khi bật tùy chọn trên):
          </div>

          <div style={{ display: "flex", flexDirection: "column", gap: 6, marginBottom: 8 }}>
            {allowedReadDirs.length === 0 ? (
              <div style={{ fontSize: 12, color: "var(--muted)" }}>
                Chưa giới hạn thư mục cụ thể.
              </div>
            ) : (
              allowedReadDirs.map((dir) => (
                <div
                  key={dir}
                  style={{
                    display: "flex",
                    justifyContent: "space-between",
                    alignItems: "center",
                    gap: 8,
                    background: "var(--surface-alt)",
                    padding: "6px 10px",
                    borderRadius: 6,
                    border: "1px solid var(--border)",
                  }}
                >
                  <span style={{ fontSize: 12, wordBreak: "break-all" }}>{dir}</span>
                  <button onClick={() => handleRemoveReadDir(dir)}>Xóa</button>
                </div>
              ))
            )}
          </div>

          <button onClick={handleAddReadDir}>+ Thêm thư mục được phép đọc...</button>
        </div>

        <div
          className="form-field"
          style={{ borderTop: "1px solid var(--border)", paddingTop: 12, marginTop: 12 }}
        >
          <div id="settings-hitl-group-label" style={{ fontWeight: 600, marginBottom: 6 }}>Cấp độ xác nhận người dùng (HITL)</div>
          <div style={{ fontSize: 12, color: "var(--muted)", marginBottom: 8 }}>
            Chọn mức độ Agent tự động thực thi với snapshot bảo vệ hay dừng lại chờ bạn xác nhận.
          </div>
          <div role="radiogroup" aria-labelledby="settings-hitl-group-label" style={{ display: "flex", flexDirection: "column", gap: 8 }}>
            {(
              [
                {
                  value: "system_only",
                  title: "Chỉ hỏi khi ảnh hưởng hệ thống Local (system_only)",
                  desc: "Craft Apps và hầu hết thao tác công việc tự động chạy kèm snapshot. Chỉ dừng hỏi khi có lệnh shell/OS/plugin hệ thống, rủi ro bảo mật (tainted input), hoặc checkpoint trung gian.",
                },
                {
                  value: "balanced",
                  title: "Cân bằng (Khuyên dùng) (balanced)",
                  desc: "Craft Apps (Word, Excel, Slide, PDF, CAD, Art...) chạy thông suốt với snapshot tự động. Dừng hỏi xác nhận với lệnh hệ thống local, gửi mail/tin nhắn ra ngoài, Business MCP, hoặc checkpoint trung gian có kết quả.",
                },
                {
                  value: "strict",
                  title: "Chặt chẽ (strict)",
                  desc: "Dừng hỏi phê duyệt cho cả các thao tác xóa, ghi đè hoặc in ấn trong Craft Apps bên cạnh lệnh hệ thống và thao tác gửi ra ngoài.",
                },
              ] as { value: HitlLevel; title: string; desc: string }[]
            ).map((opt) => {
              const selected = hitlLevel === opt.value;
              return (
                <label
                  key={opt.value}
                  htmlFor={`settings-hitl-${opt.value}`}
                  style={{
                    display: "flex",
                    alignItems: "flex-start",
                    gap: 10,
                    padding: "10px 12px",
                    borderRadius: 8,
                    border: selected ? "1px solid var(--primary, #2563eb)" : "1px solid var(--border)",
                    background: selected ? "var(--surface-alt)" : "var(--surface)",
                    cursor: "pointer",
                    fontWeight: 400,
                    marginBottom: 0,
                  }}
                >
                  <input
                    id={`settings-hitl-${opt.value}`}
                    type="radio"
                    name="hitl-level"
                    value={opt.value}
                    checked={selected}
                    onChange={() => {
                      setHitlLevel(opt.value);
                      setDirty(true);
                    }}
                    style={{ marginTop: 3 }}
                  />
                  <div>
                    <div style={{ fontWeight: 600, fontSize: 13 }}>{opt.title}</div>
                    <div style={{ fontSize: 12, color: "var(--muted)", marginTop: 2 }}>
                      {opt.desc}
                    </div>
                  </div>
                </label>
              );
            })}
          </div>
        </div>

        <div style={{ display: "flex", gap: 10, marginTop: 14 }}>
          <button className="primary" disabled={saving} onClick={() => void handleSave()}>
            {saving ? "Đang lưu..." : "Lưu cài đặt"}
          </button>
          <button disabled={saving} onClick={() => void handlePing()}>
            Kiểm tra kết nối LLM
          </button>
        </div>
      </div>
    </div>
  );
}
