import { useEffect, useState } from "react";
import {
  api,
  BusinessMcpDto,
  BusinessMcpToolDto,
  McpAuthKind,
  McpTransportKind,
  PermissionTier,
} from "../api";

export default function BusinessMcps() {
  const [servers, setServers] = useState<BusinessMcpDto[]>([]);
  const [toolsByServer, setToolsByServer] = useState<Record<string, BusinessMcpToolDto[]>>({});
  const [showForm, setShowForm] = useState(false);

  const [id, setId] = useState("");
  const [displayName, setDisplayName] = useState("");
  const [transport, setTransport] = useState<McpTransportKind>("streamable_http");
  const [url, setUrl] = useState("http://127.0.0.1:8765/mcp");
  const [command, setCommand] = useState("");
  const [authKind, setAuthKind] = useState<McpAuthKind>("bearer");
  const [authHeader, setAuthHeader] = useState("X-API-Key");
  const [secret, setSecret] = useState("");
  const [enabled, setEnabled] = useState(true);

  const [busy, setBusy] = useState<string | null>(null);
  const [msg, setMsg] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  const refresh = async () => {
    try {
      setServers(await api.listBusinessMcps());
    } catch (e) {
      setError(String(e));
    }
  };

  useEffect(() => {
    refresh();
  }, []);

  const handleSave = async () => {
    if (!id.trim()) {
      setError("Vui lòng nhập Server ID (vd: jira, erp, crm).");
      return;
    }
    setError(null);
    setMsg(null);
    try {
      await api.saveBusinessMcp({
        id: id.trim(),
        displayName: displayName.trim() || id.trim(),
        transport,
        url: transport === "stdio" ? undefined : url.trim(),
        command: transport === "stdio" ? command.trim() : undefined,
        authKind,
        authHeader: authKind === "api_key" ? authHeader.trim() : undefined,
        secret: secret.trim() ? secret.trim() : undefined,
        enabled,
      });
      setShowForm(false);
      setSecret("");
      setMsg(`Đã lưu kết nối Business MCP "${id.trim()}" (Secret lưu an toàn trong OS Keychain).`);
      await refresh();
    } catch (e) {
      setError(String(e));
    }
  };

  const handleStartDemo = async () => {
    setError(null);
    setMsg(null);
    setBusy("Đang khởi chạy Mock Jira MCP (Streamable HTTP + Bearer Auth)...");
    try {
      const dto = await api.startDemoBusinessMcp();
      await refresh();
      const tools = await api.testBusinessMcp(dto.id);
      setToolsByServer((prev) => ({ ...prev, [dto.id]: tools }));
      setMsg(
        `Đã kết nối Jira Demo tại ${dto.url} và quét được ${tools.length} tools (write tools tự động chặn duyệt Tier 3).`,
      );
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(null);
    }
  };

  const handleDiscover = async (serverId: string) => {
    setError(null);
    setMsg(null);
    setBusy(`Đang kết nối & quét tools từ ${serverId}...`);
    try {
      const tools = await api.testBusinessMcp(serverId);
      setToolsByServer((prev) => ({ ...prev, [serverId]: tools }));
      setMsg(`Quét thành công ${tools.length} tool từ "${serverId}".`);
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(null);
    }
  };

  const handleDelete = async (serverId: string) => {
    setError(null);
    try {
      await api.deleteBusinessMcp(serverId);
      setToolsByServer((prev) => {
        const copy = { ...prev };
        delete copy[serverId];
        return copy;
      });
      await refresh();
    } catch (e) {
      setError(String(e));
    }
  };

  const handleSetTier = async (serverId: string, fullName: string, tier: PermissionTier) => {
    setError(null);
    try {
      await api.setToolPolicy(fullName, tier);
      setToolsByServer((prev) => ({
        ...prev,
        [serverId]: (prev[serverId] ?? []).map((t) =>
          t.fullName === fullName ? { ...t, tier } : t,
        ),
      }));
    } catch (e) {
      setError(String(e));
    }
  };

  return (
    <div>
      <div className="page-header">
        <h1>External Business MCPs (ERP / CRM / Jira)</h1>
        <div className="toolbar">
          <button onClick={handleStartDemo}>Khởi chạy Mock Jira MCP (Demo)</button>
          <button className="primary" onClick={() => setShowForm((v) => !v)}>
            {showForm ? "Đóng biểu mẫu" : "+ Thêm Business MCP"}
          </button>
        </div>
      </div>

      {busy && (
        <div className="warn-box" style={{ marginBottom: 12 }}>
          {busy}
        </div>
      )}
      {msg && (
        <div className="warn-box" style={{ marginBottom: 12 }}>
          {msg}
        </div>
      )}
      {error && (
        <div className="alert-box" style={{ marginBottom: 12 }}>
          {error}
        </div>
      )}

      {showForm && (
        <div className="card" style={{ marginBottom: 16 }}>
          <div className="section-title">Cấu hình kết nối Business MCP mới</div>
          <div className="role-grid">
            <div className="form-field">
              <label>Server ID (viết liền không dấu)</label>
              <input
                type="text"
                placeholder="vd: jira, erp, sap"
                value={id}
                onChange={(e) => setId(e.target.value)}
              />
            </div>
            <div className="form-field">
              <label>Tên hiển thị</label>
              <input
                type="text"
                placeholder="vd: Jira Cloud Nội bộ"
                value={displayName}
                onChange={(e) => setDisplayName(e.target.value)}
              />
            </div>
            <div className="form-field">
              <label>Giao thức (Transport)</label>
              <select
                value={transport}
                onChange={(e) => setTransport(e.target.value as McpTransportKind)}
              >
                <option value="streamable_http">Streamable HTTP</option>
                <option value="sse">HTTP SSE</option>
                <option value="stdio">Local stdio</option>
              </select>
            </div>
            {transport === "stdio" ? (
              <div className="form-field">
                <label>Lệnh thực thi (Command)</label>
                <input
                  type="text"
                  placeholder="vd: C:\\path\\to\\biz-mcp.exe"
                  value={command}
                  onChange={(e) => setCommand(e.target.value)}
                />
              </div>
            ) : (
              <div className="form-field">
                <label>Endpoint URL</label>
                <input
                  type="text"
                  placeholder="https://erp.company.vn/mcp"
                  value={url}
                  onChange={(e) => setUrl(e.target.value)}
                />
              </div>
            )}
            <div className="form-field">
              <label>Xác thực (Authentication)</label>
              <select
                value={authKind}
                onChange={(e) => setAuthKind(e.target.value as McpAuthKind)}
              >
                <option value="none">Không cần (None)</option>
                <option value="bearer">Bearer Token</option>
                <option value="api_key">API Key Header</option>
                <option value="o_auth2_pkce">OAuth 2.0 PKCE Token</option>
              </select>
            </div>
            {authKind === "api_key" && (
              <div className="form-field">
                <label>Tên HTTP Header</label>
                <input
                  type="text"
                  value={authHeader}
                  onChange={(e) => setAuthHeader(e.target.value)}
                />
              </div>
            )}
            {authKind !== "none" && (
              <div className="form-field">
                <label>API Key / Token (Lưu vào OS Keychain)</label>
                <input
                  type="password"
                  placeholder="Nhập token xác thực..."
                  value={secret}
                  onChange={(e) => setSecret(e.target.value)}
                />
              </div>
            )}
          </div>
          <div style={{ display: "flex", justifyContent: "space-between", alignItems: "center" }}>
            <label style={{ display: "flex", gap: 8, alignItems: "center" }}>
              <input
                type="checkbox"
                checked={enabled}
                onChange={(e) => setEnabled(e.target.checked)}
              />
              Kích hoạt kết nối ngay
            </label>
            <button className="primary" onClick={handleSave}>
              Lưu Business MCP
            </button>
          </div>
        </div>
      )}

      {servers.length === 0 ? (
        <div className="card" style={{ color: "var(--muted)" }}>
          Chưa có kết nối Business MCP nào. Hãy bấm{" "}
          <strong>Khởi chạy Mock Jira MCP (Demo)</strong> hoặc{" "}
          <strong>+ Thêm Business MCP</strong> để bắt đầu.
        </div>
      ) : (
        servers.map((srv) => {
          const tools = toolsByServer[srv.id] ?? [];
          return (
            <div key={srv.id} className="card" style={{ marginBottom: 14 }}>
              <div
                style={{
                  display: "flex",
                  justifyContent: "space-between",
                  alignItems: "center",
                  gap: 12,
                  flexWrap: "wrap",
                }}
              >
                <div>
                  <strong style={{ fontSize: 15 }}>{srv.displayName}</strong>{" "}
                  <span className="badge primary">{srv.transport}</span>{" "}
                  <span className={`badge ${srv.hasSecret ? "ok" : ""}`}>
                    {srv.authKind} {srv.hasSecret ? "• Keychain OK" : ""}
                  </span>
                  <div style={{ fontSize: 12, color: "var(--muted)", marginTop: 4 }}>
                    ID: <code>{srv.id}</code> • {srv.url ?? srv.command}
                  </div>
                </div>
                <div className="toolbar">
                  <button className="primary" onClick={() => handleDiscover(srv.id)}>
                    Kiểm tra & Quét Tools
                  </button>
                  <button className="danger" onClick={() => handleDelete(srv.id)}>
                    Xóa
                  </button>
                </div>
              </div>

              {tools.length > 0 && (
                <table className="table" style={{ marginTop: 12 }}>
                  <thead>
                    <tr>
                      <th>Tool</th>
                      <th>Mô tả</th>
                      <th>Chính sách quyền (Policy)</th>
                    </tr>
                  </thead>
                  <tbody>
                    {tools.map((t) => (
                      <tr key={t.fullName}>
                        <td>
                          <code>{t.fullName}</code>
                        </td>
                        <td>{t.description}</td>
                        <td>
                          <div className="policy-seg">
                            <button
                              className={t.tier === "ReadOnly" ? "active ok" : ""}
                              onClick={() => handleSetTier(srv.id, t.fullName, "ReadOnly")}
                            >
                              ReadOnly
                            </button>
                            <button
                              className={t.tier === "ExternalSideEffect" ? "active warn" : ""}
                              onClick={() =>
                                handleSetTier(srv.id, t.fullName, "ExternalSideEffect")
                              }
                            >
                              Duyệt Tier 3
                            </button>
                            <button
                              className={t.tier === "Disabled" ? "active danger" : ""}
                              onClick={() => handleSetTier(srv.id, t.fullName, "Disabled")}
                            >
                              Tắt
                            </button>
                          </div>
                        </td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              )}
            </div>
          );
        })
      )}
    </div>
  );
}
