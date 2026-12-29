import { memo, useCallback, useEffect, useMemo, useRef, useState } from "react";
import { open, save } from "@tauri-apps/plugin-dialog";
import {
  api,
  ExportOptimizationPackDto,
  formatCostUsd,
  formatTokens,
  ImprovementProposalsListDto,
  LlmGatewayStatusDto,
  LocalReadinessReportDto,
  McpProcessStatusDto,
  OptimizationPackMergeMode,
  PackToolDiffKind,
  PreviewOptimizationPackDto,
  RoutingDiagnosticDto,
  SyncedToolsInventoryDto,
  SyncToolsReport,
  WebAccountInfo,
  WebProviderId,
} from "../api";
import ModelSelector from "./ModelSelector";
import { useDialogA11y } from "../hooks/useDialogA11y";
import { reportNonFatalError } from "../utils/errorReport";
import {
  DEFAULT_WEB_ACCOUNTS,
  isWebRouteOrModel,
  mergeWebAccounts,
  WEB_PROVIDER_LIST,
} from "./WebAccountsPanel";

export interface LiveTokenSnapshot {
  tokenIn: number;
  tokenOut: number;
  totalTokens: number;
  costUsd: number;
  provider: string;
  model: string;
  routeId?: string | null;
  effectiveProvider?: string | null;
  effectiveModel?: string | null;
  requestedRoute?: string | null;
  fallbackUsed?: boolean | null;
  fallbackReason?: string | null;
  timestamp: string;
}

interface Props {
  syncVersion: number;
  gatewayVersion?: number;
  optimizationsVersion?: number;
  sessionTokenIn: number;
  sessionTokenOut: number;
  sessionCostUsd: number;
  lastTokenEvent: LiveTokenSnapshot | null;
  onGatewayChanged?: (status: LlmGatewayStatusDto) => void;
  onToolsSynced?: (report: SyncToolsReport) => void;
  onOptimizationsChanged?: (message: string) => void;
  webAccounts?: WebAccountInfo[];
  isDrawer?: boolean;
  onCloseDrawer?: () => void;
  onRequestWebLogin?: (provider: WebProviderId) => void;
  onOpenWebAccountsSettings?: () => void;
}

