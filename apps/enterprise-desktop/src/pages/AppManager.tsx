import { useCallback, useEffect, useMemo, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { open } from "@tauri-apps/plugin-dialog";
import {
  api,
  AppIndexUpdatedEvent,
  AppsUpdateEvent,
  AppStatusDto,
  SetupStateDto,
} from "../api";
import { CraftAppIcon } from "../components/Icons";
import { getAppToneClass } from "../components/Sidebar";
import { ARTCRAFT_APPS } from "../utils/artifacts";
import { confirmAction } from "../utils/dialog";

function sourceLabel(app: AppStatusDto): string {
  switch (app.releaseSource) {
    case "fork":
      return "Fork cá nhân";
    case "upstream":
      if (app.repo?.toLowerCase().startsWith("ctdoteam1110/")) {
        return "Upstream chính thức";
      }
      return "ArtCraft Official";
    case "manifest":
      return "Manifest";
    case "local":
      return app.source === "local" ? "Đã cài trên máy" : "Binary cục bộ";
    default:
      break;
  }
  switch (app.source) {
    case "installed":
      return "Binary cục bộ";
    case "local":
      return "Đã cài trên máy";
    case "configured":
      return "Cấu hình MCP";
    case "manifest":
      return "Manifest";
    default:
      return app.source;
  }
}

function formatVersionDisplay(app: AppStatusDto): string {
  const isInstalled = app.status === "Ready" || app.status === "Running";
  if (isInstalled) {
    const cur = app.version ? `v${app.version.replace(/^v/, "")}` : "-";
    if (app.updateAvailable && app.latestVersion) {
      const latest = `v${app.latestVersion.replace(/^v/, "")}`;
      return `${cur} -> ${latest}`;
    }
    return cur;
  }
  if (app.latestVersion) {
    return `Mới nhất: v${app.latestVersion.replace(/^v/, "")}`;
  }
  return app.version ? `v${app.version.replace(/^v/, "")}` : "-";
}

export interface AppManagerProps {
  embedded?: boolean;
  onAppsChanged?: () => void;
}

export default function AppManager({
  embedded = false,
  onAppsChanged,
}: AppManagerProps = {}) {
  const [apps, setApps] = useState<AppStatusDto[]>([]);
  const [settings, setSettings] = useState<SetupStateDto | null>(null);
  const [manifestUrl, setManifestUrl] = useState("");
  const [showAdvanced, setShowAdvanced] = useState(false);
  const [busy, setBusy] = useState<string | null>(null);
  const [bulkBusy, setBulkBusy] = useState(false);
  const [checkingUpdates, setCheckingUpdates] = useState(false);
  const [statusMsg, setStatusMsg] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  const load = useCallback(async () => {
    try {
      const [appList, cfg] = await Promise.all([api.listApps(), api.getSettings()]);
      setApps(appList);
      setSettings(cfg);
      setManifestUrl(cfg.manifestUrl ?? "");
    } catch (e) {
      setError(String(e));
    }
  }, []);

  useEffect(() => {
    void load();
  }, [load]);

  useEffect(() => {
    let active = true;
    const unlistenPromise = listen<AppsUpdateEvent>("apps-update-status", (event) => {
      if (!active) return;
      if (event.payload.phase === "completed" || event.payload.phase === "error") {
        void load();
      }
    });
    const unlistenIndexPromise = listen<AppIndexUpdatedEvent>(
      "app-index-updated",
      () => {
        if (!active) return;
        void load();
        onAppsChanged?.();
      },
    );
    return () => {
      active = false;
      void unlistenPromise.then((unlisten) => unlisten());
      void unlistenIndexPromise.then((unlisten) => unlisten());
    };
  }, [load, onAppsChanged]);

  const handleDirectInstall = async (appName: string) => {
    const existing = apps.find((a) => a.name === appName);
    const isLocal = existing?.source === "local" || existing?.releaseSource === "local";
    setBusy(appName);
    setError(null);
    setStatusMsg(null);
    try {
      const dto = await api.installApp(appName);
      await load();
      onAppsChanged?.();
      setStatusMsg(
        isLocal
          ? `Đã gắn bản trên máy cho ${dto.displayName} (${dto.version ?? "local"}).`
          : `Đã cài đặt và kích hoạt ${dto.displayName} (${dto.version ?? "local"}).`,
      );
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(null);
    }
  };

  const handleUpdateApp = async (appName: string) => {
    setBusy(appName);
    setError(null);
    setStatusMsg(null);
    try {
      const dto = await api.updateApp(appName);
      await load();
      onAppsChanged?.();
      setStatusMsg(
        `Đã cập nhật ${dto.displayName} lên ${dto.version ? `v${dto.version.replace(/^v/, "")}` : "bản mới nhất"}.`,
      );
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(null);
    }
  };

  const handleCheckUpdates = async () => {
    setCheckingUpdates(true);
    setError(null);
    setStatusMsg(null);
    try {
      const summary = await api.checkAppUpdates();
      await load();
      if (summary.available.length > 0) {
        const list = summary.available
          .map((u) => `${u.displayName} (${u.fromVersion ?? "?"} -> ${u.toVersion})`)
          .join(", ");
        setStatusMsg(
          `Đã kiểm tra ${summary.checked} ứng dụng: có ${summary.available.length} bản cập nhật mới (${list}).`,
        );
      } else {
        setStatusMsg(
          `Đã kiểm tra ${summary.checked} ứng dụng: ${summary.upToDate} ứng dụng đã cài đều ở phiên bản mới nhất.`,
        );
      }
      if (summary.failed.length > 0) {
        setError(
          `Không thể kiểm tra ${summary.failed.length} ứng dụng:\n${summary.failed
            .map((f) => `${f.app}: ${f.error}`)
            .join("\n")}`,
        );
      }
    } catch (e) {
      setError(String(e));
    } finally {
      setCheckingUpdates(false);
    }
  };

  const handleUpdateAllApps = async () => {
    setBulkBusy(true);
    setError(null);
    setStatusMsg(null);
    try {
      const summary = await api.updateAllApps();
      await load();
      if (summary.updated.length > 0) {
        onAppsChanged?.();
        const list = summary.updated
          .map((u) => `${u.displayName} -> v${u.toVersion}`)
          .join(", ");
        setStatusMsg(`Đã cập nhật ${summary.updated.length} ứng dụng (${list}).`);
      } else {
        setStatusMsg("Không có ứng dụng nào cần cập nhật.");
      }
      if (summary.failed.length > 0) {
        setError(
          `Lỗi khi cập nhật ${summary.failed.length} ứng dụng:\n${summary.failed
            .map((f) => `${f.app}: ${f.error}`)
            .join("\n")}`,
        );
      }
    } catch (e) {
      setError(String(e));
    } finally {
      setBulkBusy(false);
    }
  };

  const handleUninstall = async (appName: string) => {
    const confirmed = await confirmAction(
      `Bạn có chắc chắn muốn gỡ cài đặt "${appName}" khỏi máy không?`,
    );
    if (!confirmed) return;
    setBusy(appName);
    setError(null);
    setStatusMsg(null);
    try {
      await api.uninstallApp(appName);
      await load();
      onAppsChanged?.();
      setStatusMsg(`Đã gỡ cài đặt ${appName}.`);
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(null);
    }
  };

  const handleLaunchApp = async (app: AppStatusDto) => {
    setBusy(app.name);
    setError(null);
    setStatusMsg(null);
    try {
      const launchedName = await api.launchCraftApp(app.name);
      setStatusMsg(`Đã mở ${launchedName || app.displayName}.`);
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(null);
    }
  };

  const handlePickExecutable = async (appName: string) => {
    const selected = await open({
      multiple: false,
      filters: [{ name: "Executable", extensions: ["exe", "bin", "sh", "bat", "cmd"] }],
    });
    if (typeof selected !== "string") return;
    setBusy(appName);
    setError(null);
    setStatusMsg(null);
    try {
      const dto = await api.installApp(appName, selected);
      await load();
      onAppsChanged?.();
      setStatusMsg(`Đã gắn thực thi cục bộ cho ${dto.displayName}.`);
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(null);
    }
  };

  const handleInstallFromManifestFile = async (appName: string) => {
    const selected = await open({
      multiple: false,
      filters: [{ name: "Manifest", extensions: ["toml", "json"] }],
    });
    if (typeof selected !== "string") return;
    setBusy(appName);
    setError(null);
    setStatusMsg(null);
    try {
      const dto = await api.installApp(appName, selected);
      await load();
      onAppsChanged?.();
      setStatusMsg(`Đã cài ${dto.displayName} từ manifest.`);
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(null);
    }
  };

  const handleInstallRoleApps = async () => {
    const missing = apps.filter(
      (a) => a.inRoles && a.status !== "Ready" && a.status !== "Running",
    );
    if (missing.length === 0 || bulkBusy) return;
    setBulkBusy(true);
    setError(null);
    setStatusMsg(null);
    let okCount = 0;
    const failed: string[] = [];
    for (const app of missing) {
      setBusy(app.name);
      try {
        await api.installApp(app.name);
        okCount += 1;
      } catch (e) {
        failed.push(`${app.displayName}: ${String(e)}`);
      }
    }
    setBusy(null);
    setBulkBusy(false);
    await load();
    if (okCount > 0) {
      onAppsChanged?.();
      setStatusMsg(`Đã cài đặt ${okCount}/${missing.length} ứng dụng theo vai trò.`);
    }
    if (failed.length > 0) {
      setError(
        `Một số ứng dụng chưa cài được tự động (có thể chọn file .exe cục bộ):\n${failed.join("\n")}`,
      );
    }
  };

  const readiness = useMemo(() => {
    const total = apps.length;
    const ready = apps.filter((a) => a.status === "Ready" || a.status === "Running").length;
    const running = apps.filter((a) => a.status === "Running").length;
    const roleTotal = apps.filter((a) => a.inRoles).length;
    const roleReady = apps.filter(
      (a) => a.inRoles && (a.status === "Ready" || a.status === "Running"),
    ).length;
    const updatableCount = apps.filter(
      (a) => (a.status === "Ready" || a.status === "Running") && a.updateAvailable,
    ).length;
    return {
      total,
      ready,
      running,
      roleTotal,
      roleReady,
      missingRoleCount: roleTotal - roleReady,
      updatableCount,
    };
  }, [apps]);

  const handleSaveManifestUrl = async () => {
    if (!settings) return;
    setError(null);
    setStatusMsg(null);
    try {
      const updated = await api.saveSettings({
        provider: settings.providerMode,
        baseUrl: settings.baseUrl,
        model: settings.model,
        pollSecs: settings.pollSecs,
        manifestUrl: manifestUrl.trim(),
      });
      setSettings(updated);
      setStatusMsg("Đã lưu nguồn Manifest URL.");
    } catch (e) {
      setError(String(e));
    }
  };

  return (
    <div className={embedded ? "embedded-page" : undefined}>
      <div className="page-header">
        {embedded ? (
          <h2 style={{ margin: 0, fontSize: 17 }}>Quản lý Ứng dụng EAA (Craft & Ecosystem)</h2>
        ) : (
          <h1>Quản lý Ứng dụng EAA (User-Space)</h1>
        )}
        <div className="toolbar">
          <button
            disabled={checkingUpdates || bulkBusy || busy !== null}
            onClick={() => void handleCheckUpdates()}
          >
            {checkingUpdates ? "Đang kiểm tra..." : "Kiểm tra cập nhật"}
          </button>
          {readiness.updatableCount > 0 && (
            <button
              className="primary"
              disabled={bulkBusy || checkingUpdates || busy !== null}
              onClick={() => void handleUpdateAllApps()}
            >
              {bulkBusy
                ? "Đang cập nhật..."
                : `Cập nhật tất cả (${readiness.updatableCount})`}
            </button>
          )}
          {readiness.missingRoleCount > 0 && (
            <button
              className="primary"
              disabled={bulkBusy || checkingUpdates || busy !== null}
              onClick={() => void handleInstallRoleApps()}
            >
              {bulkBusy
                ? "Đang cài theo vai trò..."
                : `Cài ${readiness.missingRoleCount} app theo vai trò`}
            </button>
          )}
          <button onClick={() => setShowAdvanced((v) => !v)}>
            {showAdvanced ? "Ẩn nguồn Manifest" : "Cấu hình Manifest URL"}
          </button>
          <button onClick={() => void load()}>Làm mới</button>
        </div>
      </div>

      <div className="token-summary-bar" style={{ marginBottom: 12 }}>
        <div className="token-summary-group">
          <div className="token-summary-metric">
            <span>Hệ sinh thái EAA:</span>
            <strong>
              {readiness.ready}/{readiness.total} sẵn sàng
            </strong>
          </div>
          <div className="token-summary-metric">
            <span>Theo vai trò:</span>
            <strong>
              {readiness.roleReady}/{readiness.roleTotal}
            </strong>
          </div>
          <div className="token-summary-metric">
            <span>MCP đang chạy:</span>
            <strong>{readiness.running}</strong>
          </div>
        </div>
        <div style={{ fontSize: 12, color: "var(--muted)" }}>
          Có thể tự nhận diện <code>*-cli.exe</code> cục bộ hoặc chọn file <code>.exe</code> trực tiếp.
        </div>
      </div>

      {showAdvanced && (
        <div className="card" style={{ marginBottom: 12 }}>
          <div className="section-title">Nguồn Manifest mặc định (tùy chọn)</div>
          <p style={{ margin: "0 0 8px", fontSize: 12, color: "var(--muted)" }}>
            Để trống để dùng Manifest tích hợp sẵn hoặc tự động nhận diện bộ ArtCraft đã cài trên máy.
          </p>
          <div style={{ display: "flex", gap: 8 }}>
            <input
              type="text"
              placeholder="https://.../craft-manifest.toml hoặc file:///..."
              value={manifestUrl}
              onChange={(e) => setManifestUrl(e.target.value)}
            />
            <button className="primary" onClick={handleSaveManifestUrl}>
              Lưu URL
            </button>
          </div>
        </div>
      )}

      {statusMsg && (
        <div className="warn-box" style={{ marginBottom: 12 }}>
          {statusMsg}
        </div>
      )}
      {error && (
        <div className="alert-box" style={{ marginBottom: 12 }}>
          {error}
        </div>
      )}

      <div className="card">
        <table className="table app-manager-table">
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
            {apps.map((a) => {
              const isInstalled = a.status === "Ready" || a.status === "Running";
              const isLocalSource = a.source === "local" || a.releaseSource === "local";
              const meta = ARTCRAFT_APPS.find((item) => item.id === a.name);
              return (
                <tr key={a.name}>
                  <td>
                    <div style={{ display: "flex", alignItems: "center", gap: 8 }}>
                      <span
                        className={`app-icon-pill ${getAppToneClass(a.name)}`}
                        style={{ width: 26, height: 26 }}
                      >
                        <CraftAppIcon appId={a.name} size={14} />
                      </span>
                      <div>
                        <div>
                          <strong>{a.displayName}</strong>{" "}
                          <code className="app-manager-slug">({a.name})</code>
                        </div>
                        {meta && (
                          <div style={{ fontSize: 11, color: "var(--muted)" }}>
                            {meta.subtitle ? (
                              <>
                                App: <code>{meta.cliBinary}</code> • {meta.subtitle}
                              </>
                            ) : (
                              <>
                                CLI: <code>{meta.cliBinary}</code> •{" "}
                                {meta.extensions.slice(0, 4).join(", ")}
                              </>
                            )}
                          </div>
                        )}
                      </div>
                    </div>
                  </td>
                  <td>{a.inRoles ? <span className="badge primary">Trong vai trò</span> : "-"}</td>
                  <td>
                    <div>
                      <span
                        className={`badge ${
                          a.releaseSource === "fork"
                            ? "primary"
                            : a.source === "installed" || isLocalSource
                              ? "ok"
                              : ""
                        }`}
                      >
                        {sourceLabel(a)}
                      </span>
                    </div>
                    {a.repo && (
                      <div style={{ fontSize: 11, color: "var(--muted)", marginTop: 2 }}>
                        <code>{a.repo}</code>
                      </div>
                    )}
                  </td>
                  <td>
                    <span>{formatVersionDisplay(a)}</span>
                    {isInstalled && a.updateAvailable && (
                      <span className="badge warn" style={{ marginLeft: 6 }}>
                        Có bản mới
                      </span>
                    )}
                  </td>
                  <td>
                    {isInstalled ? (
                      <span className="badge ok">{a.status}</span>
                    ) : (
                      <span className="badge warn">{a.status}</span>
                    )}
                  </td>
                  <td className="app-manager-actions-cell">
                    <div className="app-manager-actions">
                      {isInstalled && a.updateAvailable ? (
                        <>
                          <button
                            className="primary"
                            disabled={busy === a.name || bulkBusy || checkingUpdates}
                            onClick={() => void handleUpdateApp(a.name)}
                          >
                            {busy === a.name ? "Đang cập nhật..." : "Cập nhật"}
                          </button>
                          {isLocalSource && (
                            <button
                              disabled={busy === a.name || bulkBusy || checkingUpdates}
                              onClick={() => void handleDirectInstall(a.name)}
                            >
                              {busy === a.name ? "Đang gắn..." : "Dùng bản trên máy"}
                            </button>
                          )}
                        </>
                      ) : isLocalSource ? (
                        <button
                          className={isInstalled ? "" : "primary"}
                          disabled={busy === a.name || bulkBusy || checkingUpdates}
                          onClick={() => void handleDirectInstall(a.name)}
                        >
                          {busy === a.name
                            ? "Đang gắn..."
                            : isInstalled
                              ? "Dùng bản trên máy"
                              : "Gắn bản đã cài"}
                        </button>
                      ) : (
                        <button
                          className={isInstalled ? "" : "primary"}
                          disabled={busy === a.name || bulkBusy || checkingUpdates}
                          onClick={() => void handleDirectInstall(a.name)}
                        >
                          {busy === a.name
                            ? "Đang cài..."
                            : isInstalled
                              ? "Cài lại"
                              : "Cài bản mới nhất"}
                        </button>
                      )}
                      <button
                        disabled={busy === a.name || bulkBusy || checkingUpdates}
                        onClick={() => handlePickExecutable(a.name)}
                      >
                        Chọn file .exe
                      </button>
                      {showAdvanced && (
                        <button
                          disabled={busy === a.name || bulkBusy || checkingUpdates}
                          onClick={() => handleInstallFromManifestFile(a.name)}
                        >
                          Từ manifest...
                        </button>
                      )}
                      {isInstalled && (
                        <button
                          disabled={busy === a.name || bulkBusy || checkingUpdates}
                          onClick={() => void handleLaunchApp(a)}
                        >
                          Mở
                        </button>
                      )}
                      {isInstalled && a.source !== "local" && (
                        <button
                          className="danger"
                          disabled={busy === a.name || bulkBusy || checkingUpdates}
                          onClick={() => handleUninstall(a.name)}
                        >
                          Gỡ
                        </button>
                      )}
                    </div>
                  </td>
                </tr>
              );
            })}
          </tbody>
        </table>
      </div>
    </div>
  );
}
