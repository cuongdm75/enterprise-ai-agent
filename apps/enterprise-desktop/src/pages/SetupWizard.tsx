import { useEffect, useState } from "react";
import { open } from "@tauri-apps/plugin-dialog";
import {
  api,
  AppStatusDto,
  CompleteSetupInput,
  ProviderMode,
  RoleId,
  RolePack,
} from "../api";
import LocalReadinessCard from "../components/LocalReadinessCard";

type WizardProviderOption =
  | "ollama_cloud"
  | "ollama_local"
  | "chatgpt_web"
  | "claude_web"
  | "gemini_web"
  | "openai"
  | "anthropic"
  | "gemini"
  | "scripted";

interface WizardProviderMeta {
  value: WizardProviderOption;
  label: string;
  baseUrl: string;
  model: string;
  isWebLlm?: boolean;
  needsApiKey?: boolean;
  keyLabel?: string;
  keyPlaceholder?: string;
}

const WIZARD_PROVIDERS: WizardProviderMeta[] = [
  {
    value: "ollama_cloud",
    label: "Ollama Cloud (Khuyên dùng — mặc định)",
    baseUrl: "https://ollama.com",
    model: "gpt-oss:120b",
    needsApiKey: true,
    keyLabel: "API Key (lưu an toàn vào OS Keychain)",
    keyPlaceholder: "Nhập OLLAMA_API_KEY (hoặc để trống nếu đã đặt biến môi trường)",
  },
  {
    value: "ollama_local",
    label: "Local Ollama (Chạy cục bộ)",
    baseUrl: "http://localhost:11434",
    model: "llama3.2",
    needsApiKey: false,
    keyLabel: "API Key (tùy chọn)",
    keyPlaceholder: "Không bắt buộc khi chạy Ollama cục bộ",
  },
  {
    value: "chatgpt_web",
    label: "Web LLM — ChatGPT Web ($0, không cần API Key)",
    baseUrl: "",
    model: "web/chatgpt-default",
    isWebLlm: true,
  },
  {
    value: "claude_web",
    label: "Web LLM — Claude Web ($0, không cần API Key)",
    baseUrl: "",
    model: "web/claude-default",
    isWebLlm: true,
  },
  {
    value: "gemini_web",
    label: "Web LLM — Gemini Web ($0, không cần API Key)",
    baseUrl: "",
    model: "web/gemini-default",
    isWebLlm: true,
  },
  {
    value: "openai",
    label: "OpenAI / Compatible API",
    baseUrl: "https://api.openai.com",
    model: "gpt-4o-mini",
    needsApiKey: true,
    keyLabel: "OpenAI API Key (lưu an toàn vào OS Keychain)",
    keyPlaceholder: "Nhập OPENAI_API_KEY...",
  },
  {
    value: "anthropic",
    label: "Anthropic (Claude API)",
    baseUrl: "https://api.anthropic.com",
    model: "claude-sonnet-4-20250514",
    needsApiKey: true,
    keyLabel: "Anthropic API Key (lưu an toàn vào OS Keychain)",
    keyPlaceholder: "Nhập ANTHROPIC_API_KEY...",
  },
  {
    value: "gemini",
    label: "Google Gemini API",
    baseUrl: "https://generativelanguage.googleapis.com",
    model: "gemini-2.5-flash",
    needsApiKey: true,
    keyLabel: "Gemini API Key (lưu an toàn vào OS Keychain)",
    keyPlaceholder: "Nhập GEMINI_API_KEY...",
  },
  {
    value: "scripted",
    label: "Scripted (Chạy thử Offline không cần API Key)",
    baseUrl: "http://localhost:11434",
    model: "scripted-m1",
    isWebLlm: false,
    needsApiKey: false,
  },
];

function getWizardProviderMeta(value: WizardProviderOption): WizardProviderMeta {
  return WIZARD_PROVIDERS.find((p) => p.value === value) ?? WIZARD_PROVIDERS[0];
}

const HEAVY_APPS = new Set(["cad", "solid", "photo", "vector", "fig", "film", "effect"]);
const APP_LABELS: Record<string, string> = {
  pdf: "PdfCraft",
  grid: "GridCraft",
  word: "WordCraft",
  mail: "MailCraft",
  deck: "DeckCraft",
  note: "NoteCraft",
  cad: "CADCraft",
  solid: "SolidCraft",
  photo: "PhotoCraft",
  vector: "VectorCraft",
  fig: "FigCraft",
  film: "FilmCraft",
  effect: "EffectCraft",
  skylark: "Skylark",
  zalo: "Zalo Lite",
};

function hasLocalBinary(app: AppStatusDto): boolean {
  return (
    app.status === "Ready" ||
    app.status === "Running" ||
    app.source === "local" ||
    app.source === "installed" ||
    app.releaseSource === "local"
  );
}

