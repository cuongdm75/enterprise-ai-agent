import { useCallback, useEffect, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import {
  api,
  WebAccountInfo,
  WebModelAlias,
  WebProviderId,
  WebProviderStatus,
} from "../api";

export interface WebProviderMeta {
  provider: WebProviderId;
  name: string;
  modelAlias: WebModelAlias;
  domain: string;
  plansLabel: string;
  accentColor: string;
  shortMark: string;
}

export const WEB_PROVIDER_LIST: WebProviderMeta[] = [
  {
    provider: "chatgpt_web",
    name: "ChatGPT",
    modelAlias: "web/chatgpt-default",
    domain: "chatgpt.com",
    plansLabel: "Free / Plus / Pro",
    accentColor: "#10a37f",
    shortMark: "GPT",
  },
  {
    provider: "claude_web",
    name: "Claude",
    modelAlias: "web/claude-default",
    domain: "claude.ai",
    plansLabel: "Free / Pro / Max",
    accentColor: "#d97706",
    shortMark: "CL",
  },
  {
    provider: "gemini_web",
    name: "Gemini",
    modelAlias: "web/gemini-default",
    domain: "gemini.google.com",
    plansLabel: "Free / Advanced",
    accentColor: "#2563eb",
    shortMark: "GM",
  },
];

export const DEFAULT_WEB_ACCOUNTS: WebAccountInfo[] = WEB_PROVIDER_LIST.map((m) => ({
  provider: m.provider,
  status: "disconnected",
  displayName: null,
  lastVerifiedAt: null,
  modelAlias: m.modelAlias,
}));

export function getWebProviderMeta(provider: WebProviderId): WebProviderMeta {
  return (
    WEB_PROVIDER_LIST.find((m) => m.provider === provider) ?? WEB_PROVIDER_LIST[0]
  );
}

export function getWebProviderByAlias(alias: string): WebProviderMeta | undefined {
  const norm = alias.trim().toLowerCase();
  if (norm.startsWith("web/chatgpt")) {
    return WEB_PROVIDER_LIST.find((m) => m.provider === "chatgpt_web");
  }
  if (norm.startsWith("web/claude")) {
    return WEB_PROVIDER_LIST.find((m) => m.provider === "claude_web");
  }
  if (norm.startsWith("web/gemini")) {
    return WEB_PROVIDER_LIST.find((m) => m.provider === "gemini_web");
  }
  return WEB_PROVIDER_LIST.find((m) => m.modelAlias === norm);
}

export function isWebRouteOrModel(idOrModel: string | null | undefined): boolean {
  if (!idOrModel) return false;
  const norm = idOrModel.trim().toLowerCase();
  return (
    norm.startsWith("web/") ||
    norm === "chatgpt_web" ||
    norm === "claude_web" ||
    norm === "gemini_web"
  );
}

export function mergeWebAccounts(incoming: WebAccountInfo[]): WebAccountInfo[] {
  const byProvider = new Map<WebProviderId, WebAccountInfo>();
  for (const item of DEFAULT_WEB_ACCOUNTS) {
    byProvider.set(item.provider, item);
  }
  for (const item of incoming) {
    if (byProvider.has(item.provider)) {
      byProvider.set(item.provider, item);
    }
  }
  return WEB_PROVIDER_LIST.map(
    (m) => byProvider.get(m.provider) ?? DEFAULT_WEB_ACCOUNTS[0],
  );
}

export function upsertWebAccount(
  current: WebAccountInfo[],
  updated: WebAccountInfo,
): WebAccountInfo[] {
  return mergeWebAccounts(
    current.some((a) => a.provider === updated.provider)
      ? current.map((a) => (a.provider === updated.provider ? updated : a))
      : [...current, updated],
  );
}

export function getWebStatusPresentation(status: WebProviderStatus): {
  label: string;
  className: string;
} {
  switch (status) {
    case "connected":
      return { label: "Đã kết nối", className: "web-status-connected" };
    case "logging_in":
      return { label: "Đang chờ đăng nhập...", className: "web-status-logging-in" };
    case "requires_attention":
      return { label: "Cần xác nhận lại", className: "web-status-attention" };
    case "disconnected":
    default:
      return { label: "Chưa kết nối", className: "web-status-disconnected" };
  }
}

function formatVerifiedAt(ts: number | null): string | null {
  if (!ts || !Number.isFinite(ts)) return null;
  const ms = ts > 1_000_000_000_000 ? ts : ts * 1000;
  const d = new Date(ms);
  if (Number.isNaN(d.getTime())) return null;
  return d.toLocaleString("vi-VN", {
    hour: "2-digit",
    minute: "2-digit",
    day: "2-digit",
    month: "2-digit",
  });
}

function formatAccountUrl(raw: string | null | undefined): string | null {
  if (!raw) return null;
  const trimmed = raw.trim();
  if (!trimmed) return null;
  try {
    const parsed = new URL(trimmed);
    const path = parsed.pathname && parsed.pathname !== "/" ? parsed.pathname : "";
    return path || parsed.host;
  } catch {
    return trimmed;
  }
}

interface WebAccountsPanelProps {
  onAccountsChange?: (accounts: WebAccountInfo[]) => void;
}

export default function WebAccountsPanel({
  onAccountsChange,
}: WebAccountsPanelProps) {
  const [accounts, setAccounts] = useState<WebAccountInfo[]>(DEFAULT_WEB_ACCOUNTS);
  const [loading, setLoading] = useState(true);
  const [busyProvider, setBusyProvider] = useState<WebProviderId | null>(null);
  const [busyAction, setBusyAction] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);

  const loadStatuses = useCallback(async () => {
    setLoading(true);
    setError(null);
    try {
      const list = await api.getAllWebProvidersStatus();
      const merged = mergeWebAccounts(list);
      setAccounts(merged);
      onAccountsChange?.(merged);
    } catch (e) {
      setError(`Không thể tải trạng thái tài khoản Web: ${String(e)}`);
    } finally {
      setLoading(false);
    }
  }, [onAccountsChange]);

  useEffect(() => {
    void loadStatuses();
    const unlistenPromise = listen<WebAccountInfo>(
      "web-provider-status-changed",
      (ev) => {
        if (!ev.payload?.provider) return;
        setAccounts((prev) => {
          const next = upsertWebAccount(prev, ev.payload);
          onAccountsChange?.(next);
          return next;
        });
      },
    );
    return () => {
      void unlistenPromise.then((u) => u());
    };
  }, [loadStatuses, onAccountsChange]);

  const handleOpenLogin = async (provider: WebProviderId) => {
    setBusyProvider(provider);
    setError(null);
    setNotice(null);
    try {
      const updated = await api.openWebLoginWindow(provider);
      setAccounts((prev) => {
        const next = upsertWebAccount(prev, updated);
        onAccountsChange?.(next);
        return next;
      });
      const meta = getWebProviderMeta(provider);
      setNotice(
        `Đã mở cửa sổ ${meta.name}. Sau khi đăng nhập xong, cửa sổ sẽ tự ẩn hoặc bạn có thể bấm "Xác nhận đã đăng nhập".`,
      );
    } catch (e) {
      setError(`Không thể mở cửa sổ đăng nhập: ${String(e)}`);
    } finally {
      setBusyProvider(null);
    }
  };

  const handleCompleteManually = async (provider: WebProviderId) => {
    setBusyProvider(provider);
    setError(null);
    setNotice(null);
    try {
      const updated = await api.completeWebLoginManually(provider);
      setAccounts((prev) => {
        const next = upsertWebAccount(prev, updated);
        onAccountsChange?.(next);
        return next;
      });
      const meta = getWebProviderMeta(provider);
      setNotice(`Đã xác nhận kết nối tài khoản Web ${meta.name} (${meta.modelAlias}).`);
    } catch (e) {
      setError(`Không thể xác nhận đăng nhập: ${String(e)}`);
    } finally {
      setBusyProvider(null);
    }
  };

  const handleDisconnect = async (provider: WebProviderId) => {
    setBusyProvider(provider);
    setError(null);
    setNotice(null);
    try {
      const updated = await api.disconnectWebProvider(provider);
      setAccounts((prev) => {
        const next = upsertWebAccount(prev, updated);
        onAccountsChange?.(next);
        return next;
      });
      const meta = getWebProviderMeta(provider);
      setNotice(`Đã đăng xuất và xóa phiên trình duyệt cô lập của ${meta.name}.`);
    } catch (e) {
      setError(`Không thể đăng xuất: ${String(e)}`);
    } finally {
      setBusyProvider(null);
    }
  };

  const handleDiscoverModels = async (provider: WebProviderId) => {
    setBusyProvider(provider);
    setError(null);
    setNotice(null);
    try {
      const updated = await api.discoverWebProviderModels(provider);
      setAccounts((prev) => {
        const next = upsertWebAccount(prev, updated);
        onAccountsChange?.(next);
        return next;
      });
      const meta = getWebProviderMeta(provider);
      const count = updated.availableModels?.length ?? 0;
      setNotice(
        `Đã quét danh sách model cho ${meta.name} (${count} biến thể khả dụng${
          updated.activeModel ? `, đang chọn: ${updated.activeModel}` : ""
        }).`,
      );
    } catch (e) {
      setError(`Không thể quét danh sách model: ${String(e)}`);
    } finally {
      setBusyProvider(null);
    }
  };

  const handleRecoverSession = async (provider: WebProviderId) => {
    setBusyProvider(provider);
    setBusyAction("recover");
    setError(null);
    setNotice(null);
    try {
      const updated = await api.recoverWebProviderSession(provider);
      setAccounts((prev) => {
        const next = upsertWebAccount(prev, updated);
        onAccountsChange?.(next);
        return next;
      });
      const meta = getWebProviderMeta(provider);
      setNotice(`Đã kết nối lại phiên WebView nền của ${meta.name}.`);
    } catch (e) {
      setError(`Không thể kết nối lại phiên WebView: ${String(e)}`);
    } finally {
      setBusyProvider(null);
      setBusyAction(null);
    }
  };

  const handleSelectModel = async (provider: WebProviderId, modelAlias: string) => {
    setBusyProvider(provider);
    setError(null);
    setNotice(null);
    try {
      const updated = await api.selectWebProviderModel(provider, modelAlias);
      setAccounts((prev) => {
        const next = upsertWebAccount(prev, updated);
        onAccountsChange?.(next);
        return next;
      });
      const meta = getWebProviderMeta(provider);
      setNotice(`Đã chọn model ${modelAlias} cho ${meta.name}.`);
    } catch (e) {
      setError(`Không thể đổi model: ${String(e)}`);
    } finally {
      setBusyProvider(null);
    }
  };

  const connectedCount = accounts.filter((a) => a.status === "connected").length;

  return (
    <div className="web-accounts-panel">
      <div className="web-accounts-intro">
        <div>
          <div style={{ display: "flex", alignItems: "center", gap: 8, flexWrap: "wrap" }}>
            <h3 style={{ margin: 0, fontSize: 15 }}>
              Tài khoản Web (Không cần API Key)
            </h3>
            <span className="web-cost-badge">Gói Web • $0</span>
            <span className="badge">
              {connectedCount}/{accounts.length} đã kết nối
            </span>
          </div>
          <p style={{ margin: "6px 0 0", fontSize: 12.5, color: "var(--muted)" }}>
            Sử dụng trực tiếp gói ChatGPT, Claude hoặc Gemini bạn đang có thông qua WebView cô
            lập tích hợp sẵn trong ứng dụng. Cookie &amp; phiên đăng nhập chỉ lưu cục bộ trên máy
            bạn, không tốn phí API theo token.
          </p>
        </div>
        <button
          type="button"
          disabled={loading}
          onClick={() => void loadStatuses()}
          style={{ flexShrink: 0, fontSize: 12, padding: "5px 10px" }}
        >
          {loading ? "Đang tải..." : "↻ Làm mới"}
        </button>
      </div>

      {error && (
        <div className="alert-box" style={{ fontSize: 12.5 }}>
          {error}
        </div>
      )}
      {notice && (
        <div className="warn-box" style={{ fontSize: 12.5 }}>
          {notice}
        </div>
      )}

      <div className="web-accounts-grid">
        {accounts.map((acc) => {
          const meta = getWebProviderMeta(acc.provider);
          const statusUi = getWebStatusPresentation(acc.status);
          const busy = busyProvider === acc.provider;
          const recovering = busy && busyAction === "recover";
          const verifiedLabel = formatVerifiedAt(acc.lastVerifiedAt);
          const accountUrlLabel = formatAccountUrl(acc.lastAccountUrl);

          return (
            <div
              key={acc.provider}
              className={`web-account-card status-${acc.status}`}
            >
              <div className="web-account-card-head">
                <div className="web-account-brand">
                  <span
                    className="web-account-avatar"
                    style={{ background: meta.accentColor }}
                  >
                    {meta.shortMark}
                  </span>
                  <div style={{ minWidth: 0 }}>
                    <div className="web-account-name">{meta.name}</div>
                    <div className="web-account-domain">
                      {meta.domain} • {meta.plansLabel}
                    </div>
                  </div>
                </div>
                <span className={`web-status-badge ${statusUi.className}`}>
                  <span className="web-status-dot" />
                  {statusUi.label}
                </span>
              </div>

              <div className="web-account-meta">
                <span className="web-alias-chip">{acc.modelAlias}</span>
                <span className="web-cost-badge">Gói Web • $0</span>
              </div>

              {(acc.displayName || verifiedLabel || acc.activeModel || accountUrlLabel) && (
                <div className="web-account-details">
                  {acc.displayName && (
                    <div>
                      Tài khoản: <strong>{acc.displayName}</strong>
                    </div>
                  )}
                  {accountUrlLabel && (
                    <div>
                      URL tài khoản: <code>{accountUrlLabel}</code>
                    </div>
                  )}
                  {acc.activeModel && (
                    <div>
                      Model trên Web UI: <strong>{acc.activeModel}</strong>
                    </div>
                  )}
                  {verifiedLabel && <div>Xác minh lúc: {verifiedLabel}</div>}
                </div>
              )}

              {acc.status === "connected" && (
                <div
                  style={{
                    display: "flex",
                    alignItems: "center",
                    gap: 6,
                    marginTop: 6,
                    flexWrap: "wrap",
                  }}
                >
                  <select
                    aria-label={`Chọn model ${meta.name}`}
                    disabled={busy}
                    value={acc.selectedModel || acc.modelAlias}
                    onChange={(e) => void handleSelectModel(acc.provider, e.target.value)}
                    style={{ flex: 1, minWidth: 150, fontSize: 12, padding: "4px 6px" }}
                  >
                    <option value={acc.modelAlias}>
                      Mặc định ({acc.activeModel || "Auto"})
                    </option>
                    {(acc.availableModels ?? []).map((m) => (
                      <option key={m.modelAlias} value={m.modelAlias}>
                        {m.label}
                        {m.tier ? ` [${m.tier}]` : ""}
                        {m.discovered ? " • live" : ""}
                      </option>
                    ))}
                  </select>
                  <button
                    type="button"
                    disabled={busy}
                    onClick={() => void handleDiscoverModels(acc.provider)}
                    style={{ fontSize: 11.5, padding: "4px 8px" }}
                    title="Quét danh sách model trực tiếp từ WebView"
                  >
                    ↻ Quét model
                  </button>
                </div>
              )}

              {acc.status === "requires_attention" && (
                <div className="web-account-attention-note">
                  Phiên đăng nhập đã hết hạn hoặc cần vượt CAPTCHA / Cloudflare Turnstile.
                </div>
              )}

              <div className="web-account-actions">
                {acc.status === "disconnected" && (
                  <button
                    type="button"
                    className="primary"
                    disabled={busy}
                    onClick={() => void handleOpenLogin(acc.provider)}
                  >
                    {busy ? "Đang mở..." : "Đăng nhập"}
                  </button>
                )}

                {acc.status === "logging_in" && (
                  <>
                    <button
                      type="button"
                      disabled={busy}
                      onClick={() => void handleOpenLogin(acc.provider)}
                    >
                      Mở lại cửa sổ
                    </button>
                    <button
                      type="button"
                      className="primary"
                      disabled={busy}
                      onClick={() => void handleCompleteManually(acc.provider)}
                    >
                      {busy ? "Đang xác nhận..." : "Xác nhận đã đăng nhập"}
                    </button>
                  </>
                )}

                {acc.status === "connected" && (
                  <>
                    <button
                      type="button"
                      disabled={busy}
                      onClick={() => void handleOpenLogin(acc.provider)}
                    >
                      Mở trình duyệt
                    </button>
                    <button
                      type="button"
                      disabled={busy}
                      onClick={() => void handleRecoverSession(acc.provider)}
                      title="Tải lại cửa sổ WebView nền và giữ nguyên phiên đăng nhập"
                    >
                      {recovering ? "Đang kết nối lại..." : "↻ Kết nối lại"}
                    </button>
                    <button
                      type="button"
                      className="danger"
                      disabled={busy}
                      onClick={() => void handleDisconnect(acc.provider)}
                    >
                      {busy && !recovering ? "Đang xử lý..." : "Đăng xuất"}
                    </button>
                  </>
                )}

                {acc.status === "requires_attention" && (
                  <>
                    <button
                      type="button"
                      className="warn"
                      disabled={busy}
                      onClick={() => void handleOpenLogin(acc.provider)}
                    >
                      {busy ? "Đang mở..." : "Xác minh ngay"}
                    </button>
                    <button
                      type="button"
                      disabled={busy}
                      onClick={() => void handleDisconnect(acc.provider)}
                    >
                      Đăng xuất
                    </button>
                  </>
                )}
              </div>
            </div>
          );
        })}
      </div>
    </div>
  );
}
