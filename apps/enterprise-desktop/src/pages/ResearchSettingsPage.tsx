import { useCallback, useEffect, useState } from "react";
import {
  api,
  ResearchConnectivityDiagnosticDto,
  ResearchProviderDto,
  SearchResponseDto,
} from "../api";

interface ProviderMeta {
  title: string;
  shortName: string;
  description: string;
  needsApiKey: boolean;
  supportsEndpoint: boolean;
  defaultEndpoint?: string;
}

const PROVIDER_META: Record<string, ProviderMeta> = {
  tavily: {
    title: "Tavily Search API",
    shortName: "Tavily",
    description: "Tối ưu cho AI Research & RAG (trả về snippet + nội dung trích xuất sạch).",
    needsApiKey: true,
    supportsEndpoint: true,
    defaultEndpoint: "https://api.tavily.com/search",
  },
  exa: {
    title: "Exa Neural Search",
    shortName: "Exa",
    description: "Tìm kiếm ngữ nghĩa chất lượng cao cho tài liệu kỹ thuật và báo cáo thị trường.",
    needsApiKey: true,
    supportsEndpoint: true,
    defaultEndpoint: "https://api.exa.ai/search",
  },
  brave: {
    title: "Brave Search API",
    shortName: "Brave",
    description: "Chỉ mục web độc lập, tốc độ nhanh và ổn định cho tin tức/thị trường.",
    needsApiKey: true,
    supportsEndpoint: true,
    defaultEndpoint: "https://api.search.brave.com/res/v1/web/search",
  },
  searxng: {
    title: "SearXNG (Self-Hosted)",
    shortName: "SearXNG",
    description: "Meta-search tự vận hành nội bộ không cần API key thương mại (JSON API).",
    needsApiKey: false,
    supportsEndpoint: true,
    defaultEndpoint: "http://127.0.0.1:8080/search",
  },
  browser: {
    title: "Hidden Browser Search (Mặc định không cần API Key)",
    shortName: "Browser Search",
    description: "Tự động tìm kiếm qua trình duyệt ẩn tích hợp (DuckDuckGo / Bing / Google) không cần API key.",
    needsApiKey: false,
    supportsEndpoint: false,
  },
  duckduckgo: {
    title: "DuckDuckGo Lite (Mặc định miễn phí)",
    shortName: "DuckDuckGo",
    description: "Tìm kiếm không cần API key; có thể bị rate-limit nếu gửi nhiều truy vấn liên tiếp.",
    needsApiKey: false,
    supportsEndpoint: false,
  },
};

function formatProviderShortName(providerId: string): string {
  const known = PROVIDER_META[providerId]?.shortName;
  if (known) return known;
  return providerId ? providerId.charAt(0).toUpperCase() + providerId.slice(1) : providerId;
}

interface ProviderDraft {
  enabled: boolean;
  endpointUrl: string;
  priority: number;
  defaultTtlHours: number;
  apiKey: string;
  dirty: boolean;
}

export interface ResearchSettingsPageProps {
  onDirtyChange?: (dirty: boolean) => void;
}

