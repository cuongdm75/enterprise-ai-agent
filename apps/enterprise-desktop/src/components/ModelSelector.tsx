import { memo, useEffect, useMemo, useRef, useState } from "react";
import {
  GatewayRouteInfoDto,
  LlmGatewayStatusDto,
  WebAccountInfo,
  WebProviderId,
} from "../api";
import {
  getWebProviderByAlias,
  getWebProviderMeta,
  getWebStatusPresentation,
  isWebRouteOrModel,
  mergeWebAccounts,
  WEB_PROVIDER_LIST,
} from "./WebAccountsPanel";

interface ModelSelectorProps {
  gateway: LlmGatewayStatusDto | null;
  webAccounts: WebAccountInfo[];
  activeRouteId: string | null;
  disabled?: boolean;
  compact?: boolean;
  onSelectRoute: (routeIdOrProvider: string, model?: string) => void | Promise<void>;
  onRequestWebLogin: (provider: WebProviderId) => void;
}

interface RouteOptionItem {
  id: string;
  provider: string;
  model: string;
  label: string;
  sublabel: string;
  hasApiKey: boolean;
  isFallback: boolean;
  circuitOpen: boolean;
}

const CIRCUIT_OPEN_TOOLTIP =
  "Circuit breaker đang mở do route gặp lỗi liên tiếp; hệ thống sẽ tạm bỏ qua và thử route dự phòng.";

function isLocalProvider(provider: string, baseUrl: string | null): boolean {
  const p = provider.trim().toLowerCase();
  const url = (baseUrl ?? "").trim().toLowerCase();
  return (
    p === "ollama_local" ||
    p === "local_bridge" ||
    p === "scripted" ||
    url.includes("localhost") ||
    url.includes("127.0.0.1")
  );
}

