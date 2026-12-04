import { useEffect, useState } from "react";
import { open } from "@tauri-apps/plugin-dialog";
import { api, AppStatusDto } from "../api";

export default function AppManager() {
  const [apps, setApps] = useState<AppStatusDto[]>([]);
  const [busy, setBusy] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  const load = async () => {
    try {
      setApps(await api.listApps());
    } catch (e) {
      setError(String(e));
    }
  };

  useEffect(() => {
    load();
  }, []);

  const handleInstall = async (appName: string) => {
    setBusy(appName);
    setError(null);
    try {
      await api.installApp(appName);
      await load();
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(null);
    }
  };

  const handleInstallManifest = async (appName: string) => {
    const selected = await open({
      multiple: false,
      filters: [{ name: "Manifest", extensions: ["toml", "json"] }],
    });
    if (typeof selected !== "string") return;
    setBusy(appName);
    setError(null);
    try {
      await api.installApp(appName, selected);
      await load();
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(null);
    }
  };

  return (
    <div>
      <div className="page-header">
        <h1>Craft App Manager (User-Space)</h1>
        <button onClick={load}>Làm mới</button>
      </div>

      {error && (
        <div className="alert-box" style={{ marginBottom: 12 }}>
          {error}
        </div>
      )}

      <div className="card">
        <table className="table">
          <thead>
            <tr>
              <th>Ứng dụng</th>
              <th>Vai trò</th>
              <th>Nguồn</th>
              <th>Phiên bản</th>
              <th>Trạng thái</th>
              <th>Thao tác</th>
            </tr>
          </thead>
          <tbody>
            {apps.map((a) => (
              <tr key={a.name}>
                <td>
                  <strong>{a.displayName}</strong> <code>({a.name})</code>
                </td>
                <td>{a.inRoles ? <span className="badge primary">Trong vai trò</span> : "-"}</td>
                <td>{a.source}</td>
                <td>{a.version ?? "-"}</td>
                <td>
                  {a.status === "Ready" || a.status === "Running" ? (
                    <span className="badge ok">{a.status}</span>
                  ) : a.status === "NotAvailable" ? (
                    <span className="badge">Sắp hỗ trợ</span>
                  ) : (
                    <span className="badge warn">{a.status}</span>
                  )}
                </td>
                <td>
                  <div style={{ display: "flex", gap: 6 }}>
                    {a.status !== "NotAvailable" && (
                      <button
                        disabled={busy === a.name}
                        onClick={() => handleInstall(a.name)}
                      >
                        {busy === a.name ? "Đang cài..." : "Kích hoạt"}
                      </button>
                    )}
                    <button
                      disabled={busy === a.name}
                      onClick={() => handleInstallManifest(a.name)}
                    >
                      Cài từ manifest
                    </button>
                  </div>
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      </div>
    </div>
  );
}