export default function ResearchSettingsPage({ onDirtyChange }: ResearchSettingsPageProps) {
  const [providers, setProviders] = useState<ResearchProviderDto[]>([]);
  const [drafts, setDrafts] = useState<Record<string, ProviderDraft>>({});
  const [loading, setLoading] = useState(true);
  const [savingId, setSavingId] = useState<string | null>(null);
  const [banner, setBanner] = useState<{ kind: "ok" | "warn" | "error"; text: string } | null>(null);

  const [testQuery, setTestQuery] = useState("Brent crude oil price trend 2026");
  const [testing, setTesting] = useState(false);
  const [testResult, setTestResult] = useState<SearchResponseDto | null>(null);
  const [diagnosing, setDiagnosing] = useState(false);
  const [diagnostic, setDiagnostic] = useState<ResearchConnectivityDiagnosticDto | null>(null);

  const loadProviders = useCallback(async () => {
    setLoading(true);
    try {
      const list = await api.researchListProviders();
      setProviders(list);
      const nextDrafts: Record<string, ProviderDraft> = {};
      for (const p of list) {
        nextDrafts[p.providerId] = {
          enabled: p.enabled,
          endpointUrl: p.endpointUrl ?? "",
          priority: p.priority,
          defaultTtlHours: p.defaultTtlHours,
          apiKey: "",
          dirty: false,
        };
      }
      setDrafts(nextDrafts);
      onDirtyChange?.(false);
    } catch (e) {
      setBanner({ kind: "error", text: `Không thể tải danh sách Search Providers: ${String(e)}` });
    } finally {
      setLoading(false);
    }
  }, [onDirtyChange]);

  useEffect(() => {
    void loadProviders();
  }, [loadProviders]);

  const updateDraft = (providerId: string, patch: Partial<ProviderDraft>) => {
    setDrafts((prev) => {
      const cur = prev[providerId];
      if (!cur) return prev;
      const next = {
        ...prev,
        [providerId]: { ...cur, ...patch, dirty: true },
      };
      onDirtyChange?.(Object.values(next).some((d) => d.dirty));
      return next;
    });
  };

  const handleSaveProvider = async (providerId: string) => {
    const draft = drafts[providerId];
    if (!draft || savingId) return;
    setSavingId(providerId);
    setBanner(null);
    try {
      const updated = await api.researchSaveProvider({
        providerId,
        enabled: draft.enabled,
        endpointUrl: draft.endpointUrl.trim() ? draft.endpointUrl.trim() : null,
        priority: Number(draft.priority) || 100,
        defaultTtlHours: Math.max(1, Number(draft.defaultTtlHours) || 24),
        apiKey: draft.apiKey.trim() ? draft.apiKey.trim() : null,
      });
      setProviders((prev) =>
        prev
          .map((p) => (p.providerId === updated.providerId ? updated : p))
          .sort((a, b) => a.priority - b.priority || a.providerId.localeCompare(b.providerId)),
      );
      setDrafts((prev) => {
        const next = {
          ...prev,
          [providerId]: {
            enabled: updated.enabled,
            endpointUrl: updated.endpointUrl ?? "",
            priority: updated.priority,
            defaultTtlHours: updated.defaultTtlHours,
            apiKey: "",
            dirty: false,
          },
        };
        onDirtyChange?.(Object.values(next).some((d) => d.dirty));
        return next;
      });
      setBanner({
        kind: "ok",
        text: `Đã lưu cấu hình Search Provider "${formatProviderShortName(providerId)}" (ưu tiên #${updated.priority}${
          updated.enabled ? ", đang bật" : ", đang tắt"
        }).`,
      });
    } catch (e) {
      setBanner({
        kind: "error",
        text: `Lưu provider "${formatProviderShortName(providerId)}" thất bại: ${String(e)}`,
      });
    } finally {
      setSavingId(null);
    }
  };

  const handleTestSearch = async () => {
    const q = testQuery.trim();
    if (!q || testing) return;
    setTesting(true);
    setBanner(null);
    setTestResult(null);
    try {
      const res = await api.researchWebSearch([q], 5);
      setTestResult(res);
      if (res.results.length === 0) {
        setBanner({
          kind: "warn",
          text:
            res.warnings.length > 0
              ? `Tìm kiếm trả về 0 kết quả: ${res.warnings.join(" | ")}`
              : "Tìm kiếm trả về 0 kết quả. Hãy thử bật Tavily/Brave/Exa hoặc SearXNG.",
        });
      }
    } catch (e) {
      setBanner({ kind: "error", text: `Kiểm tra kết nối Web Search thất bại: ${String(e)}` });
    } finally {
      setTesting(false);
    }
  };

  const handleDiagnoseConnectivity = async () => {
    if (diagnosing) return;
    setDiagnosing(true);
    setBanner(null);
    setDiagnostic(null);
    try {
      const diag = await api.researchDiagnoseConnectivity(true);
      setDiagnostic(diag);
      if (diag.probeStatus === "ok") {
        setBanner({
          kind: "ok",
          text: `Chẩn đoán kết nối thành công qua ${diag.probeProvider ?? "provider"} (${
            diag.probeLatencyMs ?? 0
          } ms, ${diag.probeResultCount ?? 0} kết quả).`,
        });
      } else if (diag.warnings.length > 0 || diag.probeError) {
        setBanner({
          kind: "warn",
          text: `Chẩn đoán hoàn tất (${diag.probeStatus}): ${
            diag.probeError ?? diag.warnings.join(" | ")
          }`,
        });
      }
    } catch (e) {
      setBanner({ kind: "error", text: `Chẩn đoán kết nối thất bại: ${String(e)}` });
    } finally {
      setDiagnosing(false);
    }
  };

  return (
    <div>
      <div className="page-header" style={{ flexWrap: "wrap", gap: 10 }}>
        <div>
          <h2 style={{ margin: 0, fontSize: 17 }}>Tìm kiếm Web &amp; Deep Research Providers</h2>
          <div style={{ fontSize: 12.5, color: "var(--muted)", marginTop: 2 }}>
            Cấu hình thứ tự ưu tiên, Endpoint và API Key (lưu an toàn trong OS Keychain) cho
            Researcher Agent. Priority nhỏ hơn được ưu tiên gọi trước; nếu lỗi sẽ tự failover.
          </div>
        </div>
        <button type="button" disabled={loading} onClick={() => void loadProviders()}>
          ↻ Làm mới
        </button>
      </div>

      {banner && (
        <div
          className={
            banner.kind === "error"
              ? "alert-box"
              : banner.kind === "warn"
                ? "warn-box"
                : "kb-ok-box"
          }
          style={{ marginBottom: 12 }}
        >
          {banner.text}
        </div>
      )}

      <div style={{ display: "flex", flexDirection: "column", gap: 12, maxWidth: 820 }}>
        {providers.map((p) => {
          const shortName = formatProviderShortName(p.providerId);
          const meta = PROVIDER_META[p.providerId] ?? {
            title: shortName,
            shortName,
            description: "Web search provider",
            needsApiKey: true,
            supportsEndpoint: true,
          };
          const draft = drafts[p.providerId];
          if (!draft) return null;
          const isSaving = savingId === p.providerId;

          return (
            <form
              key={p.providerId}
              className="card"
              style={{ padding: 14 }}
              onSubmit={(e) => {
                e.preventDefault();
                void handleSaveProvider(p.providerId);
              }}
            >
              <div style={{ marginBottom: 8 }}>
                <div style={{ display: "flex", alignItems: "center", gap: 8, flexWrap: "wrap" }}>
                  <strong style={{ fontSize: 14.5 }}>{meta.title}</strong>
                  <span className={`badge ${draft.enabled ? "ok" : ""}`}>
                    {draft.enabled ? "Đang bật" : "Đang tắt"}
                  </span>
                  <span className="badge primary">Priority #{draft.priority}</span>
                  {meta.needsApiKey && (
                    <span className={`badge ${p.hasApiKey ? "ok" : "warn"}`}>
                      {p.hasApiKey ? "API Key đã lưu" : "Chưa có API Key"}
                    </span>
                  )}
                  {draft.dirty && <span className="badge warn">Chưa lưu</span>}
                  <label htmlFor={`research-enable-${p.providerId}`} className="research-enable-toggle">
                    <input
                      id={`research-enable-${p.providerId}`}
                      type="checkbox"
                      checked={draft.enabled}
                      onChange={(e) => updateDraft(p.providerId, { enabled: e.target.checked })}
                    />
                    <span>Kích hoạt</span>
                  </label>
                </div>
                <div style={{ fontSize: 12, color: "var(--muted)", marginTop: 4 }}>
                  {meta.description}
                </div>
              </div>

              <div
                style={{
                  display: "grid",
                  gridTemplateColumns: "repeat(auto-fit, minmax(180px, 1fr))",
                  gap: 10,
                  marginTop: 8,
                }}
              >
                <div>
                  <label htmlFor={`research-priority-${p.providerId}`} style={{ fontSize: 12 }}>Độ ưu tiên (nhỏ chạy trước)</label>
                  <input
                    id={`research-priority-${p.providerId}`}
                    type="number"
                    min={1}
                    max={999}
                    value={draft.priority}
                    onChange={(e) =>
                      updateDraft(p.providerId, { priority: Number(e.target.value) || 100 })
                    }
                  />
                </div>

                <div>
                  <label htmlFor={`research-ttl-${p.providerId}`} style={{ fontSize: 12 }}>TTL bộ nhớ tạm web (giờ)</label>
                  <input
                    id={`research-ttl-${p.providerId}`}
                    type="number"
                    min={1}
                    max={8760}
                    value={draft.defaultTtlHours}
                    onChange={(e) =>
                      updateDraft(p.providerId, { defaultTtlHours: Number(e.target.value) || 24 })
                    }
                  />
                </div>

                {meta.supportsEndpoint && (
                  <div style={{ gridColumn: "1 / -1" }}>
                    <label htmlFor={`research-endpoint-${p.providerId}`} style={{ fontSize: 12 }}>Endpoint URL (tùy chọn)</label>
                    <input
                      id={`research-endpoint-${p.providerId}`}
                      type="text"
                      placeholder={meta.defaultEndpoint ?? "https://..."}
                      value={draft.endpointUrl}
                      onChange={(e) => updateDraft(p.providerId, { endpointUrl: e.target.value })}
                    />
                  </div>
                )}

                {meta.needsApiKey && (
                  <div style={{ gridColumn: "1 / -1" }}>
                    <label htmlFor={`research-apikey-${p.providerId}`} style={{ fontSize: 12 }}>API Key (lưu vào OS Keychain)</label>
                    <input
                      id={`research-apikey-${p.providerId}`}
                      type="password"
                      autoComplete="off"
                      placeholder={
                        p.hasApiKey
                          ? "Đã lưu key trong Keychain (để trống nếu giữ nguyên)"
                          : `Nhập ${meta.title} API Key...`
                      }
                      value={draft.apiKey}
                      onChange={(e) => updateDraft(p.providerId, { apiKey: e.target.value })}
                    />
                  </div>
                )}
              </div>

              <div style={{ display: "flex", justifyContent: "flex-end", marginTop: 10 }}>
                <button
                  type="submit"
                  className="primary"
                  disabled={isSaving}
                >
                  {isSaving ? "Đang lưu..." : `Lưu ${meta.shortName}`}
                </button>
              </div>
            </form>
          );
        })}

        <div className="card" style={{ padding: 14 }}>
          <div className="section-title" style={{ marginTop: 0 }}>
            Kiểm tra kết nối Web Search trực tiếp
          </div>
          <div style={{ display: "flex", gap: 8, flexWrap: "wrap" }}>
            <input
              type="text"
              style={{ flex: 1, minWidth: 240 }}
              value={testQuery}
              placeholder="Nhập truy vấn kiểm tra kết nối Internet..."
              onChange={(e) => setTestQuery(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === "Enter") void handleTestSearch();
              }}
            />
            <button
              type="button"
              className="primary"
              disabled={testing || !testQuery.trim()}
              onClick={() => void handleTestSearch()}
            >
              {testing ? "Đang tìm..." : "Chạy thử Web Search"}
            </button>
            <button
              type="button"
              disabled={diagnosing}
              onClick={() => void handleDiagnoseConnectivity()}
            >
              {diagnosing ? "Đang chẩn đoán..." : "Kiểm tra kết nối"}
            </button>
          </div>

          {diagnostic && (
            <div
              style={{
                marginTop: 12,
                padding: 10,
                border: "1px solid var(--border)",
                borderRadius: 8,
                fontSize: 12.5,
              }}
              aria-label="Kết quả chẩn đoán kết nối Research"
            >
              <div style={{ display: "flex", gap: 6, flexWrap: "wrap", alignItems: "center", marginBottom: 6 }}>
                <strong>Chẩn đoán kết nối:</strong>
                <span className={`badge ${diagnostic.probeStatus === "ok" ? "ok" : "warn"}`}>
                  {diagnostic.probeStatus}
                </span>
                <span className={`badge ${diagnostic.ollamaApiKeyPresent ? "ok" : ""}`}>
                  OLLAMA_API_KEY: {diagnostic.ollamaApiKeyPresent ? "Đã cấu hình" : "Chưa đặt"}
                </span>
                <span className={`badge ${diagnostic.proxyConfigured ? "primary" : ""}`}>
                  Proxy: {diagnostic.proxyConfigured ? diagnostic.proxyEnvVars.join(", ") || "Có" : "Không"}
                </span>
                <span className={`badge ${diagnostic.hiddenBrowserAttached ? "ok" : ""}`}>
                  Hidden Browser: {diagnostic.hiddenBrowserAttached ? "Sẵn sàng" : "Chưa gắn"}
                </span>
              </div>
              <div style={{ color: "var(--muted)", marginBottom: 6 }}>
                Thứ tự failover:{" "}
                <strong>
                  {diagnostic.routeOrder.length > 0 ? diagnostic.routeOrder.join(" → ") : "Chưa có route"}
                </strong>
                {diagnostic.probeProvider && (
                  <>
                    {" "}• Probe: <code>{diagnostic.probeProvider}</code>
                    {diagnostic.probeLatencyMs !== null ? ` (${diagnostic.probeLatencyMs} ms)` : ""}
                    {diagnostic.probeResultCount !== null ? ` • ${diagnostic.probeResultCount} kết quả` : ""}
                  </>
                )}
              </div>
              {diagnostic.probeError && (
                <div className="alert-box" style={{ fontSize: 12, marginBottom: 6 }}>
                  {diagnostic.probeError}
                </div>
              )}
              {diagnostic.warnings.length > 0 && (
                <div className="warn-box" style={{ fontSize: 12, marginBottom: 6 }}>
                  {diagnostic.warnings.join(" | ")}
                </div>
              )}
              {diagnostic.providers.length > 0 && (
                <div style={{ display: "flex", gap: 6, flexWrap: "wrap" }}>
                  {diagnostic.providers.map((pd) => (
                    <span
                      key={pd.providerId}
                      className={`badge ${
                        pd.activeInRouter && !pd.coolingDown
                          ? "ok"
                          : pd.coolingDown
                            ? "warn"
                            : ""
                      }`}
                    >
                      {formatProviderShortName(pd.providerId)} #{pd.priority}
                      {pd.coolingDown ? " (cooldown)" : pd.activeInRouter ? " (active)" : " (inactive)"}
                    </span>
                  ))}
                </div>
              )}
            </div>
          )}

          {testResult && (
            <div style={{ marginTop: 10 }}>
              <div style={{ fontSize: 12, color: "var(--muted)", marginBottom: 6 }}>
                Provider: <strong>{testResult.telemetry.provider}</strong> •{" "}
                {testResult.telemetry.resultCount} kết quả • {testResult.telemetry.latencyMs} ms
                {testResult.telemetry.fallbackUsed ? " (đã dùng failover)" : ""}
              </div>
              {testResult.warnings.length > 0 && (
                <div className="warn-box" style={{ fontSize: 12, marginBottom: 8 }}>
                  {testResult.warnings.join(" | ")}
                </div>
              )}
              {testResult.results.map((r, i) => (
                <div
                  key={`${r.url}-${i}`}
                  style={{
                    padding: "6px 0",
                    borderTop: "1px solid var(--border)",
                    fontSize: 12.5,
                  }}
                >
                  <div>
                    <strong>{r.title || r.domain}</strong>{" "}
                    <span className="badge">{r.domain}</span>
                  </div>
                  <div style={{ fontSize: 11.5, color: "var(--muted)" }}>{r.url}</div>
                  {r.snippet && <div style={{ marginTop: 2 }}>{r.snippet}</div>}
                </div>
              ))}
            </div>
          )}
        </div>
      </div>
    </div>
  );
}
