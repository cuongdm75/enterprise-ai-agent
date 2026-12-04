import { useEffect, useState } from "react";
import { api, RoleId, RolePack } from "../api";

export default function Settings() {
  const [provider, setProvider] = useState<"ollama_cloud" | "ollama_local" | "scripted">(
    "ollama_cloud",
  );
  const [baseUrl, setBaseUrl] = useState("https://ollama.com");
  const [model, setModel] = useState("gpt-oss:120b");
  const [pollSecs, setPollSecs] = useState(60);
  const [apiKey, setApiKey] = useState("");
  const [hasApiKey, setHasApiKey] = useState(false);
  const [roles, setRoles] = useState<RolePack[]>([]);
  const [selectedRoles, setSelectedRoles] = useState<RoleId[]>([]);
  const [statusMsg, setStatusMsg] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    Promise.all([api.getSettings(), api.listRoles()])
      .then(([s, r]) => {
        setProvider(s.providerMode);
        setBaseUrl(s.baseUrl);
        setModel(s.model);
        setPollSecs(s.pollSecs);
        setHasApiKey(s.hasApiKey);
        setSelectedRoles(s.roles);
        setRoles(r);
      })
      .catch((e) => setError(String(e)));
  }, []);

  const handleSave = async () => {
    setError(null);
    setStatusMsg(null);
    try {
      const updated = await api.saveSettings({
        provider,
        baseUrl,
        model,
        pollSecs: Number(pollSecs) || 0,
        apiKey: apiKey.trim() ? apiKey.trim() : undefined,
        roles: selectedRoles,
      });
      setHasApiKey(updated.hasApiKey);
      setApiKey("");
      setStatusMsg("Đã lưu cấu hình.");
    } catch (e) {
      setError(String(e));
    }
  };

  const handlePing = async () => {
    setError(null);
    setStatusMsg(null);
    try {
      await handleSave();
      const res = await api.llmPing();
      setStatusMsg(`Ping thành công (${res.model}): ${res.reply}`);
    } catch (e) {
      setError(`Ping thất bại: ${String(e)}`);
    }
  };

  const toggleRole = (r: RoleId) => {
    setSelectedRoles((prev) =>
      prev.includes(r) ? prev.filter((x) => x !== r) : [...prev, r],
    );
  };

  return (
    <div>
      <div className="page-header">
        <h1>Cài đặt Hệ thống & LLM</h1>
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
            onChange={(e) =>
              setProvider(e.target.value as "ollama_cloud" | "ollama_local" | "scripted")
            }
          >
            <option value="ollama_cloud">Ollama Cloud</option>
            <option value="ollama_local">Local Ollama</option>
            <option value="scripted">Offline Demo (Scripted)</option>
          </select>
        </div>

        <div className="form-field">
          <label>Endpoint URL</label>
          <input type="text" value={baseUrl} onChange={(e) => setBaseUrl(e.target.value)} />
        </div>

        <div className="form-field">
          <label>Model</label>
          <input type="text" value={model} onChange={(e) => setModel(e.target.value)} />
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
            onChange={(e) => setApiKey(e.target.value)}
          />
        </div>

        <div className="form-field">
          <label>Chu kỳ kiểm tra MailCraft tự động (giây, 0 = tắt)</label>
          <input
            type="number"
            min={0}
            value={pollSecs}
            onChange={(e) => setPollSecs(Number(e.target.value))}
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

        <div style={{ display: "flex", gap: 10, marginTop: 14 }}>
          <button className="primary" onClick={handleSave}>
            Lưu cài đặt
          </button>
          <button onClick={handlePing}>Kiểm tra kết nối LLM</button>
        </div>
      </div>
    </div>
  );
}