interface Props {
  onComplete: () => void;
}

export default function SetupWizard({ onComplete }: Props) {
  const [step, setStep] = useState<1 | 2 | 3 | 4>(1);
  const [roles, setRoles] = useState<RolePack[]>([]);
  const [selectedRoles, setSelectedRoles] = useState<RoleId[]>(["office"]);
  const [apps, setApps] = useState<AppStatusDto[]>([]);
  const [installingApps, setInstallingApps] = useState(false);

  const [provider, setProvider] = useState<WizardProviderOption>("ollama_cloud");
  const [baseUrl, setBaseUrl] = useState("https://ollama.com");
  const [model, setModel] = useState("gpt-oss:120b");
  const [apiKey, setApiKey] = useState("");
  const [pingResult, setPingResult] = useState<string | null>(null);
  const [pinging, setPinging] = useState(false);

  const [knowledgeDir, setKnowledgeDir] = useState("");
  const [appErrors, setAppErrors] = useState<Record<string, string>>({});
  const [submitting, setSubmitting] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    api.listRoles().then(setRoles).catch((e) => setError(String(e)));
  }, []);

  const toggleRole = (role: RoleId) => {
    setSelectedRoles((prev) =>
      prev.includes(role) ? prev.filter((r) => r !== role) : [...prev, role],
    );
  };

  const derivedAppNames = Array.from(
    new Set(
      roles
        .filter((r) => selectedRoles.includes(r.role))
        .flatMap((r) => r.apps),
    ),
  );

  const enterStep2 = async () => {
    setError(null);
    setAppErrors({});
    setStep(2);
    setInstallingApps(true);
    try {
      const current = await api.listApps();
      const errs: Record<string, string> = {};
      for (const appName of derivedAppNames) {
        const found = current.find((a) => a.name === appName);
        if (found && found.status === "NotInstalled" && !hasLocalBinary(found)) {
          try {
            await api.installApp(appName);
          } catch (e) {
            errs[appName] = String(e);
          }
        }
      }
      setAppErrors(errs);
      setApps(await api.listApps());
    } catch (e) {
      setError(String(e));
    } finally {
      setInstallingApps(false);
    }
  };

  const handlePickAppBinary = async (appName: string) => {
    const selected = await open({
      multiple: false,
      filters: [{ name: "Executable", extensions: ["exe", "bin", "sh", "bat", "cmd"] }],
    });
    if (typeof selected !== "string") return;
    setError(null);
    try {
      await api.installApp(appName, selected);
      setAppErrors((prev) => {
        const next = { ...prev };
        delete next[appName];
        return next;
      });
      setApps(await api.listApps());
    } catch (e) {
      setAppErrors((prev) => ({ ...prev, [appName]: String(e) }));
    }
  };

  const handleProviderChange = (p: WizardProviderOption) => {
    const meta = getWizardProviderMeta(p);
    setProvider(p);
    setPingResult(null);
    setError(null);
    setBaseUrl(meta.baseUrl);
    setModel(meta.model);
    if (meta.isWebLlm || p === "scripted") {
      setApiKey("");
    }
  };

  const handlePing = async () => {
    setPinging(true);
    setPingResult(null);
    setError(null);
    const meta = getWizardProviderMeta(provider);
    try {
      await api.saveSettings({
        provider: provider as ProviderMode,
        baseUrl,
        model,
        pollSecs: 60,
        apiKey:
          !meta.isWebLlm && provider !== "scripted" && apiKey.trim()
            ? apiKey.trim()
            : undefined,
      });
      const res = await api.llmPing();
      setPingResult(`Kết nối thành công (${res.model}): ${res.reply}`);
    } catch (e) {
      setError(`Kiểm tra kết nối thất bại: ${String(e)}`);
    } finally {
      setPinging(false);
    }
  };

  const handleBrowseKnowledge = async () => {
    const selected = await open({ directory: true, multiple: false });
    if (typeof selected === "string") {
      setKnowledgeDir(selected);
    }
  };

  const handleFinish = async () => {
    setSubmitting(true);
    setError(null);
    const meta = getWizardProviderMeta(provider);
    try {
      const input: CompleteSetupInput = {
        roles: selectedRoles,
        provider: provider as ProviderMode,
        baseUrl,
        model,
        apiKey:
          !meta.isWebLlm && provider !== "scripted" && apiKey.trim()
            ? apiKey.trim()
            : undefined,
        knowledgeDir: knowledgeDir.trim() ? knowledgeDir.trim() : undefined,
      };
      await api.completeSetup(input);
      onComplete();
    } catch (e) {
      setError(String(e));
    } finally {
      setSubmitting(false);
    }
  };

  return (
    <div className="wizard-wrap">
      <div className="wizard-card">
        <h1 style={{ marginTop: 0, marginBottom: 6 }}>
          Chào mừng đến với Enterprise AI Agent
        </h1>
        <p style={{ color: "var(--muted)", marginTop: 0 }}>
          Thiết lập nhanh theo vai trò công việc (chạy hoàn toàn trong user-space, không cần quyền Admin).
        </p>

        <div className="step-pills">
          <span className={`step-pill ${step === 1 ? "active" : ""}`}>1. Chọn vai trò</span>
          <span className={`step-pill ${step === 2 ? "active" : ""}`}>2. Craft Apps</span>
          <span className={`step-pill ${step === 3 ? "active" : ""}`}>3. Kết nối AI (LLM)</span>
          <span className={`step-pill ${step === 4 ? "active" : ""}`}>4. Tri thức nội bộ</span>
        </div>

        {error && (
          <div className="alert-box" style={{ marginBottom: 14 }}>
            {error}
          </div>
        )}

        {step === 1 && (
          <div>
            <h3>Chọn một hoặc nhiều vai trò công việc của bạn</h3>
            <div className="role-grid">
              {roles.map((r) => {
                const selected = selectedRoles.includes(r.role);
                return (
                  <div
                    key={r.role}
                    className={`role-card ${selected ? "selected" : ""}`}
                    onClick={() => toggleRole(r.role)}
                  >
                    <div style={{ fontWeight: 700, marginBottom: 4 }}>
                      {selected ? "☑ " : "☐ "}
                      {r.nameVi}
                    </div>
                    <div style={{ fontSize: 13, color: "var(--muted)", marginBottom: 8 }}>
                      {r.descriptionVi}
                    </div>
                    <div style={{ fontSize: 12, marginBottom: 4 }}>
                      <strong>Apps:</strong>{" "}
                      {r.apps.map((a) => APP_LABELS[a] ?? a).join(", ")}
                    </div>
                    <div style={{ fontSize: 12, marginBottom: 4 }}>
                      <strong>Flows mẫu:</strong>{" "}
                      {r.flows.length > 0 ? r.flows.join(", ") : "Tùy chỉnh"}
                    </div>
                    <div style={{ fontSize: 12, color: "var(--muted)" }}>
                      <strong>Knowledge:</strong>{" "}
                      {r.knowledgeTemplates.length > 0
                        ? r.knowledgeTemplates.join(", ")
                        : "-"}
                    </div>
                  </div>
                );
              })}
            </div>
            <div style={{ display: "flex", justifyContent: "flex-end", marginTop: 16 }}>
              <button
                className="primary"
                disabled={selectedRoles.length === 0}
                onClick={enterStep2}
              >
                Tiếp tục →
              </button>
            </div>
          </div>
        )}

        {step === 2 && (
          <div>
            <h3>Kiểm tra & kích hoạt Craft Apps theo vai trò</h3>
            {installingApps && <p>Đang kích hoạt các Craft Apps được hỗ trợ...</p>}
            <table className="table">
              <thead>
                <tr>
                  <th>Ứng dụng</th>
                  <th>Nguồn</th>
                  <th>Trạng thái</th>
                </tr>
              </thead>
              <tbody>
                {derivedAppNames.map((name) => {
                  const info = apps.find((a) => a.name === name);
                  const st = info?.status ?? "NotInstalled";
                  const isLocalDetected = info
                    ? info.source === "local" || info.releaseSource === "local"
                    : false;
                  const appErr = appErrors[name];
                  return (
                    <tr key={name}>
                      <td>
                        <strong>{info?.displayName ?? APP_LABELS[name] ?? name}</strong> ({name}){" "}
                        {HEAVY_APPS.has(name) && (
                          <span className="badge primary">CAD/Media · Timeout 120s</span>
                        )}
                        {appErr && (
                          <div style={{ fontSize: 11, color: "var(--danger)", marginTop: 2 }}>
                            {appErr}
                          </div>
                        )}
                      </td>
                      <td>{isLocalDetected ? "Đã cài trên máy" : (info?.source ?? "none")}</td>
                      <td>
                        <div style={{ display: "flex", gap: 6, alignItems: "center", flexWrap: "wrap" }}>
                          {st === "Ready" || st === "Running" ? (
                            <span className="badge ok">
                              {isLocalDetected ? `Dùng bản trên máy (${st})` : `Sẵn sàng (${st})`}
                            </span>
                          ) : (
                            <>
                              <span className="badge warn">
                                {isLocalDetected ? "Phát hiện bản cục bộ" : st}
                              </span>
                              <button
                                type="button"
                                style={{ padding: "2px 8px", fontSize: 11 }}
                                onClick={() => void handlePickAppBinary(name)}
                              >
                                Chọn .exe...
                              </button>
                            </>
                          )}
                        </div>
                      </td>
                    </tr>
                  );
                })}
              </tbody>
            </table>
            <div style={{ display: "flex", justifyContent: "space-between", marginTop: 18 }}>
              <button onClick={() => setStep(1)}>← Quay lại</button>
              <button className="primary" onClick={() => setStep(3)}>
                Tiếp tục →
              </button>
            </div>
          </div>
        )}

        {step === 3 && (() => {
          const activeMeta = getWizardProviderMeta(provider);
          return (
          <div>
            <h3>Chọn nhà cung cấp AI (LLM)</h3>
            <div style={{ marginBottom: 14 }}>
              <LocalReadinessCard compact />
            </div>
            <div className="form-field">
              <label htmlFor="wizard-provider-select">Chế độ</label>
              <select
                id="wizard-provider-select"
                value={provider}
                onChange={(e) =>
                  handleProviderChange(e.target.value as WizardProviderOption)
                }
              >
                {WIZARD_PROVIDERS.map((opt) => (
                  <option key={opt.value} value={opt.value}>
                    {opt.label}
                  </option>
                ))}
              </select>
            </div>

            {activeMeta.isWebLlm ? (
              <div className="warn-box" style={{ fontSize: 13, marginBottom: 12 }}>
                <strong>Web LLM ($0)</strong> không yêu cầu API Key hay cài Ollama. Sau khi hoàn tất
                thiết lập, bạn có thể đăng nhập tài khoản web tại mục{" "}
                <em>Cài đặt → Tài khoản Web</em> để sử dụng <code>{activeMeta.model}</code>.
              </div>
            ) : (
              <>
                <div className="form-field">
                  <label htmlFor="wizard-endpoint-input">Endpoint URL</label>
                  <input
                    id="wizard-endpoint-input"
                    type="text"
                    value={baseUrl}
                    onChange={(e) => setBaseUrl(e.target.value)}
                  />
                </div>
                <div className="form-field">
                  <label htmlFor="wizard-model-input">Model</label>
                  <input
                    id="wizard-model-input"
                    type="text"
                    value={model}
                    onChange={(e) => setModel(e.target.value)}
                  />
                </div>
                {provider !== "scripted" && (
                  <div className="form-field">
                    <label htmlFor="wizard-apikey-input">
                      {activeMeta.keyLabel ?? "API Key (tùy chọn)"}
                    </label>
                    <input
                      id="wizard-apikey-input"
                      type="password"
                      placeholder={
                        activeMeta.keyPlaceholder ??
                        "Nhập API Key (lưu an toàn trong OS Keychain)"
                      }
                      value={apiKey}
                      onChange={(e) => setApiKey(e.target.value)}
                    />
                  </div>
                )}
              </>
            )}

            <div style={{ display: "flex", gap: 10, alignItems: "center", marginTop: 10 }}>
              <button onClick={handlePing} disabled={pinging}>
                {pinging ? "Đang kiểm tra..." : "Kiểm tra kết nối"}
              </button>
              {pingResult && <span className="badge ok">{pingResult}</span>}
            </div>

            <div style={{ display: "flex", justifyContent: "space-between", marginTop: 18 }}>
              <button onClick={() => setStep(2)}>← Quay lại</button>
              <button className="primary" onClick={() => setStep(4)}>
                Tiếp tục →
              </button>
            </div>
          </div>
          );
        })()}

        {step === 4 && (
          <div>
            <h3>Gắn thư mục Tri thức Doanh nghiệp (Source of Knowledge) — tùy chọn</h3>
            <p style={{ color: "var(--muted)" }}>
              Chọn thư mục chứa SOP, Ma trận phân công, Quy trình báo giá (.md / .txt) để AI trích dẫn khi làm việc.
            </p>
            <div style={{ display: "flex", gap: 8, marginBottom: 14 }}>
              <input
                type="text"
                placeholder="VD: D:\enterprise-ai-agent\samples\kb"
                value={knowledgeDir}
                onChange={(e) => setKnowledgeDir(e.target.value)}
              />
              <button onClick={handleBrowseKnowledge}>Chọn thư mục...</button>
            </div>
            <div style={{ display: "flex", justifyContent: "space-between", marginTop: 18 }}>
              <button onClick={() => setStep(3)}>← Quay lại</button>
              <button className="primary" disabled={submitting} onClick={handleFinish}>
                {submitting ? "Đang hoàn tất..." : "Hoàn tất cài đặt"}
              </button>
            </div>
          </div>
        )}
      </div>
    </div>
  );
}