function stripBackticks(raw: string): string {
  return raw.replace(/`+/g, "");
}

function formatConfidencePercent(confidence: number): string {
  if (!Number.isFinite(confidence)) return "0%";
  const pct = confidence <= 1 ? Math.round(confidence * 100) : Math.round(confidence);
  return `${Math.max(0, Math.min(100, pct))}%`;
}

function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return "0 B";
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(2)} MB`;
}

function formatPackDate(iso: string): string {
  const parsed = new Date(iso);
  if (Number.isNaN(parsed.getTime())) return iso;
  return parsed.toLocaleString(undefined, {
    year: "numeric",
    month: "short",
    day: "numeric",
    hour: "2-digit",
    minute: "2-digit",
  });
}

function formatDiffKindLabel(kind: PackToolDiffKind): string {
  switch (kind) {
    case "added":
      return "Added";
    case "updated":
      return "Updated";
    case "removed":
      return "Removed";
    case "unchanged":
      return "Unchanged";
  }
}

function diffKindBadgeClass(kind: PackToolDiffKind): string {
  switch (kind) {
    case "added":
      return "ok";
    case "updated":
      return "primary";
    case "removed":
      return "danger";
    case "unchanged":
      return "";
  }
}

function friendlyPackError(err: unknown): string {
  const raw = String(err ?? "Unexpected error").trim();
  return raw.replace(/^Error:\s*/i, "");
}

function RightInspectorPane({
  syncVersion,
  gatewayVersion = 0,
  optimizationsVersion = 0,
  sessionTokenIn,
  sessionTokenOut,
  sessionCostUsd,
  lastTokenEvent,
  onGatewayChanged,
  onToolsSynced,
  onOptimizationsChanged,
  webAccounts: propWebAccounts,
  isDrawer = false,
  onCloseDrawer,
  onRequestWebLogin,
  onOpenWebAccountsSettings,
}: Props) {
  const [inventory, setInventory] = useState<SyncedToolsInventoryDto | null>(null);
  const [processes, setProcesses] = useState<McpProcessStatusDto[]>([]);
  const [gateway, setGateway] = useState<LlmGatewayStatusDto | null>(null);
  const [readiness, setReadiness] = useState<LocalReadinessReportDto | null>(null);
  const [probingReadiness, setProbingReadiness] = useState(false);
  const [localWebAccounts, setLocalWebAccounts] = useState<WebAccountInfo[]>(DEFAULT_WEB_ACCOUNTS);
  const [savingFallback, setSavingFallback] = useState(false);

  const webAccounts = useMemo(
    () => mergeWebAccounts(propWebAccounts ?? localWebAccounts),
    [propWebAccounts, localWebAccounts],
  );

  const [loading, setLoading] = useState(false);
  const [syncing, setSyncing] = useState(false);
  const [switchingRoute, setSwitchingRoute] = useState(false);
  const [syncReport, setSyncReport] = useState<SyncToolsReport | null>(null);
  const [error, setError] = useState<string | null>(null);

  const [toolsFilterOpen, setToolsFilterOpen] = useState(false);
  const [domainFilter, setDomainFilter] = useState("");
  const [toolQuery, setToolQuery] = useState("");
  const [filteringTools, setFilteringTools] = useState(false);

  const [diagnoseOpen, setDiagnoseOpen] = useState(false);
  const [diagPrompt, setDiagPrompt] = useState("");
  const [diagDomain, setDiagDomain] = useState("");
  const [diagBusy, setDiagBusy] = useState(false);
  const [diagResult, setDiagResult] = useState<RoutingDiagnosticDto | null>(null);
  const [showRawTable, setShowRawTable] = useState(false);

  const [optList, setOptList] = useState<ImprovementProposalsListDto | null>(null);
  const [optLoading, setOptLoading] = useState(false);
  const [optBusyId, setOptBusyId] = useState<string | null>(null);
  const [undoBusy, setUndoBusy] = useState(false);

  const [packBanner, setPackBanner] = useState<{
    kind: "ok" | "error";
    message: string;
  } | null>(null);

  const [exportModalOpen, setExportModalOpen] = useState(false);
  const [exportName, setExportName] = useState("Team Routing Pack");
  const [exportDescription, setExportDescription] = useState("");
  const [exportAuthor, setExportAuthor] = useState("");
  const [exportIncludeHints, setExportIncludeHints] = useState(true);
  const [exportBusy, setExportBusy] = useState(false);
  const [exportError, setExportError] = useState<string | null>(null);
  const [exportResult, setExportResult] = useState<ExportOptimizationPackDto | null>(null);

  const [importOpening, setImportOpening] = useState(false);
  const [previewData, setPreviewData] = useState<PreviewOptimizationPackDto | null>(null);
  const [previewMergeMode, setPreviewMergeMode] = useState<OptimizationPackMergeMode>("merge");
  const [previewLoading, setPreviewLoading] = useState(false);
  const [applyBusy, setApplyBusy] = useState(false);
  const [previewError, setPreviewError] = useState<string | null>(null);
  const [hintsExpanded, setHintsExpanded] = useState(false);

  const domainFilterRef = useRef(domainFilter);
  domainFilterRef.current = domainFilter;
  const toolQueryRef = useRef(toolQuery);
  toolQueryRef.current = toolQuery;

  const refreshAll = useCallback(async () => {
    setLoading(true);
    setError(null);
    try {
      const [inv, procs, gw] = await Promise.all([
        api.listSyncedTools(
          domainFilterRef.current.trim() || undefined,
          toolQueryRef.current.trim() || undefined,
        ),
        api.inspectMcpProcesses(),
        api.getLlmGatewayStatus(),
      ]);
      setInventory(inv);
      setProcesses(procs);
      setGateway(gw);
      if (!propWebAccounts) {
        api
          .getAllWebProvidersStatus()
          .then((list) => setLocalWebAccounts(mergeWebAccounts(list)))
          .catch((err) => {
            reportNonFatalError("RightInspectorPane.getAllWebProvidersStatus", err);
          });
      }
    } catch (e) {
      setError(String(e));
    } finally {
      setLoading(false);
    }
  }, []);

  const refreshReadiness = useCallback(async () => {
    setProbingReadiness(true);
    try {
      const res = await api.probeLocalReadiness();
      setReadiness(res);
    } catch (err) {
      reportNonFatalError("RightInspectorPane.probeLocalReadiness", err);
    } finally {
      setProbingReadiness(false);
    }
  }, []);

  useEffect(() => {
    void refreshReadiness();
  }, [refreshReadiness, gatewayVersion]);

  useEffect(() => {
    void refreshAll();
  }, [refreshAll, syncVersion]);

  useEffect(() => {
    if (gatewayVersion === 0) return;
    api
      .getLlmGatewayStatus()
      .then((gw) => setGateway(gw))
      .catch((err) => {
        reportNonFatalError("RightInspectorPane.getLlmGatewayStatus", err);
      });
  }, [gatewayVersion]);

  const refreshOptimizations = useCallback(async () => {
    setOptLoading(true);
    try {
      const res = await api.listImprovementProposals();
      setOptList(res);
    } catch (e) {
      setError(String(e));
    } finally {
      setOptLoading(false);
    }
  }, []);

  useEffect(() => {
    void refreshOptimizations();
  }, [refreshOptimizations, optimizationsVersion, syncVersion]);

  const lastGatewayRefreshRef = useRef<number>(0);
  const gatewayRefreshTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);

  useEffect(() => {
    return () => {
      if (gatewayRefreshTimerRef.current) {
        clearTimeout(gatewayRefreshTimerRef.current);
        gatewayRefreshTimerRef.current = null;
      }
    };
  }, []);

  useEffect(() => {
    if (!lastTokenEvent) return;
    const THROTTLE_MS = 2500;
    const now = Date.now();
    const elapsed = now - lastGatewayRefreshRef.current;

    const runRefresh = () => {
      lastGatewayRefreshRef.current = Date.now();
      gatewayRefreshTimerRef.current = null;
      api
        .getLlmGatewayStatus()
        .then((gw) => setGateway(gw))
        .catch((err) => {
          reportNonFatalError("RightInspectorPane.throttledGatewayRefresh", err);
        });
    };

    if (elapsed >= THROTTLE_MS) {
      if (gatewayRefreshTimerRef.current) {
        clearTimeout(gatewayRefreshTimerRef.current);
      }
      runRefresh();
    } else if (!gatewayRefreshTimerRef.current) {
      gatewayRefreshTimerRef.current = setTimeout(runRefresh, THROTTLE_MS - elapsed);
    }
  }, [lastTokenEvent?.timestamp]);

  const handleSyncTools = async () => {
    if (syncing) return;
    setSyncing(true);
    setError(null);
    try {
      const report = await api.syncMcpTools();
      setSyncReport(report);
      onToolsSynced?.(report);
      await refreshAll();
    } catch (e) {
      setError(String(e));
    } finally {
      setSyncing(false);
    }
  };

  const handleApplyToolFilter = async () => {
    setFilteringTools(true);
    setError(null);
    try {
      const inv = await api.listSyncedTools(
        domainFilter.trim() || undefined,
        toolQuery.trim() || undefined,
      );
      setInventory(inv);
    } catch (e) {
      setError(String(e));
    } finally {
      setFilteringTools(false);
    }
  };

  const handleRunDiagnose = async () => {
    const prompt = diagPrompt.trim();
    if (!prompt || diagBusy) return;
    setDiagBusy(true);
    setError(null);
    try {
      const res = await api.diagnoseToolRouting(
        prompt,
        8,
        diagDomain.trim() || undefined,
      );
      setDiagResult(res);
    } catch (e) {
      setError(String(e));
    } finally {
      setDiagBusy(false);
    }
  };

  const handleSwitchRoute = async (routeIdOrProvider: string, model?: string) => {
    if (!routeIdOrProvider || switchingRoute) return;
    setSwitchingRoute(true);
    setError(null);
    try {
      const selectedRoute = gateway?.routes.find((r) => r.id === routeIdOrProvider);
      const updated = await api.switchLlmRoute(
        routeIdOrProvider,
        model ?? selectedRoute?.model,
      );
      setGateway(updated);
      onGatewayChanged?.(updated);
      void refreshReadiness();
    } catch (e) {
      setError(String(e));
    } finally {
      setSwitchingRoute(false);
    }
  };

  const handleUpdateFallbackRoutes = async (nextFallbacks: string[]) => {
    if (savingFallback) return;
    setSavingFallback(true);
    setError(null);
    try {
      const cur = await api.getSettings();
      await api.saveSettings({
        provider: cur.providerMode,
        baseUrl: cur.baseUrl,
        model: cur.model,
        visionModel: cur.visionModel ?? undefined,
        models: cur.models,
        pollSecs: cur.pollSecs,
        roles: cur.roles,
        allowExternalRead: cur.allowExternalRead,
        allowedReadDirs: cur.allowedReadDirs,
        manifestUrl: cur.manifestUrl ?? undefined,
        workspacesDir: cur.workspacesDir,
        autoUpdateOnStartup: cur.autoUpdateOnStartup,
        hitlLevel: cur.hitlLevel,
        fallbackRoutes: nextFallbacks,
      });
      const updatedGw = await api.getLlmGatewayStatus();
      setGateway(updatedGw);
      onGatewayChanged?.(updatedGw);
    } catch (e) {
      setError(String(e));
    } finally {
      setSavingFallback(false);
    }
  };

  const handleRequestWebLogin = (provider: WebProviderId) => {
    if (onRequestWebLogin) {
      onRequestWebLogin(provider);
      return;
    }
    void api.openWebLoginWindow(provider).catch((e) => setError(String(e)));
  };

  const handleApproveOptimization = async (proposalId: string) => {
    if (optBusyId || undoBusy) return;
    setOptBusyId(proposalId);
    setError(null);
    try {
      const report = await api.approveImprovementProposal(proposalId);
      const tagsNote =
        report.addedTags.length > 0
          ? ` (+${report.addedTags.join(", ")})`
          : "";
      const msg = `Đã áp dụng đề xuất tối ưu${tagsNote} và làm mới ${report.totalToolsReindexed} công cụ.`;
      await Promise.all([refreshOptimizations(), refreshAll()]);
      onOptimizationsChanged?.(msg);
    } catch (e) {
      setError(String(e));
    } finally {
      setOptBusyId(null);
    }
  };

  const handleRejectOptimization = async (proposalId: string) => {
    if (optBusyId || undoBusy) return;
    setOptBusyId(proposalId);
    setError(null);
    try {
      await api.rejectImprovementProposal(proposalId);
      await refreshOptimizations();
      onOptimizationsChanged?.("Đã bỏ qua đề xuất tối ưu.");
    } catch (e) {
      setError(String(e));
    } finally {
      setOptBusyId(null);
    }
  };

  const handleUndoLastOptimization = async () => {
    if (undoBusy || optBusyId || !optList?.canUndo) return;
    setUndoBusy(true);
    setError(null);
    try {
      const report = await api.revertLastImprovement();
      const msg = `Đã hoàn tác tối ưu gần nhất và khôi phục ${report.totalToolsReloaded} công cụ.`;
      await Promise.all([refreshOptimizations(), refreshAll()]);
      onOptimizationsChanged?.(msg);
    } catch (e) {
      setError(String(e));
    } finally {
      setUndoBusy(false);
    }
  };

  const exportModalRef = useDialogA11y<HTMLDivElement>({
    open: exportModalOpen,
    onClose: () => setExportModalOpen(false),
    canClose: !exportBusy,
  });
  const previewModalRef = useDialogA11y<HTMLDivElement>({
    open: Boolean(previewData),
    onClose: () => {
      setPreviewData(null);
      setPreviewError(null);
    },
    canClose: !previewLoading && !applyBusy,
  });

  const handleOpenExportModal = () => {
    setExportName("Team Routing Pack");
    setExportDescription("");
    setExportAuthor("");
    setExportIncludeHints(true);
    setExportError(null);
    setExportResult(null);
    setExportModalOpen(true);
  };

  const handleSaveExportPack = async () => {
    if (exportBusy) return;
    setExportError(null);
    try {
      const outputPath = await save({
        defaultPath: "team-routing-pack.eaa-opt",
        filters: [{ name: "EAA Optimization Pack", extensions: ["eaa-opt"] }],
      });
      if (!outputPath) return;

      setExportBusy(true);
      const result = await api.exportOptimizationPack(
        outputPath,
        exportName.trim() || undefined,
        exportDescription.trim() || undefined,
        exportAuthor.trim() || undefined,
        exportIncludeHints,
      );
      setExportResult(result);
      setPackBanner({ kind: "ok", message: result.humanSummary });
      onOptimizationsChanged?.(result.humanSummary);
    } catch (e) {
      setExportError(friendlyPackError(e));
    } finally {
      setExportBusy(false);
    }
  };

  const handleStartImportPack = async () => {
    if (importOpening || previewLoading || applyBusy) return;
    setPackBanner(null);
    try {
      const selected = await open({
        multiple: false,
        filters: [{ name: "EAA Optimization Pack", extensions: ["eaa-opt"] }],
      });
      if (!selected || Array.isArray(selected)) return;

      setImportOpening(true);
      const preview = await api.previewOptimizationPack(selected, "merge");
      setPreviewData(preview);
      setPreviewMergeMode(preview.mergeMode);
      setPreviewError(null);
      setHintsExpanded(false);
    } catch (e) {
      setPackBanner({
        kind: "error",
        message: `Unable to open optimization pack: ${friendlyPackError(e)}`,
      });
    } finally {
      setImportOpening(false);
    }
  };

  const handleChangePreviewMode = async (nextMode: OptimizationPackMergeMode) => {
    if (!previewData || previewLoading || applyBusy || nextMode === previewMergeMode) {
      return;
    }
    const previousMode = previewMergeMode;
    setPreviewMergeMode(nextMode);
    setPreviewLoading(true);
    setPreviewError(null);
    try {
      const updated = await api.previewOptimizationPack(previewData.packPath, nextMode);
      setPreviewData(updated);
    } catch (e) {
      setPreviewMergeMode(previousMode);
      setPreviewError(friendlyPackError(e));
    } finally {
      setPreviewLoading(false);
    }
  };

  const handleApplyOptimizationPack = async () => {
    if (!previewData || previewLoading || applyBusy) return;
    setApplyBusy(true);
    setPreviewError(null);
    try {
      const report = await api.importOptimizationPack(
        previewData.packPath,
        previewMergeMode,
      );
      setPreviewData(null);
      await Promise.all([refreshOptimizations(), refreshAll()]);
      setPackBanner({ kind: "ok", message: report.humanSummary });
      onOptimizationsChanged?.(report.humanSummary);
    } catch (e) {
      setPreviewError(friendlyPackError(e));
    } finally {
      setApplyBusy(false);
    }
  };

  const pendingProposals = useMemo(
    () => (optList?.proposals ?? []).filter((p) => p.status === "pending"),
    [optList?.proposals],
  );

  const learnedProposals = useMemo(
    () =>
      (optList?.proposals ?? []).filter(
        (p) => p.status === "approved" || p.status === "reverted",
      ),
    [optList?.proposals],
  );

  const approvedCount = useMemo(
    () => learnedProposals.filter((p) => p.status === "approved").length,
    [learnedProposals],
  );

  const fallbackAddCandidates = useMemo(() => {
    const existing = new Set((gateway?.fallbackRoutes ?? []).map((f) => f.toLowerCase()));
    const candidates: { id: string; label: string }[] = [];
    for (const w of WEB_PROVIDER_LIST) {
      if (!existing.has(w.modelAlias.toLowerCase())) {
        const acc = webAccounts.find((a) => a.provider === w.provider);
        const statusTag = acc?.status === "connected" ? "Gói Web • $0" : "Chưa kết nối";
        candidates.push({
          id: w.modelAlias,
          label: `${w.name} (${w.modelAlias}) — ${statusTag}`,
        });
      }
    }
    for (const r of gateway?.routes ?? []) {
      if (isWebRouteOrModel(r.id) || existing.has(r.id.toLowerCase())) continue;
      candidates.push({
        id: r.id,
        label: `${r.model || r.id} (${r.provider})`,
      });
    }
    return candidates;
  }, [gateway?.fallbackRoutes, gateway?.routes, webAccounts]);

  const domainEntries = useMemo(
    () => Object.entries(inventory?.domains ?? {}),
    [inventory?.domains],
  );

  const activeRouteSelectValue =
    gateway?.activeRouteId ??
    gateway?.routes.find((r) => r.isPrimary)?.id ??
    gateway?.activeProvider ??
    "";

  const displayedTotalIn = Math.max(gateway?.totalInputTokens ?? 0, sessionTokenIn);
  const displayedTotalOut = Math.max(gateway?.totalOutputTokens ?? 0, sessionTokenOut);
  const displayedTotalTokens = Math.max(
    displayedTotalIn + displayedTotalOut,
    sessionTokenIn + sessionTokenOut,
  );
  const displayedCost = Math.max(gateway?.totalCostUsd ?? 0, sessionCostUsd);

  const drawerA11yRef = useDialogA11y<HTMLElement>({
    open: Boolean(isDrawer && onCloseDrawer && !exportModalOpen && !previewData),
    onClose: () => onCloseDrawer?.(),
  });

  return (
    <aside
      ref={drawerA11yRef}
      className={`right-inspector-pane${isDrawer ? " is-drawer" : ""}`}
      role={isDrawer ? "dialog" : undefined}
      aria-modal={isDrawer ? "true" : undefined}
      aria-label={isDrawer ? "Inspector" : undefined}
    >
      {isDrawer && onCloseDrawer && (
        <div className="inspector-drawer-bar">
          <span className="inspector-card-title">Inspector</span>
          <button
            type="button"
            className="inspector-mini-btn inspector-icon-btn"
            onClick={onCloseDrawer}
            title="Đóng Inspector (Esc)"
            aria-label="Đóng Inspector"
          >
            ×
          </button>
        </div>
      )}
      {error && (
        <div className="alert-box" style={{ fontSize: 12, padding: "8px 10px" }}>
          {error}
        </div>
      )}

      {/* Card 1: MCP Apps & Tool Index */}
      <section className="card inspector-card">
        <div className="inspector-card-head">
          <div>
            <div className="inspector-card-title">MCP Apps &amp; Tool Index</div>
            <div className="inspector-card-sub">
              Binary bincode discovery &amp; live process pool
            </div>
          </div>
          <div className="inspector-card-actions">
            <button
              type="button"
              className="inspector-mini-btn inspector-icon-btn"
              disabled={loading}
              onClick={() => void refreshAll()}
              title="Làm mới trạng thái MCP & Tool Index"
            >
              {loading ? "…" : "↻"}
            </button>
            <button
              type="button"
              className="primary inspector-mini-btn"
              disabled={syncing}
              onClick={() => void handleSyncTools()}
            >
              {syncing ? "Syncing…" : "Sync Tools"}
            </button>
          </div>
        </div>

        {/* tools_index.bin & routing_cache.bin badges */}
        <div className="inspector-badge-grid">
          <span className="inspector-chip primary" title={inventory?.indexPath ?? "tools_index.bin"}>
            <strong>tools_index.bin</strong>
            <span>
              {inventory ? `${inventory.totalTools} tools • ${formatBytes(inventory.indexSizeBytes)}` : "Chưa tải"}
            </span>
          </span>
          <span
            className={`inspector-chip ${inventory?.routingCacheExists ? "ok" : ""}`}
            title={inventory?.routingCachePath ?? "routing_cache.bin"}
          >
            <strong>routing_cache.bin</strong>
            <span>{inventory?.routingCacheExists ? "Active" : "Cold"}</span>
          </span>
          <span className="inspector-chip ok" title="MCP tool schemas & embeddings never touch SQLite">
            Zero-SQLite Index
          </span>
          {inventory?.embedderId && (
            <span className="inspector-chip" title="Active tool embedder">
              {inventory.embedderId}
            </span>
          )}
        </div>

        {syncReport && (
          <div className="inspector-sync-banner">
            Synced {syncReport.totalTools} tools across {syncReport.serversSynced.length} servers
            {syncReport.overridesApplied > 0 ? ` • ${syncReport.overridesApplied} overrides` : ""}
            {syncReport.failedServers.length > 0
              ? ` • ${syncReport.failedServers.length} failed`
              : ""}
          </div>
        )}

        {/* Office/CAD/Business MCP process rows */}
        <div className="inspector-subhead">
          <span>MCP Processes ({processes.length})</span>
        </div>
        {processes.length === 0 ? (
          <div className="inspector-empty">Chưa có MCP server nào được cấu hình.</div>
        ) : (
          <div className="inspector-process-list">
            {processes.map((proc) => {
              const dotClass = !proc.enabled
                ? "stopped"
                : proc.alive
                  ? proc.idleSecs > 60
                    ? "idle"
                    : "alive"
                  : "stopped";
              const statusLabel = !proc.enabled
                ? "disabled"
                : proc.alive
                  ? proc.idleSecs > 60
                    ? `idle ${proc.idleSecs}s`
                    : "alive"
                  : "stopped";
              const memoryMb =
                proc.memoryKb !== null ? (proc.memoryKb / 1024).toFixed(1) : null;
              return (
                <div key={proc.serverId} className="inspector-process-row">
                  <div className="inspector-proc-left">
                    <span className={`proc-dot ${dotClass}`} title={statusLabel} />
                    <div style={{ minWidth: 0 }}>
                      <div className="inspector-proc-name">
                        {proc.displayName || proc.serverId}
                      </div>
                      <div className="inspector-proc-meta">
                        <span>{statusLabel}</span>
                        {proc.pid !== null && <span>• PID {proc.pid}</span>}
                        {memoryMb !== null && <span>• {memoryMb} MB</span>}
                        {proc.restartCount > 0 && <span>• ↻{proc.restartCount}</span>}
                        {proc.pingOk === false && (
                          <span style={{ color: "var(--danger)" }}>• ping failed</span>
                        )}
                      </div>
                    </div>
                  </div>
                  <span className="badge" title="Synced tools count">
                    {proc.syncedToolCount} tools
                  </span>
                </div>
              );
            })}
          </div>
        )}

        {/* Expandable Tool Filter */}
        <div className="inspector-expander">
          <button
            type="button"
            className="inspector-expander-btn"
            onClick={() => setToolsFilterOpen((v) => !v)}
          >
            <span>Tool Filter ({inventory?.tools.length ?? 0})</span>
            <span>{toolsFilterOpen ? "▴" : "▾"}</span>
          </button>
          {toolsFilterOpen && (
            <div className="inspector-expander-body">
              <div style={{ display: "flex", gap: 6 }}>
                <select
                  value={domainFilter}
                  onChange={(e) => setDomainFilter(e.target.value)}
                  style={{ flex: "0 0 105px", padding: "5px 7px", fontSize: 12 }}
                >
                  <option value="">All domains</option>
                  {domainEntries.map(([d, count]) => (
                    <option key={d} value={d}>
                      {d} ({count})
                    </option>
                  ))}
                </select>
                <input
                  type="text"
                  placeholder="Tìm tool..."
                  value={toolQuery}
                  onChange={(e) => setToolQuery(e.target.value)}
                  onKeyDown={(e) => {
                    if (e.key === "Enter") void handleApplyToolFilter();
                  }}
                  style={{ padding: "5px 8px", fontSize: 12 }}
                />
                <button
                  type="button"
                  className="inspector-mini-btn"
                  disabled={filteringTools}
                  onClick={() => void handleApplyToolFilter()}
                >
                  {filteringTools ? "…" : "Lọc"}
                </button>
              </div>
              <div className="inspector-tool-list">
                {(inventory?.tools ?? []).slice(0, 30).map((tool) => (
                  <div key={tool.fullName} className="inspector-tool-item">
                    <div style={{ display: "flex", alignItems: "center", gap: 5, flexWrap: "wrap" }}>
                      <code style={{ fontSize: 11 }}>{tool.fullName}</code>
                      {tool.domain && <span className="badge">{tool.domain}</span>}
                      {tool.isCore && <span className="badge ok">core</span>}
                      {tool.isDestructive && <span className="badge danger">destructive</span>}
                    </div>
                    <div className="inspector-tool-desc">{stripBackticks(tool.description)}</div>
                  </div>
                ))}
                {(inventory?.tools.length ?? 0) === 0 && (
                  <div className="inspector-empty">Không có tool khớp bộ lọc.</div>
                )}
              </div>
            </div>
          )}
        </div>

        {/* Expandable Diagnose Routing Tester */}
        <div className="inspector-expander">
          <button
            type="button"
            className="inspector-expander-btn"
            onClick={() => setDiagnoseOpen((v) => !v)}
          >
            <span>Diagnose Routing</span>
            <span>{diagnoseOpen ? "▴" : "▾"}</span>
          </button>
          {diagnoseOpen && (
            <div className="inspector-expander-body">
              <div style={{ display: "flex", flexDirection: "column", gap: 6 }}>
                <input
                  type="text"
                  placeholder="VD: xuất file Excel tính tổng doanh thu..."
                  value={diagPrompt}
                  onChange={(e) => setDiagPrompt(e.target.value)}
                  onKeyDown={(e) => {
                    if (e.key === "Enter") void handleRunDiagnose();
                  }}
                  style={{ padding: "6px 8px", fontSize: 12 }}
                />
                <div style={{ display: "flex", gap: 6 }}>
                  <select
                    value={diagDomain}
                    onChange={(e) => setDiagDomain(e.target.value)}
                    style={{ flex: 1, padding: "5px 7px", fontSize: 12 }}
                  >
                    <option value="">Auto domain</option>
                    {domainEntries.map(([d, count]) => (
                      <option key={d} value={d}>
                        {d} ({count})
                      </option>
                    ))}
                  </select>
                  <button
                    type="button"
                    className="primary inspector-mini-btn"
                    disabled={diagBusy || !diagPrompt.trim()}
                    onClick={() => void handleRunDiagnose()}
                  >
                    {diagBusy ? "Running…" : "Test Route"}
                  </button>
                </div>
              </div>

              {diagResult && (
                <div className="inspector-diag-results">
                  <div className="inspector-diag-meta">
                    <span>
                      Latency: <strong>{diagResult.report.latency_us} µs</strong>
                    </span>
                    <span>
                      Inferred:{" "}
                      <strong>
                        {diagResult.report.inferred_domains.length > 0
                          ? diagResult.report.inferred_domains.join(", ")
                          : "none"}
                      </strong>
                    </span>
                    <button
                      type="button"
                      className="inspector-link-btn"
                      onClick={() => setShowRawTable((v) => !v)}
                    >
                      {showRawTable ? "Cards" : "Table"}
                    </button>
                  </div>

                  {diagResult.report.overlap_warnings.length > 0 && (
                    <div className="warn-box" style={{ fontSize: 11, padding: "6px 8px" }}>
                      {diagResult.report.overlap_warnings.slice(0, 2).map((w, i) => (
                        <div key={i}>{w}</div>
                      ))}
                    </div>
                  )}

                  {showRawTable ? (
                    <pre className="inspector-diag-pre">{diagResult.formattedTable}</pre>
                  ) : (
                    <div className="inspector-diag-rows">
                      {diagResult.report.rows.map((row) => (
                        <div key={row.full_name} className="inspector-diag-row">
                          <div style={{ display: "flex", justifyContent: "space-between", gap: 4 }}>
                            <code style={{ fontSize: 11 }}>
                              #{row.rank} {row.full_name}
                            </code>
                            <strong style={{ fontSize: 11 }}>{row.total_score.toFixed(3)}</strong>
                          </div>
                          <div className="inspector-diag-scores">
                            <span>sem {row.semantic_score.toFixed(2)}</span>
                            <span>kw {row.keyword_score.toFixed(2)}</span>
                            {row.domain_bonus > 0 && <span>+{row.domain_bonus.toFixed(2)}</span>}
                            {row.domain && <span className="badge">{row.domain}</span>}
                          </div>
                        </div>
                      ))}
                    </div>
                  )}
                </div>
              )}
            </div>
          )}
        </div>
      </section>

      {/* Card 2: LLM Gateway & Live Telemetry */}
      <section className="card inspector-card">
        <div className="inspector-card-head">
          <div>
            <div className="inspector-card-title">LLM Gateway &amp; Telemetry</div>
            <div className="inspector-card-sub">
              {gateway
                ? `${gateway.gatewayEnabled ? "Gateway Enabled" : "Direct Provider"} • ${gateway.ledgerCalls} calls (phiên này)`
                : "Đang tải trạng thái gateway..."}
            </div>
          </div>
          {gateway?.activeProvider && (
            <span className="badge primary">{gateway.activeProvider}</span>
          )}
        </div>

        <div className="inspector-field">
          <div style={{ display: "flex", justifyContent: "space-between", alignItems: "center" }}>
            <label>Active Provider / Model</label>
            {onOpenWebAccountsSettings && (
              <button
                type="button"
                className="inspector-link-btn"
                onClick={onOpenWebAccountsSettings}
              >
                Tài khoản Web
              </button>
            )}
          </div>
          <ModelSelector
            gateway={gateway}
            webAccounts={webAccounts}
            activeRouteId={activeRouteSelectValue}
            disabled={switchingRoute}
            onSelectRoute={(routeId, model) => void handleSwitchRoute(routeId, model)}
            onRequestWebLogin={handleRequestWebLogin}
          />
          {gateway && (() => {
            const effModel =
              lastTokenEvent?.effectiveModel ||
              lastTokenEvent?.model ||
              gateway.effectiveModel ||
              gateway.activeModel;
            const reqRoute = lastTokenEvent?.requestedRoute ?? gateway.requestedRoute ?? null;
            const effProvider =
              lastTokenEvent?.effectiveProvider ??
              lastTokenEvent?.provider ??
              gateway.effectiveProvider ??
              gateway.activeProvider;
            const fbReason = lastTokenEvent?.fallbackReason ?? gateway.fallbackReason ?? null;
            const didFallback = Boolean(
              lastTokenEvent?.fallbackUsed ??
                gateway.fallbackUsed ??
                (fbReason ||
                  (reqRoute &&
                    effProvider &&
                    reqRoute.toLowerCase() !== effProvider.toLowerCase())),
            );
            return (
              <div style={{ fontSize: 11, color: "var(--muted)", marginTop: 4 }}>
                Model: <code>{effModel}</code>
                {isWebRouteOrModel(effModel) && (
                  <span className="web-cost-badge compact" style={{ marginLeft: 6 }}>
                    Gói Web • $0
                  </span>
                )}
                {didFallback && (
                  <div
                    className="model-fallback-badge"
                    title={fbReason || `Đã chuyển dự phòng từ ${reqRoute || "primary"} sang ${effModel}`}
                    style={{ marginTop: 4 }}
                  >
                    <span>
                      Fallback: {reqRoute || "primary"} → {effModel}
                    </span>
                  </div>
                )}
                {didFallback && fbReason && (
                  <div className="model-fallback-reason" title={fbReason}>
                    {fbReason}
                  </div>
                )}
              </div>
            );
          })()}
        </div>

        <div className="inspector-fallback-chain">
          <span className="inspector-subhead-label">Fallback Chain:</span>
          {gateway && gateway.fallbackRoutes.length > 0 ? (
            <div className="inspector-chain-pills">
              {gateway.fallbackRoutes.map((routeId, idx) => (
                <span key={`${routeId}-${idx}`} className="badge inspector-fallback-pill">
                  {idx > 0 ? "→ " : ""}
                  {routeId}
                  {isWebRouteOrModel(routeId) && (
                    <span className="web-cost-badge compact" style={{ marginLeft: 4 }}>
                      $0
                    </span>
                  )}
                  <button
                    type="button"
                    className="inspector-pill-remove"
                    disabled={savingFallback}
                    title={`Xóa ${routeId} khỏi Fallback Chain`}
                    onClick={() =>
                      void handleUpdateFallbackRoutes(
                        gateway.fallbackRoutes.filter((f) => f !== routeId),
                      )
                    }
                  >
                    ×
                  </button>
                </span>
              ))}
            </div>
          ) : (
            <div style={{ fontSize: 11, color: "var(--muted)" }}>Chưa có model dự phòng.</div>
          )}
          {fallbackAddCandidates.length > 0 && (
            <select
              value=""
              disabled={savingFallback}
              onChange={(e) => {
                const chosen = e.target.value;
                if (!chosen) return;
                void handleUpdateFallbackRoutes([
                  ...(gateway?.fallbackRoutes ?? []),
                  chosen,
                ]);
              }}
              style={{ fontSize: 11.5, padding: "4px 7px", marginTop: 4 }}
            >
              <option value="">+ Thêm model dự phòng (Web / API / Ollama)...</option>
              {fallbackAddCandidates.map((c) => (
                <option key={c.id} value={c.id}>
                  {c.label}
                </option>
              ))}
            </select>
          )}
        </div>

        <div className="inspector-subhead-label" style={{ marginBottom: -4 }}>
          Thống kê tích lũy (tất cả phiên)
        </div>
        <div className="inspector-telemetry-grid">
          <div className="inspector-telemetry-cell">
            <span className="inspector-tel-label">Input</span>
            <strong className="inspector-tel-val">{formatTokens(displayedTotalIn)}</strong>
          </div>
          <div className="inspector-telemetry-cell">
            <span className="inspector-tel-label">Output</span>
            <strong className="inspector-tel-val">{formatTokens(displayedTotalOut)}</strong>
          </div>
          <div className="inspector-telemetry-cell">
            <span className="inspector-tel-label">Total</span>
            <strong className="inspector-tel-val">{formatTokens(displayedTotalTokens)}</strong>
          </div>
          <div className="inspector-telemetry-cell">
            <span className="inspector-tel-label">Est. Cost</span>
            <strong className="inspector-tel-val">{formatCostUsd(displayedCost)}</strong>
          </div>
          {(gateway?.costPerTaskUsd != null || (gateway && gateway.ledgerCalls > 0)) && (
            <div className="inspector-telemetry-cell">
              <span className="inspector-tel-label">
                {gateway?.costPerTaskUsd != null ? "Cost / Task" : "Cost / Call"}
              </span>
              <strong className="inspector-tel-val">
                {formatCostUsd(
                  gateway?.costPerTaskUsd != null
                    ? gateway.costPerTaskUsd
                    : displayedCost / Math.max(1, gateway?.ledgerCalls ?? 1),
                )}
              </strong>
            </div>
          )}
          {gateway?.passK != null && Number.isFinite(gateway.passK) && (
            <div className="inspector-telemetry-cell">
              <span className="inspector-tel-label">
                {gateway.passKTrials ? `pass^${gateway.passKTrials}` : "pass^k"}
              </span>
              <strong className="inspector-tel-val">
                {(gateway.passK <= 1 ? gateway.passK * 100 : gateway.passK).toFixed(1)}%
              </strong>
            </div>
          )}
        </div>

        {lastTokenEvent && (
          <div className="inspector-last-usage">
            Last turn: <code>{lastTokenEvent.effectiveProvider || lastTokenEvent.provider}</code> /{" "}
            <code>{lastTokenEvent.effectiveModel || lastTokenEvent.model}</code> •{" "}
            {formatTokens(lastTokenEvent.totalTokens)} tok
            {lastTokenEvent.costUsd > 0 ? ` (${formatCostUsd(lastTokenEvent.costUsd)})` : ""}
            {(lastTokenEvent.fallbackUsed ||
              Boolean(lastTokenEvent.fallbackReason) ||
              (lastTokenEvent.requestedRoute &&
                (lastTokenEvent.effectiveProvider || lastTokenEvent.provider) &&
                lastTokenEvent.requestedRoute.toLowerCase() !==
                  (lastTokenEvent.effectiveProvider || lastTokenEvent.provider).toLowerCase())) && (
              <div
                className="model-fallback-badge"
                title={
                  lastTokenEvent.fallbackReason ||
                  `Fallback từ ${lastTokenEvent.requestedRoute || "primary"} sang ${lastTokenEvent.effectiveModel || lastTokenEvent.model}`
                }
                style={{ marginTop: 4 }}
              >
                Fallback: {lastTokenEvent.requestedRoute || "primary"} →{" "}
                {lastTokenEvent.effectiveModel || lastTokenEvent.model}
              </div>
            )}
          </div>
        )}

        {/* Compact Local / Hybrid Agent Debug Block */}
        {(() => {
          const debugModel =
            lastTokenEvent?.effectiveModel ||
            lastTokenEvent?.model ||
            readiness?.effectiveModel ||
            gateway?.effectiveModel ||
            gateway?.activeModel ||
            "—";
          const debugFallbackChain =
            readiness?.fallbackChain ?? gateway?.fallbackRoutes ?? [];
          const debugFallbackUsed = Boolean(
            lastTokenEvent?.fallbackUsed ?? readiness?.fallbackUsed ?? gateway?.fallbackUsed,
          );
          const debugFallbackReason =
            lastTokenEvent?.fallbackReason ??
            readiness?.fallbackReason ??
            gateway?.fallbackReason ??
            null;
          const isLocalActive = Boolean(readiness?.isLocalModel);
          const numCtxWarnings = isLocalActive ? (readiness?.numCtxWarnings ?? []) : [];
          return (
            <div className="inspector-debug-block">
              <div className="inspector-debug-head">
                <span className="inspector-debug-title">Local / Hybrid Debug</span>
                <button
                  type="button"
                  className="inspector-mini-btn inspector-icon-btn"
                  disabled={probingReadiness}
                  title="Kiểm tra lại trạng thái Local / Hybrid"
                  onClick={() => void refreshReadiness()}
                >
                  {probingReadiness ? "…" : "↻"}
                </button>
              </div>
              <div className="inspector-debug-row">
                <span className="inspector-debug-label">Effective:</span>
                <code className="inspector-debug-val" title={debugModel}>
                  {debugModel}
                </code>
              </div>
              <div className="inspector-debug-row">
                <span className="inspector-debug-label">Fallback:</span>
                <span className="inspector-debug-val">
                  {debugFallbackChain.length > 0
                    ? debugFallbackChain.join(" → ")
                    : "Không cấu hình"}
                  {debugFallbackUsed && (
                    <span className="badge warn" style={{ marginLeft: 4 }}>
                      đã dùng
                    </span>
                  )}
                </span>
              </div>
              {debugFallbackUsed && debugFallbackReason && (
                <div className="inspector-debug-reason" title={debugFallbackReason}>
                  Lý do: {debugFallbackReason}
                </div>
              )}
              {readiness && (
                <div className="inspector-debug-row">
                  <span className="inspector-debug-label">Prefix/Ctx:</span>
                  <span className="inspector-debug-val">
                    <span
                      className={`badge ${readiness.prefixCacheStable ? "ok" : "warn"}`}
                      style={{ marginRight: 4 }}
                    >
                      {readiness.prefixCacheStable ? "Prefix ổn định" : "Prefix đổi"}
                    </span>
                    <span title={readiness.prefixStatus}>
                      compact {Math.round(readiness.effectiveCompactTriggerRatio * 100)}% (
                      {Math.round(readiness.compactTriggerRatio * 100)}%)
                    </span>
                  </span>
                </div>
              )}
              {numCtxWarnings.length > 0 && (
                <div className="inspector-debug-warnings">
                  {numCtxWarnings.map((w, idx) => (
                    <div
                      key={`${w.scope}-${idx}`}
                      className="local-ctx-warning compact"
                      title={w.message}
                    >
                      ⚠ {w.scope === "agent_loop" ? "Agent Loop" : "Swarm"}: num_ctx=
                      {w.activeNumCtx} (&lt; {w.recommendedMinCtx.toLocaleString()})
                    </div>
                  ))}
                </div>
              )}
            </div>
          );
        })()}
      </section>

      {/* Card 3: Learned Optimizations */}
      <section className="card inspector-card">
        <div className="inspector-card-head">
          <div>
            <div className="inspector-card-title">Learned Optimizations</div>
            <div className="inspector-card-sub">
              {optList
                ? `${pendingProposals.length} pending • ${approvedCount} learned`
                : "Đang tải đề xuất tự tối ưu..."}
            </div>
          </div>
          <div className="inspector-card-actions">
            <button
              type="button"
              className="inspector-mini-btn inspector-icon-btn"
              disabled={optLoading}
              onClick={() => void refreshOptimizations()}
              title="Làm mới danh sách đề xuất tối ưu"
            >
              {optLoading ? "…" : "↻"}
            </button>
          </div>
        </div>

        <div className="inspector-opt-actions-bar">
          <div className="inspector-opt-actions-group">
            <button
              type="button"
              className="inspector-mini-btn"
              disabled={exportBusy || importOpening || applyBusy}
              onClick={handleOpenExportModal}
              title="Export learned optimizations as a shareable .eaa-opt pack"
            >
              Export Pack
            </button>
            <button
              type="button"
              className="inspector-mini-btn"
              disabled={importOpening || previewLoading || applyBusy}
              onClick={() => void handleStartImportPack()}
              title="Preview and import a .eaa-opt optimization pack"
            >
              {importOpening ? "Loading…" : "Import Pack"}
            </button>
            <button
              type="button"
              className="inspector-mini-btn"
              disabled={undoBusy || !optList?.canUndo}
              onClick={() => void handleUndoLastOptimization()}
              title="Hoàn tác bản tối ưu gần nhất"
            >
              {undoBusy ? "Undoing…" : "Undo Last Optimization"}
            </button>
          </div>
          {optList && optList.historyCount > 0 && (
            <span className="inspector-card-sub">
              {optList.historyCount} bản lưu
            </span>
          )}
        </div>

        {packBanner && (
          <div
            className={
              packBanner.kind === "ok"
                ? "inspector-sync-banner inspector-pack-banner"
                : "alert-box inspector-pack-banner"
            }
          >
            <span>{packBanner.message}</span>
            <button
              type="button"
              className="inspector-link-btn"
              onClick={() => setPackBanner(null)}
              aria-label="Dismiss notification"
            >
              ✕
            </button>
          </div>
        )}

        {/* Pending suggestions first */}
        <div className="inspector-subhead">
          <span>Pending ({pendingProposals.length})</span>
        </div>
        {pendingProposals.length === 0 ? (
          <div className="inspector-empty">
            Chưa có đề xuất tự tối ưu nào đang chờ duyệt.
          </div>
        ) : (
          <div className="inspector-opt-list">
            {pendingProposals.map((item) => {
              const busy = optBusyId === item.proposalId || undoBusy;
              return (
                <div key={item.proposalId} className="inspector-opt-item pending">
                  <div className="inspector-opt-item-head">
                    <span className="badge primary">
                      {formatConfidencePercent(item.confidence)}
                    </span>
                    <span className="badge warn">Pending</span>
                  </div>
                  <div className="inspector-opt-summary">{item.humanReadableSummary}</div>
                  {item.proposedTags.length > 0 && (
                    <div className="inspector-opt-tags">
                      {item.proposedTags.slice(0, 4).map((tag) => (
                        <span key={tag} className="inspector-opt-tag">
                          {tag}
                        </span>
                      ))}
                    </div>
                  )}
                  <div className="inspector-opt-btn-row">
                    <button
                      type="button"
                      className="primary inspector-mini-btn"
                      disabled={busy}
                      onClick={() => void handleApproveOptimization(item.proposalId)}
                    >
                      {optBusyId === item.proposalId ? "Applying…" : "Approve"}
                    </button>
                    <button
                      type="button"
                      className="inspector-mini-btn"
                      disabled={busy}
                      onClick={() => void handleRejectOptimization(item.proposalId)}
                    >
                      Dismiss
                    </button>
                  </div>
                </div>
              );
            })}
          </div>
        )}

        {/* Recently learned items below */}
        <div className="inspector-subhead">
          <span>Recently Learned ({learnedProposals.length})</span>
        </div>
        {learnedProposals.length === 0 ? (
          <div className="inspector-empty">Chưa có tối ưu nào được ghi nhận.</div>
        ) : (
          <div className="inspector-opt-list">
            {learnedProposals.slice(0, 8).map((item) => (
              <div
                key={item.proposalId}
                className={`inspector-opt-item ${item.status === "reverted" ? "reverted" : ""}`}
              >
                <div className="inspector-opt-item-head">
                  <span className={`badge ${item.status === "approved" ? "ok" : "warn"}`}>
                    {item.status === "approved" ? "Learned" : "Reverted"}
                  </span>
                  <span className="inspector-card-sub">
                    {formatConfidencePercent(item.confidence)}
                  </span>
                </div>
                <div className="inspector-opt-summary">{item.humanReadableSummary}</div>
                {item.proposedTags.length > 0 && (
                  <div className="inspector-opt-tags">
                    {item.proposedTags.slice(0, 4).map((tag) => (
                      <span key={tag} className="inspector-opt-tag">
                        {tag}
                      </span>
                    ))}
                  </div>
                )}
              </div>
            ))}
          </div>
        )}
      </section>

      {/* Export Optimization Pack Modal */}
      {exportModalOpen && (
        <div
          className="modal-backdrop"
          role="dialog"
          aria-modal="true"
          aria-labelledby="export-pack-modal-title"
          onClick={() => {
            if (!exportBusy) setExportModalOpen(false);
          }}
        >
          <div
            ref={exportModalRef}
            className="modal-card pack-modal-card"
            onClick={(e) => e.stopPropagation()}
          >
            <div className="pack-modal-header">
              <div>
                <h2 id="export-pack-modal-title" className="pack-modal-title">
                  Export Optimization Pack
                </h2>
                <p className="pack-modal-subtitle">
                  Package your learned tool improvements and routing shortcuts into a
                  shareable <code>.eaa-opt</code> file for teammates.
                </p>
              </div>
              <button
                type="button"
                className="inspector-mini-btn"
                disabled={exportBusy}
                onClick={() => setExportModalOpen(false)}
                aria-label="Close export modal"
              >
                ✕
              </button>
            </div>

            {exportError && (
              <div className="alert-box" style={{ fontSize: 12.5 }}>
                {exportError}
              </div>
            )}

            {exportResult ? (
              <div className="ok-box pack-export-success">
                <div className="pack-export-success-title">
                  Optimization Pack Saved
                </div>
                <div className="pack-export-success-summary">
                  {exportResult.humanSummary}
                </div>
                <div className="pack-summary-chips">
                  <span className="badge ok">
                    {exportResult.toolOverrideCount} tool rules
                  </span>
                  <span className="badge primary">
                    {exportResult.routingHintCount} routing shortcuts
                  </span>
                  <span className="badge">
                    {formatBytes(exportResult.fileSizeBytes)}
                  </span>
                  <span className="badge">v{exportResult.formatVersion}</span>
                </div>
              </div>
            ) : (
              <div className="pack-form-fields">
                <div className="pack-field">
                  <label htmlFor="export-pack-name">Pack Name</label>
                  <input
                    id="export-pack-name"
                    type="text"
                    value={exportName}
                    disabled={exportBusy}
                    onChange={(e) => setExportName(e.target.value)}
                    placeholder="Team Routing Pack"
                  />
                </div>

                <div className="pack-field">
                  <label htmlFor="export-pack-description">
                    Short Description
                  </label>
                  <textarea
                    id="export-pack-description"
                    rows={2}
                    value={exportDescription}
                    disabled={exportBusy}
                    onChange={(e) => setExportDescription(e.target.value)}
                    placeholder="Describe which workflows or team terminology this pack improves..."
                  />
                </div>

                <div className="pack-field">
                  <label htmlFor="export-pack-author">Author / Team</label>
                  <input
                    id="export-pack-author"
                    type="text"
                    value={exportAuthor}
                    disabled={exportBusy}
                    onChange={(e) => setExportAuthor(e.target.value)}
                    placeholder="e.g. Finance Ops, Engineering Team"
                  />
                </div>

                <label className="pack-checkbox-row">
                  <input
                    type="checkbox"
                    checked={exportIncludeHints}
                    disabled={exportBusy}
                    onChange={(e) => setExportIncludeHints(e.target.checked)}
                  />
                  <span>Include learned routing shortcuts</span>
                </label>
              </div>
            )}

            <div className="pack-modal-footer">
              <span className="pack-footer-note">
                Only learned tool improvements are included — private workspace files and
                API keys are never exported.
              </span>
              <div className="pack-footer-actions">
                {exportResult ? (
                  <button
                    type="button"
                    className="primary"
                    onClick={() => setExportModalOpen(false)}
                  >
                    Done
                  </button>
                ) : (
                  <>
                    <button
                      type="button"
                      disabled={exportBusy}
                      onClick={() => setExportModalOpen(false)}
                    >
                      Cancel
                    </button>
                    <button
                      type="button"
                      className="primary"
                      disabled={exportBusy}
                      onClick={() => void handleSaveExportPack()}
                    >
                      {exportBusy ? "Saving Pack…" : "Save .eaa-opt Pack…"}
                    </button>
                  </>
                )}
              </div>
            </div>
          </div>
        </div>
      )}

      {/* Import Pack + Preview Modal */}
      {previewData && (
        <div
          className="modal-backdrop"
          role="dialog"
          aria-modal="true"
          aria-labelledby="import-pack-modal-title"
          onClick={() => {
            if (!previewLoading && !applyBusy) {
              setPreviewData(null);
              setPreviewError(null);
            }
          }}
        >
          <div
            ref={previewModalRef}
            className="modal-card pack-preview-modal-card"
            onClick={(e) => e.stopPropagation()}
          >
            <div className="pack-modal-header">
              <div style={{ minWidth: 0 }}>
                <div className="pack-title-row">
                  <h2 id="import-pack-modal-title" className="pack-modal-title">
                    {previewData.packName}
                  </h2>
                  <span className="badge">v{previewData.formatVersion}</span>
                  {previewData.sha256Verified ? (
                    <span className="badge ok">SHA-256 Verified</span>
                  ) : (
                    <span className="badge danger">Integrity Unverified</span>
                  )}
                </div>
                {previewData.packDescription && (
                  <p className="pack-modal-subtitle">
                    {previewData.packDescription}
                  </p>
                )}
                <div className="pack-meta-row">
                  <span>
                    By <strong>{previewData.author || "Unknown author"}</strong>
                  </span>
                  <span>•</span>
                  <span>Created {formatPackDate(previewData.createdAt)}</span>
                </div>
              </div>
              <button
                type="button"
                className="inspector-mini-btn"
                disabled={previewLoading || applyBusy}
                onClick={() => {
                  setPreviewData(null);
                  setPreviewError(null);
                }}
                aria-label="Close import preview modal"
              >
                ✕
              </button>
            </div>

            {previewError && (
              <div className="alert-box" style={{ fontSize: 12.5 }}>
                {previewError}
              </div>
            )}

            {/* Compatibility Banner */}
            <div
              className={
                previewData.embedderCompatibility === "exact_match"
                  ? "pack-compat-banner ok"
                  : "pack-compat-banner warn"
              }
            >
              <strong>
                {previewData.embedderCompatibility === "exact_match"
                  ? "Model Compatibility: Exact Match"
                  : "Model Compatibility Notice"}
              </strong>
              <span>
                {previewData.embedderCompatibility === "exact_match"
                  ? "This pack matches your local routing model and is ready to apply immediately."
                  : previewData.compatibilityWarning ||
                    "Your local routing model differs from the pack's original model. Tools will be re-indexed automatically after import."}
              </span>
            </div>

            {/* Merge vs Replace All Selector */}
            <div className="pack-mode-grid" role="radiogroup" aria-label="Import mode">
              <label
                className={`pack-mode-card ${previewMergeMode === "merge" ? "selected" : ""}`}
              >
                <div className="pack-mode-head">
                  <input
                    type="radio"
                    name="pack-merge-mode"
                    value="merge"
                    checked={previewMergeMode === "merge"}
                    disabled={previewLoading || applyBusy}
                    onChange={() => void handleChangePreviewMode("merge")}
                  />
                  <span className="pack-mode-title">Merge (Recommended)</span>
                </div>
                <span className="pack-mode-desc">
                  Keeps your existing optimizations and merges new tags and tool
                  improvements from this pack.
                </span>
              </label>

              <label
                className={`pack-mode-card ${previewMergeMode === "replace" ? "selected" : ""}`}
              >
                <div className="pack-mode-head">
                  <input
                    type="radio"
                    name="pack-merge-mode"
                    value="replace"
                    checked={previewMergeMode === "replace"}
                    disabled={previewLoading || applyBusy}
                    onChange={() => void handleChangePreviewMode("replace")}
                  />
                  <span className="pack-mode-title">Replace All</span>
                </div>
                <span className="pack-mode-desc">
                  Replaces your current learned optimizations with the exact rules
                  from this pack.
                </span>
              </label>
            </div>

            {/* Summary Counts & Domains */}
            <div className="pack-summary-box">
              <div className="pack-summary-text">
                {previewLoading ? "Recalculating preview…" : previewData.humanSummary}
              </div>
              <div className="pack-summary-chips">
                <span className="badge ok">+{previewData.addedTools} added</span>
                <span className="badge primary">
                  ~{previewData.updatedTools} updated
                </span>
                <span className="badge danger">
                  -{previewData.removedTools} removed
                </span>
                <span className="badge">+{previewData.totalAddedTags} tags</span>
                {previewData.totalRemovedTags > 0 && (
                  <span className="badge">
                    -{previewData.totalRemovedTags} tags
                  </span>
                )}
                <span className="badge">
                  {previewData.routingHintsCount} routing shortcuts
                </span>
              </div>
              {previewData.coveredDomains.length > 0 && (
                <div className="pack-domain-row">
                  <span className="pack-domain-label">Domains:</span>
                  {previewData.coveredDomains.map((domain) => (
                    <span key={domain} className="inspector-opt-tag">
                      {domain}
                    </span>
                  ))}
                </div>
              )}
            </div>

            {/* Plain-Language Tool Change Cards */}
            <div className="pack-section-header">
              <span>Tool Changes ({previewData.items.length})</span>
              {previewData.unchangedTools > 0 && (
                <span className="inspector-card-sub">
                  {previewData.unchangedTools} unchanged
                </span>
              )}
            </div>
            {previewData.items.length === 0 ? (
              <div className="inspector-empty">
                No tool changes will occur under this mode.
              </div>
            ) : (
              <div className="pack-diff-list">
                {previewData.items.map((item, idx) => (
                  <div
                    key={`${item.displayName}-${item.changeKind}-${idx}`}
                    className={`pack-diff-card kind-${item.changeKind}`}
                  >
                    <div className="pack-diff-card-head">
                      <span className="pack-diff-tool-name">
                        {item.displayName}
                      </span>
                      <span className={`badge ${diffKindBadgeClass(item.changeKind)}`}>
                        {formatDiffKindLabel(item.changeKind)}
                      </span>
                    </div>
                    <div className="pack-diff-summary">{item.humanSummary}</div>
                    {(item.addedTags.length > 0 ||
                      item.removedTags.length > 0 ||
                      item.descriptionChanged ||
                      item.flagsChanged) && (
                      <div className="pack-diff-pills">
                        {item.addedTags.map((tag) => (
                          <span key={`add-${tag}`} className="pack-tag-pill add">
                            +{tag}
                          </span>
                        ))}
                        {item.removedTags.map((tag) => (
                          <span key={`rem-${tag}`} className="pack-tag-pill remove">
                            -{tag}
                          </span>
                        ))}
                        {item.descriptionChanged && (
                          <span className="inspector-opt-tag">
                            Description updated
                          </span>
                        )}
                        {item.flagsChanged && (
                          <span className="inspector-opt-tag">
                            Tool behavior updated
                          </span>
                        )}
                      </div>
                    )}
                  </div>
                ))}
              </div>
            )}

            {/* Collapsible Routing Shortcuts Preview */}
            {(previewData.routingHintsCount > 0 ||
              previewData.routingHintsPreview.length > 0) && (
              <div className="pack-hints-expander">
                <button
                  type="button"
                  className="inspector-expander-btn"
                  onClick={() => setHintsExpanded((v) => !v)}
                >
                  <span>
                    Routing Shortcuts Preview ({previewData.routingHintsCount})
                  </span>
                  <span>{hintsExpanded ? "▴" : "▾"}</span>
                </button>
                {hintsExpanded && (
                  <div className="pack-hints-list">
                    {previewData.routingHintsPreview.length === 0 ? (
                      <div className="inspector-empty">
                        {previewData.routingHintsCount} learned routing shortcuts
                        will be imported.
                      </div>
                    ) : (
                      previewData.routingHintsPreview.map((hint, idx) => (
                        <div key={idx} className="pack-hint-item">
                          {hint}
                        </div>
                      ))
                    )}
                  </div>
                )}
              </div>
            )}

            <div className="pack-modal-footer">
              <span className="pack-footer-note">
                A backup snapshot is created automatically — you can undo this
                import anytime.
              </span>
              <div className="pack-footer-actions">
                <button
                  type="button"
                  disabled={previewLoading || applyBusy}
                  onClick={() => {
                    setPreviewData(null);
                    setPreviewError(null);
                  }}
                >
                  Cancel
                </button>
                <button
                  type="button"
                  className="primary"
                  disabled={previewLoading || applyBusy}
                  onClick={() => void handleApplyOptimizationPack()}
                >
                  {applyBusy ? "Applying Pack…" : "Apply Pack"}
                </button>
              </div>
            </div>
          </div>
        </div>
      )}
    </aside>
  );
}

export default memo(RightInspectorPane);
