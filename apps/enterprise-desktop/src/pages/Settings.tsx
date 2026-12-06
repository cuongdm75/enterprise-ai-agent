import { useEffect, useState } from "react";
import { open } from "@tauri-apps/plugin-dialog";
import { api, RoleId, RolePack, VisionStatusDto } from "../api";

interface SettingsProps {
  onSaved?: () => void;
  onDirtyChange?: (dirty: boolean) => void;
}

type ProviderMode = "ollama_cloud" | "ollama_local" | "scripted";

export default function Settings({ onSaved, onDirtyChange }: SettingsProps) {
  const [provider, setProvider] = useState<ProviderMode>("ollama_cloud");
  const [baseUrl, setBaseUrl] = useState("https://ollama.com");
  const [model, setModel] = useState("gpt-oss:120b");
  const [visionModel, setVisionModel] = useState("");
  const [visionStatus, setVisionStatus] = useState<VisionStatusDto | null>(null);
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
  const [dirty, setDirty] = useState(false);
  const [saving, setSaving] = useState(false);
  const [statusMsg, setStatusMsg] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    onDirtyChange?.(dirty);
  }, [dirty, onDirtyChange]);

  useEffect(() => {
    Promise.all([api.getSettings(), api.listRoles()])
      .then(([s, r]) => {
        setProvider(s.providerMode);
        setBaseUrl(s.baseUrl);
        setModel(s.model);
        setVisionModel(s.visionModel ?? "");
        setPollSecs(s.pollSecs);
        setHasApiKey(s.hasApiKey);
        setSelectedRoles(s.roles);
        setAllowExternalRead(s.allowExternalRead);
        setAllowedReadDirs(s.allowedReadDirs ?? []);
        setWorkspacesDir(s.workspacesDir ?? "");
        setManifestUrl(s.manifestUrl ?? "");
        setAutoUpdateOnStartup(s.autoUpdateOnStartup ?? true);
        setRoles(r);
        setDirty(false);
        api.checkVisionStatus().then(setVisionStatus).catch(() => {});
      })
      .catch((e) => setError(String(e)));
  }, []);

  const handleProviderChange = (next: ProviderMode) => {
    setProvider(next);
    setDirty(true);
    if (next === "ollama_cloud") {
      if (!baseUrl.trim() || baseUrl.includes("localhost") || baseUrl.includes("127.0.0.1")) {
        setBaseUrl("https://ollama.com");
      }
      if (!model.trim() || model === "llama3.2") {
        setModel("gpt-oss:120b");
      }
    } else if (next === "ollama_local") {
      if (!baseUrl.trim() || baseUrl.includes("ollama.com")) {
        setBaseUrl("http://localhost:11434");
      }
      if (!model.trim() || model === "gpt-oss:120b") {
        setModel("llama3.2");
      }
    }
  };

  const handleSave = async (): Promise<boolean> => {
    setError(null);
    setStatusMsg(null);
    setSaving(true);
    try {
      const updated = await api.saveSettings({
        provider,
        baseUrl,
        model,
        visionModel: visionModel.trim(),
        pollSecs: Number(pollSecs) || 0,
        apiKey: apiKey.trim() ? apiKey.trim() : undefined,
        roles: selectedRoles,
        allowExternalRead,
        allowedReadDirs,
        workspacesDir: workspacesDir.trim(),
        manifestUrl: manifestUrl.trim(),
        autoUpdateOnStartup,
      });
      setProvider(updated.providerMode);
      setBaseUrl(updated.baseUrl);
      setModel(updated.model);
      setVisionModel(updated.visionModel ?? "");
      setHasApiKey(updated.hasApiKey);
      setAllowExternalRead(updated.allowExternalRead);
      setAllowedReadDirs(updated.allowedReadDirs);
      setWorkspacesDir(updated.workspacesDir);
      setManifestUrl(updated.manifestUrl ?? "");
      setAutoUpdateOnStartup(updated.autoUpdateOnStartup);
      setApiKey("");
      setDirty(false);
      setStatusMsg("Đã lưu cấu hình.");
      api.checkVisionStatus().then(setVisionStatus).catch(() => {});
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

  return (
    <div>
      <div className="page-header">
        <div style={{ display: "flex", alignItems: "center", gap: 10 }}>
          <h1>Cài đặt Hệ thống & LLM</h1>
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

      <div className="card" style={{ maxWidth: 680 }}>
        <div className="form-field">
          <label>Nhà cung cấp LLM</label>
          <select
            value={provider}
            onChange={(e) => handleProviderChange(e.target.value as ProviderMode)}
          >
            <option value="ollama_cloud">Ollama Cloud</option>
            <option value="ollama_local">Local Ollama</option>
            <option value="scripted">Scripted (Offline Test)</option>
          </select>
        </div>

        <div className="form-field">
          <label>Endpoint URL</label>
          <input
            type="text"
            value={baseUrl}
            onChange={(e) => {
              setBaseUrl(e.target.value);
              setDirty(true);
            }}
          />
        </div>

        <div className="form-field">
          <label>
            Model chính{" "}
            {visionStatus && (
              <span
                className={`badge ${visionStatus.effectiveVisionReady ? "ok" : "warn"}`}
                style={{ marginLeft: 6 }}
              >
                {visionStatus.effectiveVisionReady
                  ? "✅ Sẵn sàng đọc ảnh (Vision)"
                  : "⚠️ Chưa có Vision Model"}
              </span>
            )}
          </label>
          <input
            type="text"
            value={model}
            onChange={(e) => {
              setModel(e.target.value);
              setDirty(true);
            }}
          />
        </div>

        <div className="form-field">
          <label>Vision Model (đọc ảnh, bản vẽ PDF/CAD, Visual Verifier)</label>
          <input
            type="text"
            placeholder="Ví dụ: gemma4:31b (Ollama Cloud) — để trống nếu Model chính đã hỗ trợ Vision"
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
          {visionStatus && !visionStatus.effectiveVisionReady && (
            <div className="warn-box" style={{ marginTop: 8, fontSize: 12 }}>
              <strong>{visionStatus.warningVi}</strong>
              {visionStatus.guidanceVi && (
                <div style={{ marginTop: 4 }}>{visionStatus.guidanceVi}</div>
              )}
            </div>
          )}
        </div>

        <div className="form-field">
          <label>
            API Key (OS Keychain){" "}
            {hasApiKey ? (
              <span className="badge ok">Đã lưu trong Keychain</span>
            ) : (
              <span className="badge">Chưa lưu</span>
            )}
          </label>
          <input
            type="password"
            placeholder="Nhập key mới để cập nhật vào OS Keychain (để trống nếu giữ nguyên)"
            value={apiKey}
            onChange={(e) => {
              setApiKey(e.target.value);
              setDirty(true);
            }}
          />
        </div>

        <div className="form-field">
          <label>Thư mục Workspace mặc định (nơi lưu tệp kết quả của Agent)</label>
          <div style={{ display: "flex", gap: 8 }}>
            <input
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
          <label>ArtCraft Manifest URL (tùy chọn)</label>
          <input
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
          <label style={{ fontWeight: 400, display: "flex", gap: 8, alignItems: "center" }}>
            <input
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

        <div className="form-field">
          <label>Chu kỳ kiểm tra MailCraft tự động (giây, 0 = tắt)</label>
          <input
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
          <label>Vai trò hoạt động</label>
          <div style={{ display: "flex", gap: 12, flexWrap: "wrap" }}>
            {roles.map((r) => (
              <label key={r.role} style={{ fontWeight: 400, display: "flex", gap: 6 }}>
                <input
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
          <label>Quyền đọc tệp ngoài Sandbox (Read-Only)</label>
          <label
            style={{
              fontWeight: 400,
              display: "flex",
              gap: 8,
              alignItems: "center",
              marginBottom: 8,
            }}
          >
            <input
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
