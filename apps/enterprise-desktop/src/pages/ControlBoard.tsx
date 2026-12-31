import { lazy, Suspense, useCallback, useEffect, useMemo, useRef, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { open } from "@tauri-apps/plugin-dialog";
import {
  api,
  ArtifactDto,
  FlowGraph,
  formatCostUsd,
  formatTokens,
  JobCardDto,
  JobDetailDto,
  JobUpdatedEvent,
  SwarmRun,
  SwarmStatus,
} from "../api";
import {
  badgeClassForKind,
  fallbackArtifactsFromSnapshots,
  openArtifactExternal,
} from "../utils/artifacts";
import { useDialogA11y } from "../hooks/useDialogA11y";
import { reportNonFatalError } from "../utils/errorReport";
import ArtifactPreviewPanel from "../components/ArtifactPreviewPanel";
import CitationChips, { hybridHitToCitationChip } from "../components/CitationChips";

const SwarmTopologyView = lazy(() => import("../components/SwarmTopologyView"));

export interface ControlBoardProps {
  initialViewMode?: "kanban" | "swarm";
  initialSwarmId?: string | null;
  onViewModeChange?: (mode: "kanban" | "swarm") => void;
  onOpenSkills?: () => void;
  onOpenChatJob?: (jobId: string) => void;
  onEditArtifactInChat?: (
    jobId: string,
    artifact: ArtifactDto,
    instruction: string,
  ) => Promise<void>;
}

const ACTIVE_JOB_STATUSES = new Set(["queued", "planning", "executing", "verifying"]);

const ACTIVE_SWARM_STATUSES = new Set<SwarmStatus>([
  "analyzing",
  "planning",
  "executing",
  "reviewing",
  "evaluating",
  "reworking",
  "improving_skills",
]);

function countSwarmPlanWaves(run: SwarmRun): number {
  const tasks = run.plan?.tasks ?? [];
  if (tasks.length === 0) return 0;
  const byKey = new Map(tasks.map((t) => [t.agentKey, t]));
  const memo = new Map<string, number>();
  const visiting = new Set<string>();

  const depth = (key: string): number => {
    const cached = memo.get(key);
    if (cached !== undefined) return cached;
    if (visiting.has(key)) return 0;
    visiting.add(key);
    const task = byKey.get(key);
    let maxDep = -1;
    if (task) {
      for (const dep of task.dependsOn ?? []) {
        if (dep !== key && byKey.has(dep)) {
          maxDep = Math.max(maxDep, depth(dep));
        }
      }
    }
    visiting.delete(key);
    const d = maxDep + 1;
    memo.set(key, d);
    return d;
  };

  let maxWave = 0;
  for (const t of tasks) {
    maxWave = Math.max(maxWave, depth(t.agentKey) + 1);
  }
  return maxWave;
}

type ColumnKey = "queued" | "running" | "waiting_approval" | "assigned" | "done";

const COLUMNS: { key: ColumnKey; title: string }[] = [
  { key: "queued", title: "Đang chờ" },
  { key: "running", title: "AI đang chạy" },
  { key: "waiting_approval", title: "Chờ duyệt" },
  { key: "assigned", title: "Đã giao việc" },
  { key: "done", title: "Hoàn thành / Lỗi" },
];

function classifyCard(card: JobCardDto): ColumnKey {
  const st = card.job.status;
  if (st === "queued" || st === "paused") return "queued";
  if (st === "planning" || st === "executing" || st === "verifying") return "running";
  if (st === "waiting_approval") return "waiting_approval";
  if (st === "completed" && card.assignedTaskCount > 0) return "assigned";
  return "done";
}

function formatJobTitle(raw: string): string {
  return raw.replace(/`+/g, "").replace(/\s+/g, " ").trim();
}

function statusLabel(st: string): string {
  switch (st) {
    case "queued":
      return "Đang chờ";
    case "planning":
      return "Lập kế hoạch";
    case "executing":
      return "Đang thực thi";
    case "paused":
      return "Tạm dừng";
    case "verifying":
      return "Kiểm chứng";
    case "waiting_approval":
      return "Chờ duyệt";
    case "completed":
      return "Hoàn thành";
    case "failed":
      return "Lỗi";
    case "cancelled":
      return "Đã hủy";
    case "rolled_back":
      return "Đã hoàn tác";
    default:
      return st;
  }
}

export default function ControlBoard({
  initialViewMode = "kanban",
  initialSwarmId = null,
  onViewModeChange,
  onOpenSkills,
  onOpenChatJob,
  onEditArtifactInChat,
}: ControlBoardProps) {
  const [viewMode, setViewMode] = useState<"kanban" | "swarm">(initialViewMode);
  const [focusedSwarmId, setFocusedSwarmId] = useState<string | null>(initialSwarmId);
  const [swarmRuns, setSwarmRuns] = useState<SwarmRun[]>([]);
  const [cards, setCards] = useState<JobCardDto[]>([]);
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [detail, setDetail] = useState<JobDetailDto | null>(null);
  const [note, setNote] = useState("");
  const [approvalBusy, setApprovalBusy] = useState(false);
  const [assigneeEdits, setAssigneeEdits] = useState<Record<string, string>>({});
  const [busyMsg, setBusyMsg] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [flows, setFlows] = useState<FlowGraph[]>([]);
  const [selectedFlowId, setSelectedFlowId] = useState<string>("business-jira-triage");
  const [boardSearch, setBoardSearch] = useState("");
  const [statusFilter, setStatusFilter] = useState<"all" | "active" | "waiting_approval" | "failed">("all");
  const [lightboxUrl, setLightboxUrl] = useState<string | null>(null);
  const [previewArtifacts, setPreviewArtifacts] = useState<ArtifactDto[]>([]);
  const [previewArtifactPath, setPreviewArtifactPath] = useState<string | null>(null);
  const [previewJobId, setPreviewJobId] = useState<string | null>(null);

  const selectedIdRef = useRef<string | null>(selectedId);
  const busyTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const mountedRef = useRef(true);

  const closeDrawer = useCallback(() => {
    setSelectedId(null);
    setLightboxUrl(null);
  }, []);
  const closeLightbox = useCallback(() => setLightboxUrl(null), []);
  const drawerRef = useDialogA11y<HTMLDivElement>({
    open: Boolean(detail) && !lightboxUrl && !previewArtifactPath,
    onClose: closeDrawer,
  });
  const lightboxRef = useDialogA11y<HTMLDivElement>({
    open: Boolean(lightboxUrl),
    onClose: closeLightbox,
  });

  useEffect(() => {
    selectedIdRef.current = selectedId;
  }, [selectedId]);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      if (busyTimerRef.current) clearTimeout(busyTimerRef.current);
    };
  }, []);

  useEffect(() => {
    setViewMode(initialViewMode);
  }, [initialViewMode]);

  useEffect(() => {
    if (initialSwarmId !== undefined) {
      setFocusedSwarmId(initialSwarmId);
    }
  }, [initialSwarmId]);

  const switchViewMode = useCallback(
    (next: "kanban" | "swarm") => {
      setViewMode(next);
      setPreviewArtifactPath(null);
      setPreviewArtifacts([]);
      setPreviewJobId(null);
      setLightboxUrl(null);
      onViewModeChange?.(next);
    },
    [onViewModeChange],
  );

  const refresh = useCallback(async () => {
    try {
      const [list, fl, runs] = await Promise.all([
        api.listJobs(),
        api.listFlows(),
        api.listSwarmRuns().catch((err) => {
          reportNonFatalError("ControlBoard.listSwarmRuns", err);
          return [] as SwarmRun[];
        }),
      ]);
      if (!mountedRef.current) return;
      setCards(list);
      setFlows(fl);
      if (fl.length > 0) {
        setSelectedFlowId((prev) => (fl.some((f) => f.id === prev) ? prev : fl[0].id));
      }
      setSwarmRuns(runs);
    } catch (e) {
      if (mountedRef.current) setError(String(e));
    }
  }, []);

  const loadDetail = useCallback(async (id: string) => {
    try {
      const d = await api.getJobDetail(id);
      if (!mountedRef.current) return;
      setDetail(d);
      const map: Record<string, string> = {};
      for (const t of d.tasks) {
        map[t.id] = t.assignee;
      }
      setAssigneeEdits(map);
    } catch (e) {
      if (mountedRef.current) setError(String(e));
    }
  }, []);

  const hasActiveWork = useMemo(
    () =>
      cards.some((c) => ACTIVE_JOB_STATUSES.has(c.job.status)) ||
      swarmRuns.some((r) => ACTIVE_SWARM_STATUSES.has(r.status)),
    [cards, swarmRuns],
  );

  // Register event listeners once on mount; rely on `job-updated` / `swarm-updated` when idle
  useEffect(() => {
    let active = true;
    refresh();
    const unlistenJobPromise = listen<JobUpdatedEvent>("job-updated", (ev) => {
      if (!active) return;
      refresh();
      const curSelected = selectedIdRef.current;
      if (curSelected && (!ev.payload?.jobId || ev.payload.jobId === curSelected)) {
        loadDetail(curSelected);
      }
    });
    const unlistenSwarmPromise = listen("swarm-updated", () => {
      if (!active) return;
      refresh();
    });
    return () => {
      active = false;
      void unlistenJobPromise.then((u) => u());
      void unlistenSwarmPromise.then((u) => u());
    };
  }, [refresh, loadDetail]);

  // Only poll every 2.5s while at least one job or swarm run is actively executing
  useEffect(() => {
    if (!hasActiveWork) return;
    const timer = setInterval(refresh, 2500);
    return () => clearInterval(timer);
  }, [hasActiveWork, refresh]);

  useEffect(() => {
    if (selectedId) {
      loadDetail(selectedId);
    } else {
      setDetail(null);
    }
  }, [selectedId, loadDetail]);

  const handleStartFlow1 = async () => {
    setError(null);
    const selected = await open({
      multiple: false,
      filters: [{ name: "PDF / Text", extensions: ["pdf", "txt", "csv"] }],
    });
    if (typeof selected !== "string") return;
    setBusyMsg("Đang khởi chạy Luồng 1 (PdfCraft -> GridCraft -> WordCraft)...");
    try {
      const jobId = await api.startFlow1(selected);
      await refresh();
      setSelectedId(jobId);
    } catch (e) {
      setError(String(e));
    } finally {
      setBusyMsg(null);
    }
  };

  const handleCheckMail = async () => {
    setError(null);
    setBusyMsg("Đang kiểm tra hộp thư MailCraft...");
    try {
      const created = await api.checkMail();
      await refresh();
      if (created.length > 0) {
        setSelectedId(created[0]);
      } else {
        setBusyMsg("Không có email mới chưa xử lý.");
        if (busyTimerRef.current) clearTimeout(busyTimerRef.current);
        busyTimerRef.current = setTimeout(() => {
          if (mountedRef.current) setBusyMsg(null);
        }, 2500);
        return;
      }
    } catch (e) {
      setError(String(e));
    }
    setBusyMsg(null);
  };

  const handleApprove = async () => {
    if (!detail || approvalBusy) return;
    setApprovalBusy(true);
    setError(null);
    try {
      await api.approveJob(detail.job.id, note.trim() ? note.trim() : undefined);
      setNote("");
      await refresh();
      await loadDetail(detail.job.id);
    } catch (e) {
      setError(String(e));
    } finally {
      setApprovalBusy(false);
    }
  };

  const handleReject = async () => {
    if (!detail || approvalBusy) return;
    setApprovalBusy(true);
    setError(null);
    try {
      await api.rejectJob(detail.job.id, note.trim() ? note.trim() : undefined);
      setNote("");
      await refresh();
      await loadDetail(detail.job.id);
    } catch (e) {
      setError(String(e));
    } finally {
      setApprovalBusy(false);
    }
  };

  const handleRollback = async () => {
    if (!detail || approvalBusy) return;
    setApprovalBusy(true);
    setError(null);
    try {
      await api.rollbackJob(detail.job.id);
      await refresh();
      await loadDetail(detail.job.id);
    } catch (e) {
      setError(String(e));
    } finally {
      setApprovalBusy(false);
    }
  };

  const runFlowWithOptionalFile = async (flowId: string) => {
    setError(null);
    const flowObj = flows.find((f) => f.id === flowId);
    const triggerNode = flowObj?.nodes.find((n) => n.kind === "trigger");
    const triggerType = String(triggerNode?.config?.trigger_type ?? "");
    const triggerExts = Array.isArray(triggerNode?.config?.extensions)
      ? (triggerNode!.config.extensions as unknown[]).map((x) => String(x)).filter(Boolean)
      : [];
    const needsFilePicker =
      flowId === "pdf-grid-word" ||
      flowId === "cad-qto" ||
      flowId === "media-brief-review" ||
      triggerType === "file_watcher" ||
      triggerExts.length > 0;
    let inputPath: string | undefined;
    if (needsFilePicker) {
      const extensions =
        triggerExts.length > 0
          ? triggerExts
          : ["pdf", "txt", "csv", "dxf", "dwg", "md", "docx", "xlsx"];
      const picked = await open({
        multiple: false,
        filters: [
          {
            name: "Tài liệu / Dữ liệu đầu vào",
            extensions,
          },
        ],
      });
      if (typeof picked !== "string") return;
      inputPath = picked;
    }
    setBusyMsg(`Đang chạy Flow "${flowId}"...`);
    try {
      const jid = await api.startFlow(flowId, inputPath);
      await refresh();
      setSelectedId(jid);
    } catch (e) {
      setError(String(e));
    } finally {
      setBusyMsg(null);
    }
  };

  const handleStartSelectedFlow = async () => {
    if (!selectedFlowId) return;
    await runFlowWithOptionalFile(selectedFlowId);
  };

  const handlePause = async () => {
    if (!detail) return;
    setError(null);
    try {
      await api.pauseJob(detail.job.id);
      await refresh();
      await loadDetail(detail.job.id);
    } catch (e) {
      setError(String(e));
    }
  };

  const handleResume = async () => {
    if (!detail) return;
    setError(null);
    try {
      await api.resumeJob(detail.job.id);
      await refresh();
      await loadDetail(detail.job.id);
    } catch (e) {
      setError(String(e));
    }
  };

  const handleCancel = async () => {
    if (!detail) return;
    setError(null);
    try {
      await api.cancelJob(detail.job.id);
      await refresh();
      await loadDetail(detail.job.id);
    } catch (e) {
      setError(String(e));
    }
  };

  const handleRetry = async () => {
    if (!detail) return;
    setError(null);
    try {
      await api.retryJob(detail.job.id);
      await refresh();
      await loadDetail(detail.job.id);
    } catch (e) {
      setError(String(e));
    }
  };

  const handleAssignTask = async (taskId: string) => {
    if (!detail) return;
    const assignee = (assigneeEdits[taskId] ?? "").trim();
    if (!assignee) return;
    setError(null);
    try {
      await api.assignTask(taskId, assignee);
      await loadDetail(detail.job.id);
      await refresh();
    } catch (e) {
      setError(String(e));
    }
  };

  const handleOpenJobInSwarm = async (jobId: string) => {
    setError(null);
    try {
      const run = await api.getSwarmByJob(jobId);
      if (!run) {
        setError("Không tìm thấy phiên Swarm tương ứng với công việc này.");
        return;
      }
      setFocusedSwarmId(run.id);
      setSelectedId(null);
      switchViewMode("swarm");
    } catch (e) {
      setError(String(e));
    }
  };

  const activeSwarmCount = useMemo(
    () => swarmRuns.filter((r) => ACTIVE_SWARM_STATUSES.has(r.status)).length,
    [swarmRuns],
  );

  const swarmHierarchyStats = useMemo(() => {
    const jobCounts = new Map<string, number>();
    let activeSessions = 0;
    let reworkingRuns = 0;
    let activeRoundSum = 0;
    let maxRound = 0;
    let maxRoundLimit = 0;
    let totalWaves = 0;
    let maxWaves = 0;
    let totalWorkers = 0;
    let activeWorkers = 0;
    let focusSwarmId: string | null = null;

    for (const run of swarmRuns) {
      jobCounts.set(run.jobId, (jobCounts.get(run.jobId) ?? 0) + 1);
      const isActive = ACTIVE_SWARM_STATUSES.has(run.status);
      if (isActive) {
        activeSessions += 1;
        activeRoundSum += run.reworkRound;
        if (!focusSwarmId) focusSwarmId = run.id;
      }
      if (run.status === "reworking") reworkingRuns += 1;
      maxRound = Math.max(maxRound, run.reworkRound);
      maxRoundLimit = Math.max(maxRoundLimit, run.maxReworkRounds);

      const waveCount = countSwarmPlanWaves(run);
      totalWaves += waveCount;
      maxWaves = Math.max(maxWaves, waveCount);

      const workerCount = run.plan?.tasks.length ?? 0;
      totalWorkers += workerCount;
      if (isActive) activeWorkers += workerCount;
    }

    let multiSessionJobs = 0;
    for (const count of jobCounts.values()) {
      if (count >= 2) multiSessionJobs += 1;
    }

    if (!focusSwarmId && swarmRuns.length > 0) {
      focusSwarmId = swarmRuns[0].id;
    }

    return {
      totalSessions: swarmRuns.length,
      activeSessions,
      uniqueJobs: jobCounts.size,
      multiSessionJobs,
      reworkingRuns,
      activeRoundSum,
      maxRound,
      maxRoundLimit,
      totalWaves,
      maxWaves,
      totalWorkers,
      activeWorkers,
      focusSwarmId,
    };
  }, [swarmRuns]);

  const boardTokenStats = useMemo(() => {
    let activeJobs = 0;
    let totalIn = 0;
    let totalOut = 0;
    let totalTokens = 0;
    let totalCostUsd = 0;
    for (const c of cards) {
      if (!["completed", "failed", "cancelled", "rolled_back"].includes(c.job.status)) {
        activeJobs += 1;
      }
      totalIn += c.job.token_in;
      totalOut += c.job.token_out;
      totalTokens += c.totalTokens ?? c.job.token_in + c.job.token_out;
      totalCostUsd += c.job.cost_usd ?? 0;
    }
    return {
      totalJobs: cards.length,
      activeJobs,
      totalIn,
      totalOut,
      totalTokens,
      totalCostUsd,
    };
  }, [cards]);

  const filteredCards = useMemo(() => {
    const q = boardSearch.trim().toLowerCase();
    return cards.filter((c) => {
      if (statusFilter === "active" && ["completed", "failed", "cancelled", "rolled_back"].includes(c.job.status)) {
        return false;
      }
      if (statusFilter === "waiting_approval" && c.job.status !== "waiting_approval") {
        return false;
      }
      if (statusFilter === "failed" && c.job.status !== "failed") {
        return false;
      }
      if (!q) return true;
      return (
        c.job.title.toLowerCase().includes(q) ||
        c.job.source.toLowerCase().includes(q) ||
        c.job.id.toLowerCase().includes(q)
      );
    });
  }, [cards, boardSearch, statusFilter]);

  const detailTotalTokens = detail
    ? (detail.totalTokens ?? detail.job.token_in + detail.job.token_out)
    : 0;
  const detailAgentTokens = detail?.agentTokens ?? [];
  const detailCompactionCount = detail?.compactionCount ?? 0;

  const openArtifactPreview = (jobId: string, list: ArtifactDto[], filePath: string) => {
    setPreviewJobId(jobId);
    setPreviewArtifacts(list);
    setPreviewArtifactPath(filePath);
  };

  const detailArtifacts: ArtifactDto[] = useMemo(() => {
    if (detail?.artifacts && detail.artifacts.length > 0) {
      return detail.artifacts;
    }
    return fallbackArtifactsFromSnapshots(detail?.snapshots, detail?.job.id ?? null);
  }, [detail]);

  return (
    <div className="control-board-root">
      <div className="page-header control-board-topbar">
        <div style={{ display: "flex", alignItems: "center", gap: 14, flexWrap: "wrap" }}>
          <h1>Control Board — Giám sát & Duyệt công việc</h1>
          <div className="view-switcher" role="tablist" aria-label="Chế độ hiển thị Control Board">
            <button
              type="button"
              role="tab"
              aria-selected={viewMode === "kanban"}
              className={viewMode === "kanban" ? "active" : ""}
              onClick={() => switchViewMode("kanban")}
            >
              Bảng Kanban
            </button>
            <button
              type="button"
              role="tab"
              aria-selected={viewMode === "swarm"}
              className={viewMode === "swarm" ? "active" : ""}
              onClick={() => switchViewMode("swarm")}
            >
              <span>Sơ đồ Swarm Multi-Agent</span>
              {activeSwarmCount > 0 && (
                <span className="badge swarm-count-pill">{activeSwarmCount} đang chạy</span>
              )}
            </button>
          </div>
        </div>

        {viewMode === "kanban" ? (
          <div className="toolbar">
            <button className="primary" onClick={handleStartFlow1}>
              Chạy Luồng 1 (PDF→Grid→Word)
            </button>
            <button onClick={() => runFlowWithOptionalFile("cad-qto")}>
              Chạy CAD QTO
            </button>
            <button onClick={() => runFlowWithOptionalFile("media-brief-review")}>
              Chạy Media Brief
            </button>
            <select
              className="kanban-flow-select"
              title={flows.find((f) => f.id === selectedFlowId)?.name ?? ""}
              value={selectedFlowId}
              onChange={(e) => setSelectedFlowId(e.target.value)}
            >
              {flows.map((f) => (
                <option key={f.id} value={f.id}>
                  {f.name}
                </option>
              ))}
            </select>
            <button onClick={handleStartSelectedFlow}>Chạy Flow đã chọn</button>
            <button onClick={handleCheckMail}>Kiểm tra thư mới</button>
            <button onClick={refresh}>Làm mới</button>
          </div>
        ) : (
          <div className="toolbar">
            {onOpenSkills && (
              <button onClick={onOpenSkills}>Quản lý Skills (.md)</button>
            )}
          </div>
        )}
      </div>

      {busyMsg && (
        <div className="warn-box" style={{ marginBottom: 12 }}>
          {busyMsg}
        </div>
      )}
      {error && (
        <div className="alert-box" style={{ marginBottom: 12 }}>
          {error}
        </div>
      )}

      {viewMode === "swarm" ? (
        <Suspense fallback={<div role="status" style={{ padding: 24 }}>Đang tải Sơ đồ Swarm...</div>}>
          <SwarmTopologyView
            initialSwarmId={focusedSwarmId}
            onOpenSkillManager={onOpenSkills}
            onEditArtifactInChat={onEditArtifactInChat}
          />
        </Suspense>
      ) : (
        <>
          <div className="token-summary-bar" aria-label="Thống kê Token toàn bảng Kanban">
            <div className="token-summary-group">
              <div className="token-summary-metric">
                <span>Tổng công việc:</span>
                <strong>{boardTokenStats.totalJobs}</strong>
              </div>
              <div className="token-summary-metric">
                <span>Đang hoạt động:</span>
                <strong>{boardTokenStats.activeJobs}</strong>
              </div>
              <input
                type="text"
                style={{ width: 190, padding: "4px 8px", fontSize: 12 }}
                placeholder="Lọc theo tên / nguồn..."
                value={boardSearch}
                onChange={(e) => setBoardSearch(e.target.value)}
              />
              <select
                style={{ width: 145, padding: "4px 8px", fontSize: 12 }}
                value={statusFilter}
                onChange={(e) =>
                  setStatusFilter(e.target.value as "all" | "active" | "waiting_approval" | "failed")
                }
              >
                <option value="all">Tất cả trạng thái</option>
                <option value="active">Đang hoạt động</option>
                <option value="waiting_approval">Chờ duyệt</option>
                <option value="failed">Lỗi</option>
              </select>
            </div>
            <div className="token-summary-group">
              <div
                className="token-summary-metric"
                title={`Tổng Input: ${boardTokenStats.totalIn.toLocaleString()} tokens`}
              >
                <span>Input:</span>
                <strong>{formatTokens(boardTokenStats.totalIn)}</strong>
              </div>
              <div
                className="token-summary-metric"
                title={`Tổng Output: ${boardTokenStats.totalOut.toLocaleString()} tokens`}
              >
                <span>Output:</span>
                <strong>{formatTokens(boardTokenStats.totalOut)}</strong>
              </div>
              <span
                className="token-pill prominent"
                title={`Tổng toàn bảng: ${boardTokenStats.totalTokens.toLocaleString()} tokens (${boardTokenStats.totalIn.toLocaleString()} in / ${boardTokenStats.totalOut.toLocaleString()} out)`}
              >
                🪙 Tổng Token: <strong>{formatTokens(boardTokenStats.totalTokens)}</strong>
              </span>
              {boardTokenStats.totalCostUsd > 0 && (
                <span className="token-pill" title="Tổng chi phí ước tính">
                  💵 {formatCostUsd(boardTokenStats.totalCostUsd)}
                </span>
              )}
            </div>
          </div>

          {swarmRuns.length > 0 && (
            <div
              className="token-summary-bar"
              role="region"
              aria-label="Tổng quan tiến độ Swarm đa tầng"
              style={{
                background: "linear-gradient(90deg, #f8fafc 0%, #eef2ff 100%)",
                borderColor: "#c7d2fe",
                padding: "7px 12px",
              }}
            >
              <div className="token-summary-group" style={{ gap: 8 }}>
                <span
                  style={{
                    fontSize: 10.5,
                    fontWeight: 700,
                    textTransform: "uppercase",
                    letterSpacing: "0.03em",
                    color: "#4338ca",
                  }}
                >
                  Swarm
                </span>
                <div className="token-summary-metric">
                  <span>Session:</span>
                  <strong>
                    {swarmHierarchyStats.totalSessions}
                    {swarmHierarchyStats.activeSessions > 0
                      ? ` (${swarmHierarchyStats.activeSessions} chạy)`
                      : ""}
                  </strong>
                </div>
                <span style={{ color: "#94a3b8", fontSize: 12 }} aria-hidden="true">
                  →
                </span>
                <div className="token-summary-metric">
                  <span>Round:</span>
                  <strong>
                    R{swarmHierarchyStats.maxRound}/{swarmHierarchyStats.maxRoundLimit}
                  </strong>
                </div>
                <span style={{ color: "#94a3b8", fontSize: 12 }} aria-hidden="true">
                  →
                </span>
                <div className="token-summary-metric">
                  <span>Wave:</span>
                  <strong>
                    {swarmHierarchyStats.maxWaves > 0
                      ? `${swarmHierarchyStats.totalWaves} (max ${swarmHierarchyStats.maxWaves})`
                      : swarmHierarchyStats.totalWaves}
                  </strong>
                </div>
                <span style={{ color: "#94a3b8", fontSize: 12 }} aria-hidden="true">
                  →
                </span>
                <div className="token-summary-metric">
                  <span>Worker:</span>
                  <strong>
                    {swarmHierarchyStats.totalWorkers}
                    {swarmHierarchyStats.activeWorkers > 0
                      ? ` (${swarmHierarchyStats.activeWorkers} chạy)`
                      : ""}
                  </strong>
                </div>
              </div>

              <div className="token-summary-group" style={{ gap: 8 }}>
                {swarmHierarchyStats.multiSessionJobs > 0 && (
                  <span
                    className="badge"
                    style={{
                      background: "#eef2ff",
                      color: "#4338ca",
                      border: "1px solid #c7d2fe",
                      fontSize: 11,
                    }}
                  >
                    {swarmHierarchyStats.multiSessionJobs} chuỗi đa phiên
                  </span>
                )}
                {swarmHierarchyStats.reworkingRuns > 0 && (
                  <span
                    className="badge"
                    style={{
                      background: "#fffbeb",
                      color: "#b45309",
                      border: "1px solid #fcd34d",
                      fontSize: 11,
                    }}
                  >
                    {swarmHierarchyStats.reworkingRuns} đang sửa lại
                  </span>
                )}
                {swarmHierarchyStats.focusSwarmId && (
                  <button
                    type="button"
                    style={{ padding: "3px 9px", fontSize: 11.5 }}
                    onClick={() => {
                      setFocusedSwarmId(swarmHierarchyStats.focusSwarmId);
                      switchViewMode("swarm");
                    }}
                  >
                    Xem sơ đồ Swarm →
                  </button>
                )}
              </div>
            </div>
          )}

          <div className="kanban-grid-wrap">
            <div className="kanban-grid">
            {COLUMNS.map((col) => {
              const items = filteredCards.filter((c) => classifyCard(c) === col.key);
              return (
                <div key={col.key} className="kanban-col">
                  <div className="kanban-col-header">
                    <span>{col.title}</span>
                    <span className="badge">{items.length}</span>
                  </div>
                  {items.map((c) => {
                    const cardTotalTokens =
                      c.totalTokens ?? c.job.token_in + c.job.token_out;
                    const cardAgents = c.agentTokens ?? [];
                    const cleanTitle = formatJobTitle(c.job.title);
                    return (
                      <div
                        key={c.job.id}
                        className="job-card"
                        onClick={() => setSelectedId(c.job.id)}
                      >
                        <div className="job-card-title" title={cleanTitle}>
                          {cleanTitle}
                        </div>
                        <div className="job-card-meta">
                          {c.job.source === "swarm" ? (
                            <span className="badge swarm">Swarm</span>
                          ) : (
                            <span className="badge primary">{c.job.source}</span>
                          )}
                          {c.job.tainted && (
                            <span className="badge tainted">⚠ Dữ liệu ngoài</span>
                          )}
                          <span>Bước: {c.job.step_count}</span>
                          <span>{statusLabel(c.job.status)}</span>
                          <span
                            className="token-pill"
                            title={`Tổng: ${cardTotalTokens.toLocaleString()} tokens (Input: ${c.job.token_in.toLocaleString()} / Output: ${c.job.token_out.toLocaleString()})`}
                          >
                            🪙 {formatTokens(cardTotalTokens)}
                          </span>
                        </div>
                        {cardAgents.length > 1 && (
                          <div className="job-card-agent-tokens">
                            {cardAgents.map((ag) => (
                              <span
                                key={ag.agentKey}
                                className="job-card-agent-badge"
                                title={`${ag.name || ag.agentKey} (${ag.role}): ${ag.totalTokens.toLocaleString()} tokens (in: ${ag.tokenIn.toLocaleString()} / out: ${ag.tokenOut.toLocaleString()})`}
                              >
                                <span className="job-card-agent-name">{ag.name || ag.agentKey}</span>
                                <strong className="job-card-agent-val">
                                  {formatTokens(ag.totalTokens)}
                                </strong>
                              </span>
                            ))}
                          </div>
                        )}
                        {c.artifacts && c.artifacts.length > 0 && (
                          <div
                            className="job-card-artifacts"
                            onClick={(e) => e.stopPropagation()}
                          >
                            {c.artifacts.slice(0, 3).map((art) => (
                              <button
                                key={art.filePath}
                                type="button"
                                className="artifact-pill compact"
                                title={`${art.name} (${art.appLabel}) — Xem nhanh & chỉnh sửa`}
                                onClick={() =>
                                  openArtifactPreview(c.job.id, c.artifacts, art.filePath)
                                }
                              >
                                <span className={`artifact-ext-badge ${badgeClassForKind(art.kind)}`}>
                                  {(art.extension || "FILE").toUpperCase()}
                                </span>
                                <span className="artifact-pill-name">{art.name}</span>
                              </button>
                            ))}
                            {c.artifacts.length > 3 && (
                              <span className="badge">+{c.artifacts.length - 3}</span>
                            )}
                          </div>
                        )}
                        {c.pendingApprovalSummary &&
                          c.pendingApprovalSummary.toLowerCase().includes("prompt injection") && (
                            <div style={{ marginTop: 6 }}>
                              <span className="badge danger">⚠ Cảnh báo Prompt Injection</span>
                            </div>
                          )}
                      </div>
                    );
                  })}
                </div>
              );
            })}
            </div>
          </div>
        </>
      )}

      {detail && (
        <div
          className="drawer-backdrop"
          role="dialog"
          aria-modal="true"
          aria-labelledby="control-board-drawer-title"
          onClick={closeDrawer}
        >
          <div ref={drawerRef} className="drawer" onClick={(e) => e.stopPropagation()}>
            <div style={{ display: "flex", justifyContent: "space-between", gap: 10 }}>
              <div>
                <h2 id="control-board-drawer-title" style={{ margin: "0 0 4px" }}>{formatJobTitle(detail.job.title)}</h2>
                <div style={{ display: "flex", gap: 6, flexWrap: "wrap" }}>
                  <span className="badge primary">{statusLabel(detail.job.status)}</span>
                  {detail.job.source === "swarm" ? (
                    <span className="badge swarm">Swarm</span>
                  ) : (
                    <span className="badge">{detail.job.source}</span>
                  )}
                  {detail.job.tainted && (
                    <span className="badge tainted">⚠ Dữ liệu ngoài (tainted)</span>
                  )}
                </div>
              </div>
              <div style={{ display: "flex", gap: 8, alignItems: "flex-start", flexWrap: "wrap" }}>
                {(detail.job.source === "chat" || detail.job.source === "swarm") && onOpenChatJob && (
                  <button
                    className="primary"
                    onClick={() => {
                      const jid = detail.job.id;
                      setSelectedId(null);
                      onOpenChatJob(jid);
                    }}
                  >
                    Mở trong Copilot Chat
                  </button>
                )}
                {detail.job.source === "swarm" && (
                  <button
                    className="primary"
                    onClick={() => void handleOpenJobInSwarm(detail.job.id)}
                  >
                    Mở trên Sơ đồ Swarm
                  </button>
                )}
                <button onClick={() => setSelectedId(null)}>Đóng</button>
              </div>
            </div>

            <div style={{ fontSize: 12, color: "var(--muted)" }}>
              <div>Job ID: {detail.job.id}</div>
              <div>Workspace: {detail.job.workspace}</div>
              {detail.job.last_error && (
                <div className="alert-box" style={{ marginTop: 8 }}>
                  Lỗi: {detail.job.last_error}
                </div>
              )}
              <div style={{ display: "flex", gap: 8, marginTop: 10, flexWrap: "wrap" }}>
                {["queued", "planning", "executing", "verifying"].includes(detail.job.status) && (
                  <button className="warn" onClick={handlePause}>
                    Tạm dừng (Pause)
                  </button>
                )}
                {detail.job.status === "paused" && (
                  <button className="primary" onClick={handleResume}>
                    Tiếp tục (Resume)
                  </button>
                )}
                {!["completed", "rolled_back", "cancelled"].includes(detail.job.status) && (
                  <button className="danger" onClick={handleCancel}>
                    Hủy công việc (Cancel)
                  </button>
                )}
                {["failed", "cancelled"].includes(detail.job.status) && (
                  <button className="primary" onClick={handleRetry}>
                    Thử lại (Retry)
                  </button>
                )}
              </div>
            </div>

            <div className="token-telemetry-card">
              <div className="token-telemetry-header">
                <div className="section-title" style={{ margin: 0 }}>
                  Thống kê Token &amp; Ngữ cảnh
                </div>
                <span
                  className="token-pill"
                  title={`Tổng: ${detailTotalTokens.toLocaleString()} tokens`}
                >
                  🪙 {detailTotalTokens.toLocaleString()} tokens
                  {detail.job.cost_usd > 0 ? ` • ${formatCostUsd(detail.job.cost_usd)}` : ""}
                </span>
              </div>

              <div className="token-telemetry-kpis">
                <div
                  className="token-telemetry-kpi"
                  title={`${detailTotalTokens.toLocaleString()} tokens`}
                >
                  <div className="token-telemetry-kpi-label">Tổng Tokens</div>
                  <div className="token-telemetry-kpi-val">{formatTokens(detailTotalTokens)}</div>
                </div>
                <div
                  className="token-telemetry-kpi"
                  title={`${detail.job.token_in.toLocaleString()} input tokens`}
                >
                  <div className="token-telemetry-kpi-label">Input</div>
                  <div className="token-telemetry-kpi-val">{formatTokens(detail.job.token_in)}</div>
                </div>
                <div
                  className="token-telemetry-kpi"
                  title={`${detail.job.token_out.toLocaleString()} output tokens`}
                >
                  <div className="token-telemetry-kpi-label">Output</div>
                  <div className="token-telemetry-kpi-val">{formatTokens(detail.job.token_out)}</div>
                </div>
                <div
                  className="token-telemetry-kpi"
                  title="Số lần tự động nén ngữ cảnh (Context Compaction)"
                >
                  <div className="token-telemetry-kpi-label">Nén ngữ cảnh</div>
                  <div className="token-telemetry-kpi-val">{detailCompactionCount} lần</div>
                </div>
              </div>

              {detailAgentTokens.length > 0 && (
                <table className="agent-token-table">
                  <thead>
                    <tr>
                      <th>Agent</th>
                      <th className="num">Input</th>
                      <th className="num">Output</th>
                      <th className="num">Tổng</th>
                      <th style={{ width: 120 }}>Tỉ lệ</th>
                    </tr>
                  </thead>
                  <tbody>
                    {detailAgentTokens.map((ag) => {
                      const pct =
                        detailTotalTokens > 0
                          ? Math.min(100, (ag.totalTokens / detailTotalTokens) * 100)
                          : 0;
                      return (
                        <tr key={ag.agentKey}>
                          <td>
                            <div style={{ fontWeight: 600 }}>{ag.name || ag.agentKey}</div>
                            <div style={{ fontSize: 10, color: "var(--muted)" }}>{ag.role}</div>
                          </td>
                          <td className="num" title={ag.tokenIn.toLocaleString()}>
                            {formatTokens(ag.tokenIn)}
                          </td>
                          <td className="num" title={ag.tokenOut.toLocaleString()}>
                            {formatTokens(ag.tokenOut)}
                          </td>
                          <td className="num" title={ag.totalTokens.toLocaleString()}>
                            <strong>{formatTokens(ag.totalTokens)}</strong>
                          </td>
                          <td>
                            <div style={{ display: "flex", alignItems: "center", gap: 6 }}>
                              <div className="token-bar-track" style={{ flex: 1 }}>
                                <div
                                  className="token-bar-fill"
                                  style={{ width: `${pct}%` }}
                                />
                              </div>
                              <span style={{ fontSize: 11, minWidth: 34, textAlign: "right" }}>
                                {pct.toFixed(0)}%
                              </span>
                            </div>
                          </td>
                        </tr>
                      );
                    })}
                  </tbody>
                </table>
              )}
            </div>

            {((detail.citationHits && detail.citationHits.length > 0) ||
              detail.citations.length > 0) && (
              <div>
                <div className="section-title">Trích dẫn tri thức doanh nghiệp</div>
                {detail.citationHits && detail.citationHits.length > 0 ? (
                  <CitationChips
                    citations={detail.citationHits.map(hybridHitToCitationChip)}
                    compact
                  />
                ) : (
                  <div className="card" style={{ padding: 10 }}>
                    {detail.citations.map((cit, i) => (
                      <div key={i} style={{ fontSize: 13 }}>
                        Áp dụng theo: <strong>{cit}</strong>
                      </div>
                    ))}
                  </div>
                )}
              </div>
            )}

            {detail.approvals.length > 0 && (
              <div>
                <div className="section-title">Phê duyệt Human Gate (Tier 3)</div>
                {detail.approvals.map((ap) => {
                  const hasInj = ap.summary.toLowerCase().includes("prompt injection");
                  let formattedArgs = ap.args_json;
                  try {
                    formattedArgs = JSON.stringify(JSON.parse(ap.args_json), null, 2);
                  } catch (err) {
                    reportNonFatalError("ControlBoard.formatApprovalArgs", err);
                  }
                  return (
                    <div
                      key={ap.id}
                      className={hasInj ? "alert-box" : "warn-box"}
                      style={{ marginBottom: 8 }}
                    >
                      <div style={{ fontWeight: 700, marginBottom: 4 }}>
                        Tool: <code>{ap.tool_name}</code> — Trạng thái: {ap.decision}
                      </div>
                      <div style={{ fontSize: 13, marginBottom: 6 }}>{ap.summary}</div>
                      <pre
                        style={{
                          margin: 0,
                          fontSize: 12,
                          whiteSpace: "pre-wrap",
                          background: "rgba(255,255,255,0.6)",
                          padding: 8,
                          borderRadius: 6,
                          maxHeight: 220,
                          overflow: "auto",
                        }}
                      >
                        {formattedArgs}
                      </pre>
                    </div>
                  );
                })}

                {detail.job.status === "waiting_approval" && (
                  <div style={{ display: "flex", flexDirection: "column", gap: 8 }}>
                    <input
                      type="text"
                      placeholder="Ghi chú duyệt hoặc yêu cầu sửa lại (tùy chọn)"
                      value={note}
                      disabled={approvalBusy}
                      onChange={(e) => setNote(e.target.value)}
                    />
                    <div style={{ display: "flex", gap: 8, flexWrap: "wrap" }}>
                      <button className="primary" disabled={approvalBusy} onClick={handleApprove}>
                        {approvalBusy ? "Đang thực thi..." : "Approve & Thực thi"}
                      </button>
                      <button className="danger" disabled={approvalBusy} onClick={handleReject}>
                        Yêu cầu sửa lại (Reject & Rollback)
                      </button>
                    </div>
                  </div>
                )}
              </div>
            )}

            {detail.tasks.length > 0 && (
              <div>
                <div className="section-title">Thẻ giao việc (Control Board Tasks)</div>
                {detail.tasks.map((t) => (
                  <div key={t.id} className="card" style={{ marginBottom: 8 }}>
                    <div style={{ display: "flex", justifyContent: "space-between", gap: 8 }}>
                      <strong>{t.title}</strong>
                      <span className="badge">{t.status}</span>
                    </div>
                    {t.summary && (
                      <p style={{ margin: "6px 0", fontSize: 13, color: "var(--muted)" }}>
                        {t.summary}
                      </p>
                    )}
                    <div style={{ display: "flex", gap: 8, marginTop: 8 }}>
                      <input
                        type="text"
                        value={assigneeEdits[t.id] ?? t.assignee}
                        onChange={(e) =>
                          setAssigneeEdits((prev) => ({ ...prev, [t.id]: e.target.value }))
                        }
                      />
                      <button onClick={() => handleAssignTask(t.id)}>
                        Giao cho nhân sự
                      </button>
                    </div>
                  </div>
                ))}
              </div>
            )}

            {detail.previews && detail.previews.length > 0 && (
              <div>
                <div className="section-title">Xem Preview (Visual Verifier PNG)</div>
                <div className="preview-grid">
                  {detail.previews.map((p) => (
                    <div key={p.pngPath} className="preview-card">
                      <img
                        src={p.dataUrl}
                        alt={p.filePath}
                        onClick={() => setLightboxUrl(p.dataUrl)}
                      />
                      <div style={{ fontSize: 11, color: "var(--muted)", marginTop: 4 }}>
                        {p.filePath.split(/[\\/]/).pop()}
                      </div>
                    </div>
                  ))}
                </div>
              </div>
            )}

            {detailArtifacts.length > 0 && (
              <div>
                <div className="section-title">
                  Artifacts kết quả ({detailArtifacts.length})
                </div>
                <div style={{ display: "flex", flexDirection: "column", gap: 8 }}>
                  {detailArtifacts.map((art) => (
                    <div key={art.filePath} className="artifact-card">
                      <div style={{ minWidth: 0, flex: 1 }}>
                        <div style={{ display: "flex", alignItems: "center", gap: 6, flexWrap: "wrap" }}>
                          <span className={`artifact-ext-badge ${badgeClassForKind(art.kind)}`}>
                            {(art.extension || "FILE").toUpperCase()}
                          </span>
                          <strong style={{ fontSize: 13 }}>{art.name}</strong>
                          <span className="badge primary">{art.appLabel}</span>
                          {art.producer && <span className="badge">@{art.producer}</span>}
                        </div>
                        <div style={{ fontSize: 11, color: "var(--muted)", marginTop: 3, wordBreak: "break-all" }}>
                          {art.filePath}
                        </div>
                      </div>
                      <div style={{ display: "flex", gap: 6, flexWrap: "wrap" }}>
                        <button
                          className="primary"
                          style={{ padding: "5px 10px", fontSize: 12 }}
                          onClick={() => openArtifactPreview(detail.job.id, detailArtifacts, art.filePath)}
                        >
                          Xem nhanh
                        </button>
                        <button
                          style={{ padding: "5px 9px", fontSize: 12 }}
                          onClick={() =>
                            void openArtifactExternal(art.filePath).catch((e) => setError(String(e)))
                          }
                        >
                          Mở bằng {art.appLabel}
                        </button>
                        <button
                          style={{ padding: "5px 9px", fontSize: 12 }}
                          onClick={() => api.revealArtifactInFolder(art.filePath).catch((e) => setError(String(e)))}
                        >
                          Thư mục
                        </button>
                      </div>
                    </div>
                  ))}
                  {detail.job.status !== "rolled_back" && (
                    <div style={{ marginTop: 4 }}>
                      <button className="warn" onClick={handleRollback}>
                        Hoàn tác toàn bộ (Rollback 1 chạm)
                      </button>
                    </div>
                  )}
                </div>
              </div>
            )}

            <div>
              <div className="section-title">Nhật ký các bước ({detail.steps.length})</div>
              <table className="table">
                <thead>
                  <tr>
                    <th>#</th>
                    <th>Tool</th>
                    <th>Trạng thái</th>
                    <th>Thời gian</th>
                  </tr>
                </thead>
                <tbody>
                  {detail.steps.map((s) => (
                    <tr key={s.id}>
                      <td>{s.step_no}</td>
                      <td>{s.tool_name ?? "-"}</td>
                      <td>{s.status}</td>
                      <td>{s.latency_ms}ms</td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          </div>
        </div>
      )}

      {previewArtifactPath && previewArtifacts.length > 0 && (
        <ArtifactPreviewPanel
          artifacts={previewArtifacts}
          selectedPath={previewArtifactPath}
          onSelectPath={(fp) => setPreviewArtifactPath(fp)}
          onClose={() => {
            setPreviewArtifactPath(null);
            setPreviewArtifacts([]);
            setPreviewJobId(null);
          }}
          mode="drawer"
          onRequestEdit={
            onEditArtifactInChat && previewJobId
              ? async (art, instr) => {
                  await onEditArtifactInChat(previewJobId, art, instr);
                }
              : undefined
          }
        />
      )}

      {lightboxUrl && (
        <div
          className="palette-backdrop"
          role="dialog"
          aria-modal="true"
          aria-labelledby="control-board-lightbox-title"
          onClick={closeLightbox}
        >
          <div
            ref={lightboxRef}
            className="palette-box"
            style={{ width: "min(860px, 95vw)" }}
            onClick={(e) => e.stopPropagation()}
          >
            <div style={{ display: "flex", justifyContent: "space-between", marginBottom: 8 }}>
              <strong id="control-board-lightbox-title">Xem Preview Tài liệu (Visual Verifier)</strong>
              <button onClick={closeLightbox}>Đóng</button>
            </div>
            <img src={lightboxUrl} alt="Document preview" style={{ width: "100%", borderRadius: 8 }} />
          </div>
        </div>
      )}
    </div>
  );
}