function ModelSelector({
  gateway,
  webAccounts,
  activeRouteId,
  disabled = false,
  compact = false,
  onSelectRoute,
  onRequestWebLogin,
}: ModelSelectorProps) {
  const [open, setOpen] = useState(false);
  const rootRef = useRef<HTMLDivElement | null>(null);
  const menuRef = useRef<HTMLDivElement | null>(null);

  useEffect(() => {
    if (!open) return;
    const rafId = window.requestAnimationFrame(() => {
      const menu = menuRef.current;
      if (!menu) return;
      const activeEl = menu.querySelector(
        ".model-selector-variant-pill.primary, .model-selector-item.selected",
      );
      if (activeEl instanceof HTMLElement) {
        activeEl.scrollIntoView({ block: "nearest" });
      }
    });
    const onPointerDown = (e: MouseEvent) => {
      if (rootRef.current && !rootRef.current.contains(e.target as Node)) {
        setOpen(false);
      }
    };
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") setOpen(false);
    };
    document.addEventListener("mousedown", onPointerDown);
    window.addEventListener("keydown", onKeyDown);
    return () => {
      window.cancelAnimationFrame(rafId);
      document.removeEventListener("mousedown", onPointerDown);
      window.removeEventListener("keydown", onKeyDown);
    };
  }, [open]);

  const normalizedWebAccounts = useMemo(
    () => mergeWebAccounts(webAccounts),
    [webAccounts],
  );

  const effectiveActiveId = useMemo(() => {
    if (activeRouteId && activeRouteId.trim()) return activeRouteId.trim();
    if (gateway?.activeRouteId) return gateway.activeRouteId;
    const primary = gateway?.routes.find((r) => r.isPrimary);
    if (primary) return primary.id;
    return gateway?.activeProvider ?? "";
  }, [activeRouteId, gateway]);

  const { cloudOptions, localOptions } = useMemo(() => {
    const cloud: RouteOptionItem[] = [];
    const local: RouteOptionItem[] = [];

    const rawRoutes: GatewayRouteInfoDto[] = gateway?.routes ?? [];
    for (const r of rawRoutes) {
      if (isWebRouteOrModel(r.id) || isWebRouteOrModel(r.provider) || isWebRouteOrModel(r.model)) {
        continue;
      }
      const item: RouteOptionItem = {
        id: r.id,
        provider: r.provider,
        model: r.model,
        label: r.model || r.id,
        sublabel: r.id !== r.provider ? `${r.provider} • ${r.id}` : r.provider,
        hasApiKey: r.hasApiKey,
        isFallback: r.isFallback,
        circuitOpen: Boolean(r.circuitOpen),
      };
      if (isLocalProvider(r.provider, r.baseUrl)) {
        local.push(item);
      } else {
        cloud.push(item);
      }
    }

    if (
      cloud.length === 0 &&
      local.length === 0 &&
      gateway &&
      !isWebRouteOrModel(gateway.activeProvider) &&
      !isWebRouteOrModel(gateway.activeModel)
    ) {
      const fallbackItem: RouteOptionItem = {
        id: gateway.activeRouteId || gateway.activeProvider,
        provider: gateway.activeProvider,
        model: gateway.activeModel,
        label: gateway.activeModel || gateway.activeProvider,
        sublabel: gateway.activeProvider,
        hasApiKey: true,
        isFallback: false,
        circuitOpen: false,
      };
      if (isLocalProvider(gateway.activeProvider, null)) {
        local.push(fallbackItem);
      } else {
        cloud.push(fallbackItem);
      }
    }

    return { cloudOptions: cloud, localOptions: local };
  }, [gateway]);

  const activeSummary = useMemo(() => {
    const webMeta =
      getWebProviderByAlias(effectiveActiveId) ??
      getWebProviderByAlias(gateway?.activeModel ?? "") ??
      WEB_PROVIDER_LIST.find((m) => m.provider === gateway?.activeProvider);
    if (webMeta) {
      const acc = normalizedWebAccounts.find((a) => a.provider === webMeta.provider);
      const activeModelStr = (gateway?.activeModel ?? effectiveActiveId).trim();
      const matchedVariant = acc?.availableModels?.find(
        (m) => m.modelAlias.toLowerCase() === activeModelStr.toLowerCase(),
      );
      const variantDisplay = matchedVariant
        ? matchedVariant.label
        : activeModelStr.toLowerCase().startsWith(`web/${webMeta.provider.replace("_web", "")}/`)
          ? activeModelStr.split("/").slice(2).join("/")
          : acc?.activeModel || null;
      return {
        label: variantDisplay
          ? `${webMeta.name} • ${variantDisplay} (${activeModelStr})`
          : `${webMeta.name} (${webMeta.modelAlias})`,
        shortLabel: variantDisplay ? `${webMeta.name} • ${variantDisplay}` : webMeta.name,
        isWeb: true,
        webStatus: acc?.status ?? "disconnected",
        circuitOpen: false,
      };
    }
    const route = gateway?.routes.find(
      (r) =>
        r.id.toLowerCase() === effectiveActiveId.toLowerCase() ||
        r.provider.toLowerCase() === effectiveActiveId.toLowerCase(),
    );
    if (route) {
      return {
        label: `${route.model || route.id} (${route.provider})`,
        shortLabel: route.model || route.provider,
        isWeb: false,
        webStatus: null,
        circuitOpen: Boolean(route.circuitOpen),
      };
    }
    if (gateway?.activeModel || gateway?.activeProvider) {
      return {
        label: `${gateway.activeModel || gateway.activeProvider}`,
        shortLabel: gateway.activeModel || gateway.activeProvider,
        isWeb: false,
        webStatus: null,
        circuitOpen: false,
      };
    }
    return {
      label: "Chọn mô hình AI...",
      shortLabel: "Chọn model",
      isWeb: false,
      webStatus: null,
      circuitOpen: false,
    };
  }, [effectiveActiveId, gateway, normalizedWebAccounts]);

  const handleChoose = (routeId: string, model?: string) => {
    setOpen(false);
    void onSelectRoute(routeId, model);
  };

  return (
    <div
      ref={rootRef}
      className={`model-selector ${compact ? "compact" : ""}`}
    >
      <button
        type="button"
        className={`model-selector-trigger ${open ? "open" : ""}`}
        disabled={disabled}
        onClick={() => setOpen((v) => !v)}
        aria-haspopup="listbox"
        aria-expanded={open}
        title={
          activeSummary.circuitOpen
            ? `${activeSummary.label} — Circuit Open (${CIRCUIT_OPEN_TOOLTIP})`
            : activeSummary.label
        }
      >
        <span className="model-selector-trigger-main">
          <span
            className={`model-selector-dot ${
              activeSummary.isWeb
                ? activeSummary.webStatus === "connected"
                  ? "ok"
                  : activeSummary.webStatus === "requires_attention"
                    ? "danger"
                    : "warn"
                : activeSummary.circuitOpen
                  ? "danger"
                  : "primary"
            }`}
          />
          <span className="model-selector-trigger-label">
            {compact ? activeSummary.shortLabel : activeSummary.label}
          </span>
          {activeSummary.isWeb && (
            <span className="web-cost-badge compact">Gói Web • $0</span>
          )}
          {!activeSummary.isWeb && activeSummary.circuitOpen && (
            <span className="badge danger" title={CIRCUIT_OPEN_TOOLTIP}>
              Circuit Open
            </span>
          )}
        </span>
        <span className="model-selector-caret">{open ? "▴" : "▾"}</span>
      </button>

      {open && (
        <div ref={menuRef} className="model-selector-menu" role="listbox">
          {/* Group 1: Tài khoản Web */}
          <div className="model-selector-group">
            <div className="model-selector-group-title">Tài khoản Web</div>
            {normalizedWebAccounts.map((acc) => {
              const meta = getWebProviderMeta(acc.provider);
              const isConnected = acc.status === "connected";
              const isSelected =
                effectiveActiveId.toLowerCase() === acc.modelAlias.toLowerCase() ||
                effectiveActiveId.toLowerCase() === acc.provider.toLowerCase() ||
                (gateway?.activeModel ?? "").toLowerCase().startsWith(
                  `web/${acc.provider.replace("_web", "")}/`,
                );
              const statusUi = getWebStatusPresentation(acc.status);
              const activeWebModelLower = (gateway?.activeModel ?? effectiveActiveId).toLowerCase();
              const variants = acc.availableModels ?? [];

              return (
                <div
                  key={acc.provider}
                  className={`model-selector-item ${isSelected ? "selected" : ""} ${
                    !isConnected ? "dimmed" : ""
                  }`}
                >
                  <div className="model-selector-item-row">
                    <button
                      type="button"
                      className="model-selector-item-btn"
                      disabled={!isConnected}
                      onClick={() =>
                        handleChoose(acc.modelAlias, acc.selectedModel || acc.modelAlias)
                      }
                    >
                      <div className="model-selector-item-top">
                        <span className="model-selector-item-title">
                          <span
                            className="model-selector-mini-mark"
                            style={{ background: meta.accentColor }}
                          >
                            {meta.shortMark}
                          </span>
                          <span>{meta.name}</span>
                        </span>
                        {isConnected ? (
                          <span className="web-cost-badge compact">Gói Web • $0</span>
                        ) : (
                          <span className={`web-status-badge compact ${statusUi.className}`}>
                            {statusUi.label}
                          </span>
                        )}
                      </div>
                      <div className="model-selector-item-sub">
                        <code>{acc.selectedModel || acc.modelAlias}</code>
                        {acc.activeModel ? ` • UI: ${acc.activeModel}` : ""}
                        {acc.displayName ? ` • ${acc.displayName}` : ""}
                      </div>
                    </button>
                    {!isConnected && (
                      <button
                        type="button"
                        className="model-selector-login-link"
                        onClick={(e) => {
                          e.stopPropagation();
                          setOpen(false);
                          onRequestWebLogin(acc.provider);
                        }}
                      >
                        {acc.status === "requires_attention"
                          ? "Xác minh ngay"
                          : "Đăng nhập để dùng"}
                      </button>
                    )}
                  </div>
                  {isConnected && variants.length > 0 && (
                    <div className="model-selector-variants">
                      {variants.map((variant) => {
                        const isVariantActive =
                          activeWebModelLower === variant.modelAlias.toLowerCase();
                        return (
                          <button
                            key={variant.modelAlias}
                            type="button"
                            className={`badge model-selector-variant-pill ${isVariantActive ? "primary" : ""}`}
                            onClick={(e) => {
                              e.stopPropagation();
                              handleChoose(acc.modelAlias, variant.modelAlias);
                            }}
                            title={`Chọn ${variant.label} (${variant.modelAlias})`}
                          >
                            {variant.label}
                          </button>
                        );
                      })}
                    </div>
                  )}
                </div>
              );
            })}
          </div>

          {/* Group 2: API Đám mây */}
          <div className="model-selector-group">
            <div className="model-selector-group-title">API Đám mây</div>
            {cloudOptions.length === 0 ? (
              <div className="model-selector-empty">Chưa cấu hình API đám mây.</div>
            ) : (
              cloudOptions.map((opt) => {
                const isSelected =
                  effectiveActiveId.toLowerCase() === opt.id.toLowerCase();
                return (
                  <div
                    key={opt.id}
                    className={`model-selector-item ${isSelected ? "selected" : ""}`}
                  >
                    <button
                      type="button"
                      className="model-selector-item-btn"
                      onClick={() => handleChoose(opt.id, opt.model)}
                    >
                      <div className="model-selector-item-top">
                        <span className="model-selector-item-title">{opt.label}</span>
                        <div style={{ display: "flex", gap: 4, flexWrap: "wrap" }}>
                          {opt.circuitOpen && (
                            <span className="badge danger" title={CIRCUIT_OPEN_TOOLTIP}>
                              Circuit Open
                            </span>
                          )}
                          {opt.isFallback && <span className="badge">Fallback</span>}
                          {!opt.hasApiKey && <span className="badge warn">No Key</span>}
                        </div>
                      </div>
                      <div className="model-selector-item-sub">{opt.sublabel}</div>
                    </button>
                  </div>
                );
              })
            )}
          </div>

          {/* Group 3: Mô hình Cục bộ (Ollama) */}
          <div className="model-selector-group">
            <div className="model-selector-group-title">Mô hình Cục bộ (Ollama)</div>
            {localOptions.length === 0 ? (
              <div className="model-selector-empty">Chưa cấu hình mô hình cục bộ.</div>
            ) : (
              localOptions.map((opt) => {
                const isSelected =
                  effectiveActiveId.toLowerCase() === opt.id.toLowerCase();
                return (
                  <div
                    key={opt.id}
                    className={`model-selector-item ${isSelected ? "selected" : ""}`}
                  >
                    <button
                      type="button"
                      className="model-selector-item-btn"
                      onClick={() => handleChoose(opt.id, opt.model)}
                    >
                      <div className="model-selector-item-top">
                        <span className="model-selector-item-title">{opt.label}</span>
                        <div style={{ display: "flex", gap: 4, flexWrap: "wrap" }}>
                          {opt.circuitOpen && (
                            <span className="badge danger" title={CIRCUIT_OPEN_TOOLTIP}>
                              Circuit Open
                            </span>
                          )}
                          {opt.isFallback && <span className="badge">Fallback</span>}
                        </div>
                      </div>
                      <div className="model-selector-item-sub">{opt.sublabel}</div>
                    </button>
                  </div>
                );
              })
            )}
          </div>
        </div>
      )}
    </div>
  );
}

export default memo(ModelSelector);
