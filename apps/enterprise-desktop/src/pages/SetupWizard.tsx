import { useEffect, useState } from "react";
import { open } from "@tauri-apps/plugin-dialog";
import { api, AppStatusDto, CompleteSetupInput, RoleId, RolePack } from "../api";
import LocalReadinessCard from "../components/LocalReadinessCard";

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

interface Props {
  onComplete: () => void;
}

export default function SetupWizard({ onComplete }: Props) {
  const [step, setStep] = useState<1 | 2 | 3 | 4>(1);
  const [roles, setRoles] = useState<RolePack[]>([]);
  const [selectedRoles, setSelectedRoles] = useState<RoleId[]>(["office"]);
  const [apps, setApps] = useState<AppStatusDto[]>([]);
  const [installingApps, setInstallingApps] = useState(false);

  const [provider, setProvider] = useState<"ollama_cloud" | "ollama_local" | "scripted">(
    "ollama_cloud",
  );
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
        if (found && found.status === "NotInstalled") {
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

  const handleProviderChange = (p: "ollama_cloud" | "ollama_local" | "scripted") => {
    setProvider(p);
    setPingResult(null);
    if (p === "ollama_cloud") {
      setBaseUrl("https://ollama.com");
      setModel("gpt-oss:120b");
    } else if (p === "ollama_local") {
      setBaseUrl("http://localhost:11434");
      setModel("llama3.2");
    } else {
      setBaseUrl("http://localhost:11434");
      setModel("scripted-m1");
    }
  };

  const handlePing = async () => {
    setPinging(true);
    setPingResult(null);
    setError(null);
    try {
      await api.saveSettings({
        provider,
        baseUrl,
        model,
        pollSecs: 60,
        apiKey: apiKey.trim() ? apiKey.trim() : undefined,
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
    try {
      const input: CompleteSetupInput = {
        roles: selectedRoles,
        provider,
        baseUrl,
        model,
        apiKey: apiKey.trim() ? apiKey.trim() : undefined,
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
                      <td>{info?.source ?? "none"}</td>
                      <td>
                        <div style={{ display: "flex", gap: 6, alignItems: "center", flexWrap: "wrap" }}>
                          {st === "Ready" || st === "Running" ? (
                            <span className="badge ok">Sẵn sàng ({st})</span>
                          ) : (
                            <>
                              <span className="badge warn">{st}</span>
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

        {step === 3 && (
          <div>
            <h3>Chọn nhà cung cấp AI (LLM)</h3>
            <div style={{ marginBottom: 14 }}>
              <LocalReadinessCard compact />
            </div>
            <div className="form-field">
              <label>Chế độ</label>
              <select
                value={provider}
                onChange={(e) =>
                  handleProviderChange(
                    e.target.value as "ollama_cloud" | "ollama_local" | "scripted",
                  )
                }
              >
                <option value="ollama_cloud">Ollama Cloud (Khuyên dùng — mặc định)</option>
                <option value="ollama_local">Local Ollama (Chạy cục bộ)</option>
                <option value="scripted">Scripted (Chạy thử Offline không cần API Key)</option>
              </select>
            </div>

            <>
                <div className="form-field">
                  <label>Endpoint URL</label>
                  <input
                    type="text"
                    value={baseUrl}
                    onChange={(e) => setBaseUrl(e.target.value)}
                  />
                </div>
                <div className="form-field">
                  <label>Model</label>
                  <input
                    type="text"
                    value={model}
                    onChange={(e) => setModel(e.target.value)}
                  />
                </div>
                <div className="form-field">
                  <label>
                    API Key {provider === "ollama_cloud" ? "(lưu an toàn vào OS Keychain)" : "(tùy chọn)"}
                  </label>
                  <input
                    type="password"
                    placeholder="Nhập OLLAMA_API_KEY (hoặc để trống nếu đã đặt biến môi trường)"
                    value={apiKey}
                    onChange={(e) => setApiKey(e.target.value)}
                  />
                </div>
            </>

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
        )}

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
