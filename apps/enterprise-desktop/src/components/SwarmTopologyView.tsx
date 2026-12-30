import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { open } from "@tauri-apps/plugin-dialog";
import {
  api,
  ArtifactDto,
  formatTokens,
  SkillDocument,
  SkillImprovementProposal,
  StartSwarmInput,
  SwarmAgentNode,
  SwarmAgentStatus,
  SwarmDetailDto,
  SwarmMessage,
  SwarmRun,
  SwarmStatus,
} from "../api";
import {
  badgeClassForKind,
  fallbackArtifactsFromPaths,
  openArtifactExternal,
} from "../utils/artifacts";
import ArtifactPreviewPanel from "./ArtifactPreviewPanel";
import ChatMarkdown, { stripMarkdown } from "./ChatMarkdown";
import { useDialogA11y } from "../hooks/useDialogA11y";
import "./SwarmTopologyView.css";

export interface SwarmTopologyViewProps {
  initialSwarmId?: string | null;
  onOpenSkillManager?: () => void;
  onEditArtifactInChat?: (
    jobId: string,
    artifact: ArtifactDto,
    instruction: string,
  ) => Promise<void>;
}

type InspectorTab = "messages" | "results" | "evaluation" | "skills" | "tokens";

interface SvgEdge {
  id: string;
  d: string;
  kind: "flow" | "active" | "done" | "rework";
  label?: string;
  labelX?: number;
  labelY?: number;
}

const ACTIVE_SWARM_STATUSES = new Set<SwarmStatus>([
  "analyzing",
  "planning",
  "executing",
  "reviewing",
  "evaluating",
  "reworking",
  "improving_skills",
]);

const ACTIVE_AGENT_STATUSES = new Set<SwarmAgentStatus>([
  "thinking",
  "running",
  "reviewing",
  "reworking",
]);

const WORKFLOW_PHASES: {
  key: SwarmStatus;
  label: string;
  shortDesc: string;
}[] = [
  { key: "analyzing", label: "Phân tích", shortDesc: "Đọc yêu cầu & ngữ cảnh" },
  { key: "planning", label: "Lập kế hoạch", shortDesc: "Chọn Skill & chia wave" },
  { key: "executing", label: "Thực thi song song", shortDesc: "Chạy các Worker Agent" },
  { key: "reviewing", label: "Rà soát", shortDesc: "Kiểm tra chéo kết quả" },
  { key: "evaluating", label: "Đánh giá", shortDesc: "Chấm điểm & quyết định rework" },
  { key: "completed", label: "Hoàn tất", shortDesc: "Xuất kết quả cuối cùng" },
];

const PROMPT_EXAMPLES = [
  "Phân tích dữ liệu từ tài liệu đầu vào, lập bảng tổng hợp Excel và viết báo cáo điều hành bằng Word.",
  "Rà soát quy trình nghiệp vụ hiện tại, đối chiếu SOP và đề xuất danh sách hành động cho nhóm.",
  "Tổng hợp báo cáo tiến độ dự án, phân loại rủi ro theo mức độ ưu tiên và xuất bản tóm tắt.",
];

function isSwarmActive(status: SwarmStatus): boolean {
  return ACTIVE_SWARM_STATUSES.has(status);
}

function isAgentActive(status: SwarmAgentStatus): boolean {
  return ACTIVE_AGENT_STATUSES.has(status);
}

function swarmStatusMeta(status: SwarmStatus): {
  label: string;
  bg: string;
  color: string;
  border: string;
} {
  switch (status) {
    case "analyzing":
      return { label: "Đang phân tích", bg: "#eff6ff", color: "#1d4ed8", border: "#bfdbfe" };
    case "planning":
      return { label: "Lập kế hoạch", bg: "#eff6ff", color: "#1d4ed8", border: "#bfdbfe" };
    case "executing":
      return { label: "Đang thực thi", bg: "#dbeafe", color: "#1e40af", border: "#93c5fd" };
    case "reviewing":
      return { label: "Đang rà soát", bg: "#f3e8ff", color: "#6d28d9", border: "#d8b4fe" };
    case "evaluating":
      return { label: "Đang đánh giá", bg: "#e0f2fe", color: "#0369a1", border: "#bae6fd" };
    case "reworking":
      return { label: "Đang làm lại", bg: "#fffbeb", color: "#b45309", border: "#fcd34d" };
    case "improving_skills":
      return { label: "Cải tiến Skill", bg: "#f5f3ff", color: "#6d28d9", border: "#ddd6fe" };
    case "completed":
      return { label: "Hoàn tất", bg: "#f0fdf4", color: "#166534", border: "#bbf7d0" };
    case "failed":
      return { label: "Thất bại", bg: "#fef2f2", color: "#b91c1c", border: "#fecaca" };
    case "cancelled":
      return { label: "Đã hủy", bg: "#f1f5f9", color: "#475569", border: "#cbd5e1" };
  }
}

function agentStatusMeta(status: SwarmAgentStatus): {
  label: string;
  bg: string;
  color: string;
  border: string;
} {
  switch (status) {
    case "queued":
      return { label: "Chờ lượt", bg: "#f1f5f9", color: "#475569", border: "#cbd5e1" };
    case "thinking":
      return { label: "Đang suy luận", bg: "#eff6ff", color: "#1d4ed8", border: "#bfdbfe" };
    case "running":
      return { label: "Đang chạy", bg: "#dbeafe", color: "#1e40af", border: "#93c5fd" };
    case "reviewing":
      return { label: "Rà soát", bg: "#f3e8ff", color: "#6d28d9", border: "#d8b4fe" };
    case "reworking":
      return { label: "Làm lại", bg: "#fffbeb", color: "#b45309", border: "#fcd34d" };
    case "completed":
      return { label: "Hoàn thành", bg: "#f0fdf4", color: "#166534", border: "#bbf7d0" };
    case "failed":
      return { label: "Lỗi", bg: "#fef2f2", color: "#b91c1c", border: "#fecaca" };
    case "skipped":
      return { label: "Bỏ qua", bg: "#f8fafc", color: "#64748b", border: "#e2e8f0" };
  }
}

function roleMeta(role: SwarmAgentNode["role"]): {
  label: string;
  accent: string;
  icon: string;
} {
  switch (role) {
    case "orchestrator":
      return { label: "Orchestrator", accent: "#2563eb", icon: "🧭" };
    case "subagent":
      return { label: "Worker Subagent", accent: "#0891b2", icon: "⚙️" };
    case "evaluator":
      return { label: "Evaluator", accent: "#d97706", icon: "⚖️" };
    case "skill_improver":
      return { label: "Skill-Improver", accent: "#7c3aed", icon: "✨" };
  }
}

function messageKindBadge(kind: SwarmMessage["kind"]): {
  label: string;
  bg: string;
  color: string;
} {
  switch (kind) {
    case "plan":
      return { label: "PLAN", bg: "#dbeafe", color: "#1e40af" };
    case "skill_selected":
      return { label: "SKILL", bg: "#ede9fe", color: "#5b21b6" };
    case "dispatch":
      return { label: "DISPATCH", bg: "#e0f2fe", color: "#0369a1" };
    case "progress":
      return { label: "PROGRESS", bg: "#f1f5f9", color: "#334155" };
    case "tool_call":
      return { label: "TOOL", bg: "#ecfeff", color: "#0e7490" };
    case "result":
      return { label: "RESULT", bg: "#dcfce7", color: "#166534" };
    case "review":
      return { label: "REVIEW", bg: "#f3e8ff", color: "#6d28d9" };
    case "evaluation":
      return { label: "EVAL", bg: "#fef3c7", color: "#92400e" };
    case "rework":
      return { label: "REWORK", bg: "#ffedd5", color: "#c2410c" };
    case "skill_proposal":
      return { label: "PROPOSAL", bg: "#f5f3ff", color: "#7c3aed" };
    case "done":
      return { label: "DONE", bg: "#bbf7d0", color: "#14532d" };
    case "error":
      return { label: "ERROR", bg: "#fee2e2", color: "#991b1b" };
  }
}

function phaseIndexForStatus(status: SwarmStatus): number {
  switch (status) {
    case "analyzing":
      return 0;
    case "planning":
      return 1;
    case "executing":
      return 2;
    case "reviewing":
      return 3;
    case "evaluating":
    case "reworking":
    case "improving_skills":
      return 4;
    case "completed":
      return 5;
    case "failed":
    case "cancelled":
      return -1;
  }
}

function formatTimeShort(iso: string | null | undefined): string {
  if (!iso) return "";
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return iso;
  return d.toLocaleTimeString("vi-VN", {
    hour: "2-digit",
    minute: "2-digit",
    second: "2-digit",
  });
}

function computeSubagentWaves(subagents: SwarmAgentNode[]): SwarmAgentNode[][] {
  if (subagents.length === 0) return [];
  const byKey = new Map<string, SwarmAgentNode>();
  for (const a of subagents) {
    byKey.set(a.agentKey, a);
  }
  const memo = new Map<string, number>();
  const visiting = new Set<string>();

  const getWave = (key: string): number => {
    const cached = memo.get(key);
    if (cached !== undefined) return cached;
    if (visiting.has(key)) return 0; // cycle guard
    visiting.add(key);
    const node = byKey.get(key);
    let maxDep = -1;
    if (node) {
      for (const dep of node.dependsOn) {
        if (dep !== key && byKey.has(dep)) {
          maxDep = Math.max(maxDep, getWave(dep));
        }
      }
    }
    visiting.delete(key);
    const wave = maxDep + 1;
    memo.set(key, wave);
    return wave;
  };

  const buckets = new Map<number, SwarmAgentNode[]>();
  for (const a of subagents) {
    const w = getWave(a.agentKey);
    const arr = buckets.get(w) ?? [];
    arr.push(a);
    buckets.set(w, arr);
  }

  return Array.from(buckets.keys())
    .sort((a, b) => a - b)
    .map((w) => buckets.get(w) ?? []);
}

function scoreColor(score: number | null): string {
  if (score === null) return "var(--muted)";
  if (score >= 80) return "#16a34a";
  if (score >= 60) return "#d97706";
  return "#dc2626";
}

export function SwarmTopologyView({
  initialSwarmId,
  onOpenSkillManager,
  onEditArtifactInChat,
}: SwarmTopologyViewProps) {
  const [runs, setRuns] = useState<SwarmRun[]>([]);
  const [selectedSwarmId, setSelectedSwarmId] = useState<string | null>(
    initialSwarmId ?? null,
  );
  const [detail, setDetail] = useState<SwarmDetailDto | null>(null);
  const [jobArtifacts, setJobArtifacts] = useState<ArtifactDto[]>([]);
  const [previewArtifactPath, setPreviewArtifactPath] = useState<string | null>(null);
  const [skills, setSkills] = useState<SkillDocument[]>([]);
  const [selectedAgentKey, setSelectedAgentKey] = useState<string | null>(null);
  const [activeTab, setActiveTab] = useState<InspectorTab>("messages");
  const [error, setError] = useState<string | null>(null);
  const [busyMsg, setBusyMsg] = useState<string | null>(null);
  const [proposalBusyId, setProposalBusyId] = useState<string | null>(null);
  const [expandedProposals, setExpandedProposals] = useState<Record<string, boolean>>({});

  // Launcher modal state
  const [launcherOpen, setLauncherOpen] = useState(false);
  const [promptInput, setPromptInput] = useState("");
  const [inputPath, setInputPath] = useState("");
  const [maxReworkRounds, setMaxReworkRounds] = useState<number>(10);
  const [selectedSkillHints, setSelectedSkillHints] = useState<string[]>([]);
  const [autoApplySkills, setAutoApplySkills] = useState<boolean>(false);
  const [launching, setLaunching] = useState(false);
  const closeLauncher = useCallback(() => {
    if (!launching) setLauncherOpen(false);
  }, [launching]);
  const launcherDialogRef = useDialogA11y<HTMLDivElement>({
    open: launcherOpen,
    onClose: closeLauncher,
    canClose: !launching,
  });
  const [rerunningId, setRerunningId] = useState<string | null>(null);
  const [sidebarCollapsed, setSidebarCollapsed] = useState<boolean>(false);

  // Topology measurement & lifecycle refs
  const canvasRef = useRef<HTMLDivElement | null>(null);
  const canvasInnerRef = useRef<HTMLDivElement | null>(null);
  const nodeRefs = useRef<Record<string, HTMLDivElement | null>>({});
  const selectedSwarmIdRef = useRef<string | null>(selectedSwarmId);
  const detailReqIdRef = useRef(0);
  const busyTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const swarmRefreshTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const lastSwarmEventAtRef = useRef<number>(0);
  const mountedRef = useRef(true);
  const [svgSize, setSvgSize] = useState<{ w: number; h: number }>({ w: 800, h: 460 });
  const [edges, setEdges] = useState<SvgEdge[]>([]);

  useEffect(() => {
    selectedSwarmIdRef.current = selectedSwarmId;
  }, [selectedSwarmId]);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      if (busyTimerRef.current) {
        clearTimeout(busyTimerRef.current);
      }
      if (swarmRefreshTimerRef.current) {
        clearTimeout(swarmRefreshTimerRef.current);
        swarmRefreshTimerRef.current = null;
      }
    };
  }, []);

  const loadRuns = useCallback(async () => {
    try {
      const list = await api.listSwarmRuns();
      if (!mountedRef.current) return;
      setRuns(list);
      setSelectedSwarmId((prev) => {
        if (prev && list.some((r) => r.id === prev)) return prev;
        if (initialSwarmId && list.some((r) => r.id === initialSwarmId)) return initialSwarmId;
        return list[0]?.id ?? null;
      });
    } catch (e) {
      if (mountedRef.current) setError(String(e));
    }
  }, [initialSwarmId]);

  const loadSkills = useCallback(async () => {
    try {
      const list = await api.listSkills();
      if (mountedRef.current) setSkills(list);
    } catch (e) {
      if (mountedRef.current) setError(String(e));
    }
  }, []);

  const loadDetail = useCallback(async (swarmId: string) => {
    const reqId = ++detailReqIdRef.current;
    try {
      const d = await api.getSwarmDetail(swarmId);
      if (!mountedRef.current || reqId !== detailReqIdRef.current) return;
      setDetail(d);
      if (d?.run?.jobId) {
        try {
          const arts = await api.listJobArtifacts(d.run.jobId);
          if (mountedRef.current && reqId === detailReqIdRef.current) {
            setJobArtifacts(arts);
          }
        } catch {
          if (mountedRef.current && reqId === detailReqIdRef.current) {
            setJobArtifacts([]);
          }
        }
      } else {
        setJobArtifacts([]);
      }
    } catch (e) {
      if (mountedRef.current && reqId === detailReqIdRef.current) {
        setError(String(e));
      }
    }
  }, []);

  useEffect(() => {
    loadRuns();
    loadSkills();
  }, [loadRuns, loadSkills]);

  useEffect(() => {
    if (initialSwarmId) {
      setSelectedSwarmId(initialSwarmId);
    }
  }, [initialSwarmId]);

  useEffect(() => {
    setExpandedProposals({});
    setPreviewArtifactPath(null);
    if (selectedSwarmId) {
      loadDetail(selectedSwarmId);
    } else {
      setDetail(null);
      setJobArtifacts([]);
    }
    setSelectedAgentKey(null);
  }, [selectedSwarmId, loadDetail]);

  const selectedRunIsActive = useMemo(() => {
    if (detail?.run) return isSwarmActive(detail.run.status);
    const found = runs.find((r) => r.id === selectedSwarmId);
    return found ? isSwarmActive(found.status) : false;
  }, [detail, runs, selectedSwarmId]);

  // Register swarm-updated & skill-proposals-updated listeners once on mount
  useEffect(() => {
    let active = true;
    const scheduleRefresh = () => {
      lastSwarmEventAtRef.current = Date.now();
      if (swarmRefreshTimerRef.current) return;
      swarmRefreshTimerRef.current = setTimeout(() => {
        swarmRefreshTimerRef.current = null;
        if (!active) return;
        loadRuns();
        const curId = selectedSwarmIdRef.current;
        if (curId) {
          loadDetail(curId);
        }
      }, 250);
    };
    const unlistenSwarm = listen("swarm-updated", () => {
      if (!active) return;
      scheduleRefresh();
    });
    const unlistenProposals = listen("skill-proposals-updated", () => {
      if (!active) return;
      lastSwarmEventAtRef.current = Date.now();
      const curId = selectedSwarmIdRef.current;
      if (curId) {
        loadDetail(curId);
      }
    });
    return () => {
      active = false;
      if (swarmRefreshTimerRef.current) {
        clearTimeout(swarmRefreshTimerRef.current);
        swarmRefreshTimerRef.current = null;
      }
      unlistenSwarm.then((unlisten) => unlisten());
      unlistenProposals.then((unlisten) => unlisten());
    };
  }, [loadRuns, loadDetail]);

  // 1500ms fallback polling only while the selected run is active and no recent events arrived
  useEffect(() => {
    if (!selectedSwarmId || !selectedRunIsActive) return;
    const timer = setInterval(() => {
      if (Date.now() - lastSwarmEventAtRef.current < 2500) {
        return;
      }
      loadRuns();
      loadDetail(selectedSwarmId);
    }, 1500);
    return () => clearInterval(timer);
  }, [selectedSwarmId, selectedRunIsActive, loadRuns, loadDetail]);

  // Partition visible diagram agents by role (exclude background skill_improver) & prune stale nodeRefs
  const { orchestrators, waves, evaluators, subagents } = useMemo(() => {
    const visibleAgents = (detail?.agents ?? []).filter((a) => a.role !== "skill_improver");
    const activeKeys = new Set(visibleAgents.map((a) => a.agentKey));
    for (const key of Object.keys(nodeRefs.current)) {
      if (!activeKeys.has(key)) {
        delete nodeRefs.current[key];
      }
    }
    const orch = visibleAgents.filter((a) => a.role === "orchestrator");
    const subs = visibleAgents.filter((a) => a.role === "subagent");
    const evals = visibleAgents.filter((a) => a.role === "evaluator");
    return {
      orchestrators: orch,
      subagents: subs,
      waves: computeSubagentWaves(subs),
      evaluators: evals,
    };
  }, [detail?.agents]);

  // Compute horizontal SVG connections from measured DOM node boxes
  const recomputeEdges = useCallback(() => {
    const container = canvasInnerRef.current;
    if (!container || !detail) {
      setEdges([]);
      return;
    }

    const cRect = container.getBoundingClientRect();
    let maxRight = Math.ceil(cRect.width);
    let maxBottom = Math.ceil(cRect.height);

    const boxes = new Map<
      string,
      { left: number; right: number; top: number; bottom: number; cx: number; cy: number }
    >();

    let maxNodeBottom = 0;
    for (const agent of detail.agents) {
      if (agent.role === "skill_improver") continue;
      const el = nodeRefs.current[agent.agentKey];
      if (!el) continue;
      const r = el.getBoundingClientRect();
      const left = r.left - cRect.left;
      const top = r.top - cRect.top;
      const right = left + r.width;
      const bottom = top + r.height;
      maxNodeBottom = Math.max(maxNodeBottom, bottom);
      maxRight = Math.max(maxRight, right + 24);
      maxBottom = Math.max(maxBottom, bottom + 24);
      boxes.set(agent.agentKey, {
        left,
        right,
        top,
        bottom,
        cx: left + r.width / 2,
        cy: top + r.height / 2,
      });
    }

    const nextEdges: SvgEdge[] = [];
    const subKeySet = new Set(subagents.map((s) => s.agentKey));

    const makeHorizontalCurve = (
      fromKey: string,
      toKey: string,
      fromAgent?: SwarmAgentNode,
      toAgent?: SwarmAgentNode,
    ) => {
      const b1 = boxes.get(fromKey);
      const b2 = boxes.get(toKey);
      if (!b1 || !b2) return;
      const x1 = b1.right;
      const y1 = b1.cy;
      const x2 = b2.left;
      const y2 = b2.cy;
      const dx = Math.max(28, Math.abs(x2 - x1) * 0.45);
      const d = `M ${x1} ${y1} C ${x1 + dx} ${y1}, ${x2 - dx} ${y2}, ${x2} ${y2}`;
      let kind: SvgEdge["kind"] = "flow";
      if (
        (toAgent && isAgentActive(toAgent.status)) ||
        (fromAgent && isAgentActive(fromAgent.status))
      ) {
        kind = "active";
      } else if (
        fromAgent?.status === "completed" &&
        toAgent?.status === "completed"
      ) {
        kind = "done";
      }
      nextEdges.push({ id: `h_${fromKey}_${toKey}`, d, kind });
    };

    // 1. Orchestrator -> root subagents (those without subagent dependencies)
    const primaryOrch = orchestrators[0];
    if (primaryOrch) {
      for (const sub of subagents) {
        const hasSubDep = sub.dependsOn.some((dep) => dep !== sub.agentKey && subKeySet.has(dep));
        if (!hasSubDep) {
          makeHorizontalCurve(primaryOrch.agentKey, sub.agentKey, primaryOrch, sub);
        }
      }
      // If no subagents yet, connect Orchestrator -> Evaluator if present
      if (subagents.length === 0 && evaluators[0]) {
        makeHorizontalCurve(primaryOrch.agentKey, evaluators[0].agentKey, primaryOrch, evaluators[0]);
      }
    }

    // 2. Subagent dependsOn -> Subagent
    const agentByKey = new Map(detail.agents.map((a) => [a.agentKey, a]));
    for (const sub of subagents) {
      for (const dep of sub.dependsOn) {
        if (dep !== sub.agentKey && subKeySet.has(dep)) {
          makeHorizontalCurve(dep, sub.agentKey, agentByKey.get(dep), sub);
        }
      }
    }

    // 3. Terminal subagents -> Evaluator
    const primaryEval = evaluators[0];
    if (primaryEval && subagents.length > 0) {
      const dependedOn = new Set<string>();
      for (const sub of subagents) {
        for (const dep of sub.dependsOn) {
          if (dep !== sub.agentKey && subKeySet.has(dep)) {
            dependedOn.add(dep);
          }
        }
      }
      const terminals = subagents.filter((s) => !dependedOn.has(s.agentKey));
      const feedEval = terminals.length > 0 ? terminals : subagents;
      for (const sub of feedEval) {
        makeHorizontalCurve(sub.agentKey, primaryEval.agentKey, sub, primaryEval);
      }
    }

    // 4. Feedback Rework Loop: Evaluator -> target subagent along bottom lane
    if (primaryEval) {
      const evalBox = boxes.get(primaryEval.agentKey);
      const reworkedTargets = new Set<string>();
      for (const m of detail.messages) {
        if (m.kind === "rework" && subKeySet.has(m.toAgent)) {
          reworkedTargets.add(m.toAgent);
        }
      }
      for (const sub of subagents) {
        if (sub.attempt > 1 || sub.status === "reworking") {
          reworkedTargets.add(sub.agentKey);
        }
      }

      if (evalBox && maxNodeBottom > 0) {
        let idx = 0;
        for (const targetKey of reworkedTargets) {
          const targetBox = boxes.get(targetKey);
          const targetAgent = agentByKey.get(targetKey);
          if (!targetBox || !targetAgent) continue;
          const x1 = evalBox.cx;
          const y1 = evalBox.bottom;
          const x2 = targetBox.cx;
          const y2 = targetBox.bottom;
          const laneY = maxNodeBottom + 34 + idx * 24;
          const d = `M ${x1} ${y1} C ${x1} ${laneY}, ${x2} ${laneY}, ${x2} ${y2}`;
          const curveMidY = 0.125 * (y1 + y2) + 0.75 * laneY;
          const labelY = curveMidY + 15;
          maxBottom = Math.max(maxBottom, labelY + 20, laneY + 16);
          const roundNum = Math.max(
            1,
            targetAgent.attempt > 1 ? targetAgent.attempt - 1 : detail.run.reworkRound,
          );
          nextEdges.push({
            id: `rework_${primaryEval.agentKey}_${targetKey}`,
            d,
            kind: "rework",
            label: `Làm lại (Vòng ${roundNum})`,
            labelX: (x1 + x2) / 2,
            labelY,
          });
          idx += 1;
        }
      }
    }

    setSvgSize((prev) =>
      prev.w === maxRight && prev.h === maxBottom ? prev : { w: maxRight, h: maxBottom },
    );

    setEdges((prev) => {
      if (
        prev.length === nextEdges.length &&
        prev.every(
          (e, i) =>
            e.id === nextEdges[i].id &&
            e.d === nextEdges[i].d &&
            e.kind === nextEdges[i].kind &&
            e.label === nextEdges[i].label &&
            e.labelX === nextEdges[i].labelX &&
            e.labelY === nextEdges[i].labelY,
        )
      ) {
        return prev;
      }
      return nextEdges;
    });
  }, [detail, orchestrators, subagents, evaluators]);

  useLayoutEffect(() => {
    recomputeEdges();
    const container = canvasInnerRef.current;
    const outerCanvas = canvasRef.current;
    if (!container) return;
    let rafId: number | null = null;
    const scheduleRecompute = () => {
      if (rafId !== null) return;
      rafId = requestAnimationFrame(() => {
        rafId = null;
        recomputeEdges();
      });
    };
    const ro = new ResizeObserver(scheduleRecompute);
    ro.observe(container);
    if (outerCanvas) ro.observe(outerCanvas);
    for (const el of Object.values(nodeRefs.current)) {
      if (el) ro.observe(el);
    }
    window.addEventListener("resize", scheduleRecompute);
    const snapTimer = setTimeout(scheduleRecompute, 240);
    return () => {
      clearTimeout(snapTimer);
      if (rafId !== null) {
        cancelAnimationFrame(rafId);
      }
      ro.disconnect();
      window.removeEventListener("resize", scheduleRecompute);
    };
  }, [recomputeEdges, sidebarCollapsed]);

  const handlePickInputFile = async () => {
    try {
      const picked = await open({
        multiple: false,
        filters: [
          {
            name: "Tài liệu / Dữ liệu",
            extensions: ["pdf", "txt", "csv", "md", "docx", "xlsx", "dxf", "json"],
          },
        ],
      });
      if (typeof picked === "string") {
        setInputPath(picked);
      }
    } catch (e) {
      setError(String(e));
    }
  };

  const toggleSkillHint = (skillName: string) => {
    setSelectedSkillHints((prev) =>
      prev.includes(skillName) ? prev.filter((s) => s !== skillName) : [...prev, skillName],
    );
  };

  const handleStartSwarm = async () => {
    const trimmed = promptInput.trim();
    if (!trimmed) {
      setError("Vui lòng nhập yêu cầu (prompt) trước khi chạy Swarm.");
      return;
    }
    setLaunching(true);
    setError(null);
    try {
      const payload: StartSwarmInput = {
        prompt: trimmed,
        inputPath: inputPath.trim() ? inputPath.trim() : undefined,
        maxReworkRounds: Math.max(0, Math.min(10, Number(maxReworkRounds) || 0)),
        skillHints: selectedSkillHints.length > 0 ? selectedSkillHints : undefined,
        autoApplySkillImprovements: autoApplySkills,
      };
      const created = await api.startSwarm(payload);
      setLauncherOpen(false);
      setPromptInput("");
      setInputPath("");
      setSelectedSkillHints([]);
      await loadRuns();
      setSelectedSwarmId(created.id);
      await loadDetail(created.id);
    } catch (e) {
      setError(String(e));
    } finally {
      setLaunching(false);
    }
  };

  const handleRerunSwarm = useCallback(
    async (run: SwarmRun) => {
      if (isSwarmActive(run.status)) return;
      setRerunningId(run.id);
      setError(null);
      setBusyMsg("Đang nạp Skill mới nhất và chạy lại Swarm...");
      try {
        await loadSkills();
        const created = await api.rerunSwarm({
          swarmId: run.id,
          maxReworkRounds: Math.min(10, Math.max(run.maxReworkRounds || 10, 10)),
        });
        await loadRuns();
        setSelectedSwarmId(created.id);
        await loadDetail(created.id);
        if (mountedRef.current) {
          setBusyMsg("Đã khởi chạy lại Swarm với Skill mới nhất.");
          if (busyTimerRef.current) clearTimeout(busyTimerRef.current);
          busyTimerRef.current = setTimeout(() => {
            if (mountedRef.current) setBusyMsg(null);
          }, 2600);
        }
      } catch (e) {
        if (mountedRef.current) {
          setError(String(e));
          setBusyMsg(null);
        }
      } finally {
        if (mountedRef.current) setRerunningId(null);
      }
    },
    [loadSkills, loadRuns, loadDetail],
  );

  const handleCancelSwarm = async () => {
    if (!detail?.run) return;
    setError(null);
    setBusyMsg("Đang gửi lệnh hủy Swarm...");
    try {
      await api.cancelSwarm(detail.run.id);
      await loadRuns();
      await loadDetail(detail.run.id);
    } catch (e) {
      setError(String(e));
    } finally {
      setBusyMsg(null);
    }
  };

  const handleOpenArtifact = async (fp: string) => {
    setError(null);
    try {
      await openArtifactExternal(fp);
    } catch (e) {
      setError(String(e));
    }
  };

  const handleApplyProposal = async (proposalId: string) => {
    if (!detail?.run) return;
    setProposalBusyId(proposalId);
    setError(null);
    try {
      await api.applySkillProposal(proposalId);
      await Promise.all([loadDetail(detail.run.id), loadSkills()]);
      setBusyMsg("Đã áp dụng đề xuất vào Skill (.md).");
      if (busyTimerRef.current) clearTimeout(busyTimerRef.current);
      busyTimerRef.current = setTimeout(() => {
        if (mountedRef.current) setBusyMsg(null);
      }, 2600);
    } catch (e) {
      setError(String(e));
    } finally {
      setProposalBusyId(null);
    }
  };

  const handleDismissProposal = async (proposalId: string) => {
    if (!detail?.run) return;
    setProposalBusyId(proposalId);
    setError(null);
    try {
      await api.dismissSkillProposal(proposalId);
      await loadDetail(detail.run.id);
    } catch (e) {
      setError(String(e));
    } finally {
      setProposalBusyId(null);
    }
  };

  const selectedAgent = useMemo(() => {
    if (!detail || !selectedAgentKey) return null;
    return detail.agents.find((a) => a.agentKey === selectedAgentKey) ?? null;
  }, [detail, selectedAgentKey]);

  const allArtifacts = useMemo(() => {
    if (jobArtifacts.length > 0) {
      return jobArtifacts;
    }
    if (!detail) return [];
    const entries: Array<{ filePath: string; id: string; producer: string | null }> = [];
    for (const a of detail.agents) {
      for (const fp of a.artifacts) {
        entries.push({
          filePath: fp,
          id: `${a.id}_${fp}`,
          producer: a.name || a.agentKey,
        });
      }
    }
    return fallbackArtifactsFromPaths(entries, detail.run.jobId, detail.run.updatedAt);
  }, [detail, jobArtifacts]);

  const evalHistoryMessages = useMemo(() => {
    if (!detail) return [];
    return detail.messages.filter(
      (m) => m.kind === "evaluation" || m.kind === "rework" || m.kind === "review",
    );
  }, [detail]);

  const pendingProposalsCount = useMemo(() => {
    return (detail?.proposals ?? []).filter((p) => p.status === "pending").length;
  }, [detail?.proposals]);

  const reworkTargetCount = useMemo(() => {
    if (!detail) return 0;
    const subKeySet = new Set(subagents.map((s) => s.agentKey));
    const targets = new Set<string>();
    for (const m of detail.messages) {
      if (m.kind === "rework" && subKeySet.has(m.toAgent)) {
        targets.add(m.toAgent);
      }
    }
    for (const sub of subagents) {
      if (sub.attempt > 1 || sub.status === "reworking") {
        targets.add(sub.agentKey);
      }
    }
    return targets.size;
  }, [detail, subagents]);

  const currentRun = detail?.run ?? runs.find((r) => r.id === selectedSwarmId) ?? null;
  const activePhaseIdx = currentRun ? phaseIndexForStatus(currentRun.status) : -1;
  const agentsTokenSum = useMemo(
    () => (detail?.agents ?? []).reduce((sum, a) => sum + a.tokenIn + a.tokenOut, 0),
    [detail?.agents],
  );
  const taskTotalTokens = currentRun
    ? Math.max(currentRun.tokenIn + currentRun.tokenOut, agentsTokenSum)
    : 0;

  const renderNodeCard = (agent: SwarmAgentNode, extraBadge?: string) => {
    const rMeta = roleMeta(agent.role);
    const sMeta = agentStatusMeta(agent.status);
    const active = isAgentActive(agent.status);
    const isSelected = selectedAgentKey === agent.agentKey;
    const summaryText = stripMarkdown(
      agent.outputSummary || agent.objective || "Đang chờ phân công...",
    );
    const agentTotal = agent.tokenIn + agent.tokenOut;
    const sharePct = taskTotalTokens > 0 ? Math.min(100, (agentTotal / taskTotalTokens) * 100) : 0;

    return (
      <div
        key={agent.id}
        ref={(el) => {
          nodeRefs.current[agent.agentKey] = el;
        }}
        className={`swarm-node-card ${isSelected ? "selected" : ""} ${active ? "is-active" : ""}`}
        style={{ borderTop: `4px solid ${rMeta.accent}` }}
        onClick={() => {
          setSelectedAgentKey(agent.agentKey);
          setActiveTab("results");
        }}
      >
        <div
          style={{
            display: "flex",
            justifyContent: "space-between",
            alignItems: "center",
            gap: 6,
            marginBottom: 4,
          }}
        >
          <span
            style={{
              fontSize: 10,
              fontWeight: 700,
              textTransform: "uppercase",
              color: rMeta.accent,
              letterSpacing: "0.03em",
            }}
          >
            {rMeta.icon} {rMeta.label}
          </span>
          <span
            style={{
              display: "inline-flex",
              alignItems: "center",
              gap: 5,
              fontSize: 11,
              fontWeight: 600,
              padding: "1px 7px",
              borderRadius: 999,
              background: sMeta.bg,
              color: sMeta.color,
              border: `1px solid ${sMeta.border}`,
            }}
          >
            {active && <span className="swarm-pulse-dot" />}
            {sMeta.label}
          </span>
        </div>

        <div
          style={{
            display: "flex",
            justifyContent: "space-between",
            alignItems: "center",
            gap: 6,
            marginBottom: 4,
          }}
        >
          <strong style={{ fontSize: 13, wordBreak: "break-word" }}>{agent.agentKey}</strong>
          {agent.attempt > 1 && (
            <span
              className="badge warn"
              style={{ fontSize: 10, padding: "1px 6px", flexShrink: 0 }}
            >
              Lần #{agent.attempt}
            </span>
          )}
        </div>

        {agent.name && agent.name !== agent.agentKey && (
          <div style={{ fontSize: 11, color: "var(--muted)", marginBottom: 5 }}>
            {agent.name}
          </div>
        )}

        <div
          style={{
            fontSize: 12,
            color: "#334155",
            display: "-webkit-box",
            WebkitLineClamp: 2,
            WebkitBoxOrient: "vertical",
            overflow: "hidden",
            marginBottom: 6,
          }}
          title={summaryText}
        >
          {summaryText}
        </div>

        <div style={{ display: "flex", flexWrap: "wrap", gap: 4 }}>
          {agent.model && agent.model.trim() && (
            <span
              className="badge"
              style={{
                background: "#ecfeff",
                color: "#0e7490",
                border: "1px solid #a5f3fc",
                fontSize: 10,
                padding: "1px 6px",
              }}
              title={`Model thực thi: ${agent.model}`}
            >
              🤖 {agent.model}
            </span>
          )}
          {agent.assignedSkills.map((sk) => (
            <span
              key={sk}
              className="badge"
              style={{
                background: "#ede9fe",
                color: "#5b21b6",
                fontSize: 10,
                padding: "1px 6px",
              }}
            >
              ✦ {sk}
            </span>
          ))}
          {agent.servers.map((sv) => (
            <span
              key={sv}
              className="badge"
              style={{
                background: "#e0f2fe",
                color: "#0369a1",
                fontSize: 10,
                padding: "1px 6px",
              }}
            >
              🔌 {sv}
            </span>
          ))}
          {agent.artifacts.length > 0 && (
            <button
              type="button"
              className="badge ok"
              style={{
                fontSize: 10,
                padding: "1px 6px",
                cursor: "pointer",
              }}
              title="Bấm để xem nhanh artifact của agent này"
              onClick={(e) => {
                e.stopPropagation();
                setSelectedAgentKey(agent.agentKey);
                setActiveTab("results");
                setPreviewArtifactPath(agent.artifacts[0]);
              }}
            >
              📎 {agent.artifacts.length} artifacts
            </button>
          )}
          {extraBadge && (
            <span
              className="badge"
              style={{
                background: "#f3e8ff",
                color: "#6d28d9",
                fontSize: 10,
                padding: "1px 6px",
              }}
            >
              {extraBadge}
            </span>
          )}
        </div>

        {agent.error && (
          <div
            style={{
              marginTop: 6,
              fontSize: 11,
              color: "#b91c1c",
              background: "#fef2f2",
              borderRadius: 6,
              padding: "3px 6px",
              overflow: "hidden",
              textOverflow: "ellipsis",
              whiteSpace: "nowrap",
            }}
            title={agent.error}
          >
            ⚠ {agent.error}
          </div>
        )}

        <div
          className="swarm-node-token-footer"
          title={`Tổng: ${agentTotal.toLocaleString()} tokens (${agent.tokenIn.toLocaleString()} in / ${agent.tokenOut.toLocaleString()} out) — ${sharePct.toFixed(1)}% tổng task`}
        >
          <div className="swarm-node-token-row">
            <span>
              🪙 <strong style={{ color: "var(--text)" }}>{formatTokens(agentTotal)}</strong>
            </span>
            <span>
              {formatTokens(agent.tokenIn)} in / {formatTokens(agent.tokenOut)} out •{" "}
              <strong>{sharePct.toFixed(0)}%</strong>
            </span>
          </div>
          <div className="token-bar-track thin">
            <div
              className="token-bar-fill"
              style={{ width: `${sharePct}%`, background: rMeta.accent }}
            />
          </div>
        </div>
      </div>
    );
  };

  return (
    <div>
      {error && (
        <div
          className="alert-box"
          style={{
            marginBottom: 10,
            display: "flex",
            justifyContent: "space-between",
            alignItems: "center",
            gap: 8,
          }}
        >
          <span>{error}</span>
          <button onClick={() => setError(null)} style={{ padding: "2px 8px", fontSize: 12 }}>
            Đóng
          </button>
        </div>
      )}
      {busyMsg && (
        <div className="warn-box" style={{ marginBottom: 10 }}>
          {busyMsg}
        </div>
      )}

      <div className={`swarm-shell swarm-horizontal ${sidebarCollapsed ? "sidebar-collapsed" : ""}`}>
        {/* 1. LEFT PANEL: Swarm Runs History & Launcher (Collapsible) */}
        <aside className="card swarm-sidebar">
          {sidebarCollapsed ? (
            <div className="swarm-sidebar-collapsed-rail">
              <button
                type="button"
                className="swarm-sidebar-toggle-btn"
                title="Mở rộng lịch sử Swarm"
                aria-label="Mở rộng lịch sử Swarm"
                onClick={() => setSidebarCollapsed(false)}
              >
                ▶
              </button>
              <button
                type="button"
                className="primary swarm-sidebar-toggle-btn"
                title="Chạy Swarm mới"
                aria-label="Chạy Swarm mới"
                onClick={() => {
                  setError(null);
                  setLauncherOpen(true);
                }}
              >
                +
              </button>
              <button
                type="button"
                className="swarm-sidebar-toggle-btn"
                title="Làm mới danh sách"
                aria-label="Làm mới danh sách"
                onClick={() => {
                  loadRuns();
                  if (selectedSwarmId) loadDetail(selectedSwarmId);
                }}
              >
                ↻
              </button>
              <span className="swarm-sidebar-count-pill" title={`${runs.length} phiên Swarm`}>
                {runs.length}
              </span>
            </div>
          ) : (
            <>
              <div className="swarm-sidebar-toolbar">
                <button
                  className="primary"
                  style={{ flex: 1, minWidth: 0, whiteSpace: "nowrap" }}
                  onClick={() => {
                    setError(null);
                    setLauncherOpen(true);
                  }}
                >
                  + Chạy Swarm mới
                </button>
                <button
                  type="button"
                  className="swarm-sidebar-toggle-btn"
                  title="Làm mới danh sách"
                  aria-label="Làm mới danh sách"
                  onClick={() => {
                    loadRuns();
                    if (selectedSwarmId) loadDetail(selectedSwarmId);
                  }}
                >
                  ↻
                </button>
                <button
                  type="button"
                  className="swarm-sidebar-toggle-btn"
                  title="Thu gọn lịch sử Swarm để mở rộng sơ đồ"
                  aria-label="Thu gọn lịch sử Swarm"
                  onClick={() => setSidebarCollapsed(true)}
                >
                  ◀
                </button>
              </div>

              <div className="section-title" style={{ marginTop: 4, marginBottom: 0 }}>
                Lịch sử Swarm ({runs.length})
              </div>

              <div className="swarm-run-list">
                {runs.length === 0 ? (
                  <div
                    style={{
                      fontSize: 12,
                      color: "var(--muted)",
                      padding: "18px 8px",
                      textAlign: "center",
                    }}
                  >
                    Chưa có phiên Swarm nào. Nhấn <strong>+ Chạy Swarm mới</strong> để điều phối đội
                    ngũ Agent song song.
                  </div>
                ) : (
                  runs.map((run) => {
                    const st = swarmStatusMeta(run.status);
                    const active = isSwarmActive(run.status);
                    const selected = run.id === selectedSwarmId;
                    const rerunning = rerunningId === run.id;
                    return (
                      <div
                        key={run.id}
                        className={`swarm-run-card ${selected ? "active" : ""}`}
                        onClick={() => setSelectedSwarmId(run.id)}
                      >
                        <div className="swarm-run-card-head">
                          <div className="swarm-run-card-title">
                            {stripMarkdown(run.goal || run.userPrompt)}
                          </div>
                          {!active && (
                            <button
                              type="button"
                              className="swarm-rerun-icon-btn"
                              disabled={rerunningId !== null}
                              title="Chạy lại Swarm với Skill mới nhất"
                              aria-label="Chạy lại Swarm với Skill mới nhất"
                              onClick={(e) => {
                                e.stopPropagation();
                                handleRerunSwarm(run);
                              }}
                            >
                              {rerunning ? "…" : "↻"}
                            </button>
                          )}
                        </div>

                        <div
                          style={{
                            display: "flex",
                            flexWrap: "wrap",
                            gap: 5,
                            alignItems: "center",
                            marginBottom: run.selectedSkills.length > 0 ? 6 : 0,
                          }}
                        >
                          <span
                            style={{
                              display: "inline-flex",
                              alignItems: "center",
                              gap: 5,
                              fontSize: 11,
                              fontWeight: 600,
                              padding: "1px 7px",
                              borderRadius: 999,
                              background: st.bg,
                              color: st.color,
                              border: `1px solid ${st.border}`,
                            }}
                          >
                            {active && <span className="swarm-pulse-dot" />}
                            {st.label}
                          </span>

                          <span className="badge" style={{ fontSize: 10 }}>
                            Sửa: {run.reworkRound}/{run.maxReworkRounds}
                          </span>

                          <span
                            className="token-pill"
                            style={{ fontSize: 10, padding: "1px 6px" }}
                            title={`Tổng: ${(run.tokenIn + run.tokenOut).toLocaleString()} tokens (${run.tokenIn.toLocaleString()} in / ${run.tokenOut.toLocaleString()} out)`}
                          >
                            🪙 {formatTokens(run.tokenIn + run.tokenOut)}
                          </span>

                          {run.evaluationScore !== null && (
                            <span
                              className="badge"
                              style={{
                                fontSize: 10,
                                background: "#f8fafc",
                                border: `1px solid ${scoreColor(run.evaluationScore)}`,
                                color: scoreColor(run.evaluationScore),
                              }}
                            >
                              ★ {run.evaluationScore}/100
                            </span>
                          )}
                        </div>

                        {run.selectedSkills.length > 0 && (
                          <div style={{ display: "flex", flexWrap: "wrap", gap: 4 }}>
                            {run.selectedSkills.slice(0, 3).map((sk) => (
                              <span
                                key={sk}
                                className="badge"
                                style={{
                                  fontSize: 10,
                                  background: "#ede9fe",
                                  color: "#5b21b6",
                                }}
                              >
                                ✦ {sk}
                              </span>
                            ))}
                            {run.selectedSkills.length > 3 && (
                              <span className="badge" style={{ fontSize: 10 }}>
                                +{run.selectedSkills.length - 3}
                              </span>
                            )}
                          </div>
                        )}
                      </div>
                    );
                  })
                )}
              </div>
            </>
          )}
        </aside>

        {/* RIGHT WORKSPACE: Phase Stepper + Visual Topology + 4-Tab Inspector */}
        <div className="swarm-main">
          {!currentRun ? (
            <div
              className="card"
              style={{
                flex: 1,
                display: "flex",
                flexDirection: "column",
                alignItems: "center",
                justifyContent: "center",
                gap: 12,
                color: "var(--muted)",
              }}
            >
              <div style={{ fontSize: 28 }}>🕸️</div>
              <div style={{ fontWeight: 600, color: "var(--text)" }}>
                Chọn một Swarm từ danh sách hoặc khởi chạy Swarm mới
              </div>
              <button className="primary" onClick={() => setLauncherOpen(true)}>
                + Chạy Swarm mới
              </button>
            </div>
          ) : (
            <>
              {/* 3. TOP PHASE STEPPER & SUMMARY BAR */}
              <div className="card" style={{ padding: "8px 12px" }}>
                <div
                  style={{
                    display: "flex",
                    justifyContent: "space-between",
                    alignItems: "center",
                    gap: 10,
                    flexWrap: "wrap",
                    marginBottom: 8,
                  }}
                >
                  <div style={{ minWidth: 200, flex: 1 }}>
                    <div style={{ fontWeight: 700, fontSize: 14 }}>
                      {currentRun.goal || currentRun.userPrompt}
                    </div>
                    <div
                      style={{
                        display: "flex",
                        flexWrap: "wrap",
                        gap: 8,
                        alignItems: "center",
                        marginTop: 4,
                        fontSize: 12,
                        color: "var(--muted)",
                      }}
                    >
                      <span>
                        Vòng làm lại:{" "}
                        <strong>
                          {currentRun.reworkRound} / {currentRun.maxReworkRounds}
                        </strong>
                      </span>
                      <span>•</span>
                      <span
                        className="token-pill prominent"
                        title={`Tổng: ${taskTotalTokens.toLocaleString()} tokens (Input: ${currentRun.tokenIn.toLocaleString()} / Output: ${currentRun.tokenOut.toLocaleString()})`}
                      >
                        <span>🪙 Tổng Token:</span>
                        <strong>{formatTokens(taskTotalTokens)}</strong>
                        <span className="token-pill-sub">
                          ({currentRun.tokenIn.toLocaleString()} in /{" "}
                          {currentRun.tokenOut.toLocaleString()} out)
                        </span>
                      </span>
                      {currentRun.evaluationScore !== null && (
                        <>
                          <span>•</span>
                          <span style={{ color: scoreColor(currentRun.evaluationScore) }}>
                            Điểm đánh giá: <strong>{currentRun.evaluationScore}/100</strong>
                          </span>
                        </>
                      )}
                    </div>
                  </div>

                  <div style={{ display: "flex", gap: 6, alignItems: "center", flexWrap: "wrap" }}>
                    {currentRun.selectedSkills.map((sk) => (
                      <span
                        key={sk}
                        className="badge"
                        style={{ background: "#ede9fe", color: "#5b21b6" }}
                      >
                        ✦ {sk}
                      </span>
                    ))}
                    {!isSwarmActive(currentRun.status) && (
                      <button
                        type="button"
                        className="swarm-rerun-btn"
                        disabled={rerunningId !== null}
                        title="Nạp lại Skill (.md) mới nhất từ ổ đĩa và chạy lại Swarm này (tối đa 10 vòng sửa)"
                        onClick={() => handleRerunSwarm(currentRun)}
                      >
                        {rerunningId === currentRun.id
                          ? "Đang khởi chạy lại..."
                          : "↻ Chạy lại Swarm (Skill mới nhất)"}
                      </button>
                    )}
                    {isSwarmActive(currentRun.status) && (
                      <button className="danger" onClick={handleCancelSwarm}>
                        Hủy Swarm
                      </button>
                    )}
                  </div>
                </div>

                {/* 7-Phase Stepper */}
                <div
                  style={{
                    display: "flex",
                    alignItems: "center",
                    gap: 4,
                    overflowX: "auto",
                    paddingBottom: 2,
                  }}
                >
                  {WORKFLOW_PHASES.map((ph, idx) => {
                    const isDone =
                      currentRun.status === "completed" ||
                      (activePhaseIdx >= 0 && idx < activePhaseIdx);
                    const isCurrent =
                      activePhaseIdx === idx && currentRun.status !== "completed";
                    const isReworkingPhase =
                      currentRun.status === "reworking" && ph.key === "evaluating";

                    let bg = "#f1f5f9";
                    let color = "#64748b";
                    let border = "#e2e8f0";
                    if (isDone) {
                      bg = "#dcfce7";
                      color = "#166534";
                      border = "#86efac";
                    } else if (isReworkingPhase) {
                      bg = "#fffbeb";
                      color = "#b45309";
                      border = "#fcd34d";
                    } else if (isCurrent) {
                      bg = "#dbeafe";
                      color = "#1d4ed8";
                      border = "#93c5fd";
                    }

                    return (
                      <div
                        key={ph.key}
                        style={{
                          display: "flex",
                          alignItems: "center",
                          gap: 4,
                          flexShrink: 0,
                        }}
                        title={ph.shortDesc}
                      >
                        <div
                          style={{
                            display: "inline-flex",
                            alignItems: "center",
                            gap: 5,
                            padding: "4px 9px",
                            borderRadius: 999,
                            fontSize: 11,
                            fontWeight: isCurrent || isReworkingPhase ? 700 : 600,
                            background: bg,
                            color,
                            border: `1px solid ${border}`,
                          }}
                        >
                          {isDone ? (
                            <span>✓</span>
                          ) : isCurrent || isReworkingPhase ? (
                            <span className="swarm-pulse-dot" />
                          ) : (
                            <span>{idx + 1}.</span>
                          )}
                          <span>
                            {isReworkingPhase ? "Đánh giá • Làm lại" : ph.label}
                          </span>
                        </div>
                        {idx < WORKFLOW_PHASES.length - 1 && (
                          <span style={{ color: "#94a3b8", fontSize: 12 }}>→</span>
                        )}
                      </div>
                    );
                  })}

                  {(currentRun.status === "failed" || currentRun.status === "cancelled") && (
                    <span
                      className={`badge ${currentRun.status === "failed" ? "danger" : ""}`}
                      style={{ marginLeft: 8 }}
                    >
                      {currentRun.status === "failed" ? "✕ Thất bại" : "■ Đã hủy"}
                    </span>
                  )}
                </div>
              </div>

              {/* 4. INTERACTIVE HORIZONTAL VISUAL TOPOLOGY DIAGRAM */}
              <div ref={canvasRef} className="swarm-canvas">
                <div
                  ref={canvasInnerRef}
                  className="swarm-canvas-inner"
                  style={{
                    paddingBottom:
                      reworkTargetCount > 0 ? 64 + reworkTargetCount * 28 : 48,
                  }}
                >
                  {/* SVG Animated Connections */}
                  <svg className="swarm-svg-layer" width={svgSize.w} height={svgSize.h}>
                    <defs>
                      <marker
                        id="swarm-arrow-flow"
                        viewBox="0 0 10 10"
                        refX="9"
                        refY="5"
                        markerWidth="6"
                        markerHeight="6"
                        orient="auto-start-reverse"
                      >
                        <path d="M 0 1 L 10 5 L 0 9 z" fill="#94a3b8" />
                      </marker>
                      <marker
                        id="swarm-arrow-active"
                        viewBox="0 0 10 10"
                        refX="9"
                        refY="5"
                        markerWidth="6"
                        markerHeight="6"
                        orient="auto-start-reverse"
                      >
                        <path d="M 0 1 L 10 5 L 0 9 z" fill="#2563eb" />
                      </marker>
                      <marker
                        id="swarm-arrow-done"
                        viewBox="0 0 10 10"
                        refX="9"
                        refY="5"
                        markerWidth="6"
                        markerHeight="6"
                        orient="auto-start-reverse"
                      >
                        <path d="M 0 1 L 10 5 L 0 9 z" fill="#16a34a" />
                      </marker>
                      <marker
                        id="swarm-arrow-rework"
                        viewBox="0 0 10 10"
                        refX="9"
                        refY="5"
                        markerWidth="6"
                        markerHeight="6"
                        orient="auto-start-reverse"
                      >
                        <path d="M 0 1 L 10 5 L 0 9 z" fill="#d97706" />
                      </marker>
                    </defs>

                    {edges.map((ed) => {
                      let stroke = "#94a3b8";
                      let strokeWidth = 2;
                      let dashArray: string | undefined;
                      let marker = "url(#swarm-arrow-flow)";
                      let animated = false;

                      if (ed.kind === "active") {
                        stroke = "#2563eb";
                        strokeWidth = 2.5;
                        dashArray = "7 5";
                        marker = "url(#swarm-arrow-active)";
                        animated = true;
                      } else if (ed.kind === "done") {
                        stroke = "#16a34a";
                        strokeWidth = 2.2;
                        marker = "url(#swarm-arrow-done)";
                      } else if (ed.kind === "rework") {
                        stroke = "#d97706";
                        strokeWidth = 2.4;
                        dashArray = "6 4";
                        marker = "url(#swarm-arrow-rework)";
                        animated = true;
                      }

                      const pillWidth = ed.label ? Math.max(88, ed.label.length * 6.5 + 18) : 0;

                      return (
                        <g key={ed.id}>
                          <path
                            d={ed.d}
                            fill="none"
                            stroke={stroke}
                            strokeWidth={strokeWidth}
                            strokeDasharray={dashArray}
                            className={animated ? "swarm-edge-animated" : undefined}
                            markerEnd={marker}
                          />
                          {ed.label && ed.labelX !== undefined && ed.labelY !== undefined && (
                            <g
                              className="swarm-edge-label-pill"
                              transform={`translate(${ed.labelX}, ${ed.labelY})`}
                            >
                              <rect
                                x={-pillWidth / 2}
                                y={-10}
                                width={pillWidth}
                                height={20}
                                rx={10}
                                fill="#fffbeb"
                                stroke="#fcd34d"
                                strokeWidth={1}
                              />
                              <text
                                x={0}
                                y={3.5}
                                textAnchor="middle"
                                fontSize={10}
                                fontWeight={700}
                                fill="#b45309"
                              >
                                {ed.label}
                              </text>
                            </g>
                          )}
                        </g>
                      );
                    })}
                  </svg>

                  {/* Stage 1: Orchestrator Column */}
                  <div className="swarm-stage-col">
                    <span className="swarm-stage-header orchestrator">🧭 Orchestrator</span>
                    <div className="swarm-wave-col">
                      {orchestrators.length > 0 ? (
                        orchestrators.map((orch) => renderNodeCard(orch))
                      ) : (
                        <div className="card swarm-stage-placeholder">
                          🧭 Đang khởi tạo Orchestrator...
                        </div>
                      )}
                    </div>
                  </div>

                  {/* Stage 2..N: Parallel Subagent Wave Columns */}
                  {waves.length > 0 ? (
                    waves.map((waveAgents, waveIdx) => (
                      <div key={waveIdx} className="swarm-stage-col">
                        <span className="swarm-stage-header wave">
                          Wave {waveIdx + 1} •{" "}
                          {waveAgents.length > 1
                            ? `${waveAgents.length} Worker song song`
                            : "1 Worker"}
                        </span>
                        <div className="swarm-wave-col">
                          {waveAgents.map((sub) => renderNodeCard(sub))}
                        </div>
                      </div>
                    ))
                  ) : (
                    <div className="swarm-stage-col">
                      <span className="swarm-stage-header wave">Wave 1 • Workers</span>
                      <div className="card swarm-stage-placeholder">
                        ⚙️ Chưa có Worker Subagent — Orchestrator đang phân tích & lập kế hoạch...
                      </div>
                    </div>
                  )}

                  {/* Final Stage: Evaluator Column */}
                  {evaluators.length > 0 && (
                    <div className="swarm-stage-col">
                      <span className="swarm-stage-header evaluator">⚖️ Evaluator</span>
                      <div className="swarm-wave-col">
                        {evaluators.map((ev) =>
                          renderNodeCard(
                            ev,
                            currentRun.evaluationScore !== null
                              ? `★ ${currentRun.evaluationScore}/100`
                              : undefined,
                          ),
                        )}
                      </div>
                    </div>
                  )}
                </div>
              </div>

              {/* 5. BOTTOM 5-TAB INSPECTOR PANEL */}
              <div className="card swarm-inspector">
                <div className="swarm-tab-bar">
                  <button
                    className={`swarm-tab-btn ${activeTab === "messages" ? "active" : ""}`}
                    onClick={() => setActiveTab("messages")}
                  >
                    Bảng tin Swarm
                    <span className="badge">{detail?.messages.length ?? 0}</span>
                  </button>
                  <button
                    className={`swarm-tab-btn ${activeTab === "results" ? "active" : ""}`}
                    onClick={() => setActiveTab("results")}
                  >
                    Kết quả & Artifacts
                    <span className="badge">{allArtifacts.length}</span>
                  </button>
                  <button
                    className={`swarm-tab-btn ${activeTab === "evaluation" ? "active" : ""}`}
                    onClick={() => setActiveTab("evaluation")}
                  >
                    Đánh giá & Sửa lại
                    {currentRun.evaluationScore !== null && (
                      <span className="badge">{currentRun.evaluationScore}/100</span>
                    )}
                  </button>
                  <button
                    className={`swarm-tab-btn ${activeTab === "skills" ? "active" : ""}`}
                    onClick={() => setActiveTab("skills")}
                  >
                    Cải tiến Skill
                    {pendingProposalsCount > 0 ? (
                      <span className="badge warn">{pendingProposalsCount} mới</span>
                    ) : (
                      <span className="badge">{detail?.proposals.length ?? 0}</span>
                    )}
                  </button>
                  <button
                    className={`swarm-tab-btn ${activeTab === "tokens" ? "active" : ""}`}
                    onClick={() => setActiveTab("tokens")}
                  >
                    Token theo Agent
                    <span className="badge" title={`${taskTotalTokens.toLocaleString()} tokens`}>
                      {formatTokens(taskTotalTokens)}
                    </span>
                  </button>
                </div>

                <div className="swarm-tab-body">
                  {/* Tab 1: Bảng tin Swarm */}
                  {activeTab === "messages" && (
                    <div style={{ display: "flex", flexDirection: "column", gap: 8 }}>
                      {(detail?.messages ?? []).length === 0 ? (
                        <div style={{ color: "var(--muted)", fontSize: 13 }}>
                          Chưa có thông điệp nào trên bảng tin Swarm.
                        </div>
                      ) : (
                        detail!.messages.map((msg) => {
                          const kb = messageKindBadge(msg.kind);
                          return (
                            <div
                              key={msg.id}
                              style={{
                                border: "1px solid var(--border)",
                                borderRadius: 8,
                                padding: "8px 10px",
                                background: "var(--surface-alt)",
                              }}
                            >
                              <div
                                style={{
                                  display: "flex",
                                  justifyContent: "space-between",
                                  alignItems: "center",
                                  gap: 8,
                                  marginBottom: 4,
                                  flexWrap: "wrap",
                                }}
                              >
                                <div style={{ display: "flex", alignItems: "center", gap: 6 }}>
                                  <span
                                    className="badge"
                                    style={{
                                      background: kb.bg,
                                      color: kb.color,
                                      fontSize: 10,
                                    }}
                                  >
                                    {kb.label}
                                  </span>
                                  <code style={{ fontSize: 12, fontWeight: 700 }}>
                                    @{msg.fromAgent}
                                  </code>
                                  <span style={{ color: "var(--muted)", fontSize: 12 }}>→</span>
                                  <code style={{ fontSize: 12, fontWeight: 600 }}>
                                    @{msg.toAgent}
                                  </code>
                                </div>
                                <span style={{ fontSize: 11, color: "var(--muted)" }}>
                                  {formatTimeShort(msg.createdAt)}
                                </span>
                              </div>
                              <div
                                style={{
                                  fontSize: 13,
                                  whiteSpace: "pre-wrap",
                                  wordBreak: "break-word",
                                }}
                              >
                                {msg.content}
                              </div>
                            </div>
                          );
                        })
                      )}
                    </div>
                  )}

                  {/* Tab 2: Kết quả & Tệp */}
                  {activeTab === "results" && (
                    <div style={{ display: "flex", flexDirection: "column", gap: 12 }}>
                      {currentRun.finalOutput && (
                        <div
                          style={{
                            border: "1px solid #bbf7d0",
                            background: "#f0fdf4",
                            borderRadius: 8,
                            padding: "10px 12px",
                          }}
                        >
                          <div
                            style={{
                              fontWeight: 700,
                              fontSize: 12,
                              color: "#166534",
                              marginBottom: 4,
                            }}
                          >
                            KẾT QUẢ CUỐI CÙNG CỦA SWARM
                          </div>
                          <div style={{ fontSize: 13 }}>
                            <ChatMarkdown content={currentRun.finalOutput} />
                          </div>
                        </div>
                      )}

                      {selectedAgent ? (
                        <div
                          style={{
                            border: "1px solid #bfdbfe",
                            background: "#eff6ff",
                            borderRadius: 8,
                            padding: "10px 12px",
                          }}
                        >
                          <div
                            style={{
                              display: "flex",
                              justifyContent: "space-between",
                              alignItems: "center",
                              gap: 8,
                              marginBottom: 6,
                            }}
                          >
                            <strong>
                              Node đang chọn: {selectedAgent.agentKey} ({selectedAgent.name})
                            </strong>
                            <div style={{ display: "flex", gap: 6, alignItems: "center", flexWrap: "wrap" }}>
                              {selectedAgent.model && selectedAgent.model.trim() && (
                                <span
                                  className="badge"
                                  style={{
                                    background: "#ecfeff",
                                    color: "#0e7490",
                                    border: "1px solid #a5f3fc",
                                  }}
                                >
                                  🤖 {selectedAgent.model}
                                </span>
                              )}
                              <span className="badge">
                                {agentStatusMeta(selectedAgent.status).label} • Lần #
                                {selectedAgent.attempt}
                              </span>
                            </div>
                          </div>
                          <div style={{ fontSize: 12, marginBottom: 4 }}>
                            <strong>Mục tiêu:</strong> {selectedAgent.objective}
                          </div>
                          {selectedAgent.outputSummary && (
                            <div
                              style={{
                                fontSize: 12,
                                marginBottom: 4,
                                whiteSpace: "pre-wrap",
                              }}
                            >
                              <strong>Tóm tắt kết quả:</strong> {selectedAgent.outputSummary}
                            </div>
                          )}
                          {selectedAgent.error && (
                            <div className="alert-box" style={{ marginTop: 6, fontSize: 12 }}>
                              Lỗi: {selectedAgent.error}
                            </div>
                          )}
                          {selectedAgent.artifacts.length > 0 && (
                            <div
                              style={{
                                display: "flex",
                                flexWrap: "wrap",
                                gap: 6,
                                marginTop: 8,
                              }}
                            >
                              {selectedAgent.artifacts.map((fp) => (
                                <button
                                  key={fp}
                                  className="artifact-pill"
                                  onClick={() => setPreviewArtifactPath(fp)}
                                  style={{ fontSize: 12, padding: "4px 10px" }}
                                >
                                  📄 {fp.split(/[\\/]/).pop() ?? fp}
                                </button>
                              ))}
                            </div>
                          )}
                        </div>
                      ) : (
                        <div style={{ fontSize: 12, color: "var(--muted)" }}>
                          Mẹo: Bấm vào bất kỳ node nào trên sơ đồ phía trên để xem chi tiết mục tiêu
                          & đầu ra của Agent đó.
                        </div>
                      )}

                      <div>
                        <div className="section-title">
                          Artifacts kết quả ({allArtifacts.length})
                        </div>
                        {allArtifacts.length === 0 ? (
                          <div style={{ fontSize: 13, color: "var(--muted)" }}>
                            Chưa có artifact đầu ra nào.
                          </div>
                        ) : (
                          <div style={{ display: "flex", flexDirection: "column", gap: 8 }}>
                            {allArtifacts.map((art) => (
                              <div key={art.filePath} className="artifact-card">
                                <div style={{ minWidth: 0, flex: 1 }}>
                                  <div
                                    style={{
                                      display: "flex",
                                      alignItems: "center",
                                      gap: 6,
                                      flexWrap: "wrap",
                                    }}
                                  >
                                    <span className={`artifact-ext-badge ${badgeClassForKind(art.kind)}`}>
                                      {(art.extension || "FILE").toUpperCase()}
                                    </span>
                                    <strong style={{ fontSize: 13 }}>{art.name}</strong>
                                    <span className="badge primary">{art.appLabel}</span>
                                    {art.producer && (
                                      <span className="badge">@{art.producer}</span>
                                    )}
                                  </div>
                                  <div
                                    style={{
                                      fontSize: 11,
                                      color: "var(--muted)",
                                      marginTop: 2,
                                      wordBreak: "break-all",
                                    }}
                                  >
                                    {art.filePath}
                                  </div>
                                </div>
                                <div style={{ display: "flex", gap: 6, flexWrap: "wrap" }}>
                                  <button
                                    className="primary"
                                    style={{ padding: "4px 10px", fontSize: 12 }}
                                    onClick={() => setPreviewArtifactPath(art.filePath)}
                                  >
                                    Xem nhanh
                                  </button>
                                  <button
                                    style={{ padding: "4px 9px", fontSize: 12 }}
                                    onClick={() => handleOpenArtifact(art.filePath)}
                                  >
                                    Mở bằng {art.appLabel}
                                  </button>
                                  <button
                                    style={{ padding: "4px 9px", fontSize: 12 }}
                                    onClick={() =>
                                      api
                                        .revealArtifactInFolder(art.filePath)
                                        .catch((e) => setError(String(e)))
                                    }
                                  >
                                    Thư mục
                                  </button>
                                </div>
                              </div>
                            ))}
                          </div>
                        )}
                      </div>
                    </div>
                  )}

                  {/* Tab 3: Đánh giá & Sửa lại */}
                  {activeTab === "evaluation" && (
                    <div style={{ display: "flex", flexDirection: "column", gap: 12 }}>
                      <div
                        style={{
                          display: "flex",
                          gap: 14,
                          alignItems: "center",
                          flexWrap: "wrap",
                          padding: "10px 12px",
                          borderRadius: 8,
                          border: "1px solid var(--border)",
                          background: "var(--surface-alt)",
                        }}
                      >
                        <div
                          style={{
                            width: 68,
                            height: 68,
                            borderRadius: "50%",
                            border: `4px solid ${scoreColor(currentRun.evaluationScore)}`,
                            display: "flex",
                            flexDirection: "column",
                            alignItems: "center",
                            justifyContent: "center",
                            fontWeight: 700,
                            flexShrink: 0,
                          }}
                        >
                          <span
                            style={{
                              fontSize: 18,
                              color: scoreColor(currentRun.evaluationScore),
                            }}
                          >
                            {currentRun.evaluationScore ?? "—"}
                          </span>
                          <span style={{ fontSize: 10, color: "var(--muted)" }}>/100</span>
                        </div>
                        <div style={{ flex: 1, minWidth: 220 }}>
                          <div style={{ fontWeight: 700, fontSize: 13, marginBottom: 4 }}>
                            Nhận xét từ Evaluator Subagent (Vòng sửa: {currentRun.reworkRound}/
                            {currentRun.maxReworkRounds})
                          </div>
                          <div style={{ fontSize: 13 }}>
                            {currentRun.evaluationSummary ? (
                              <ChatMarkdown content={currentRun.evaluationSummary} />
                            ) : (
                              "Chưa có báo cáo đánh giá cuối cùng."
                            )}
                          </div>
                        </div>
                      </div>

                      <div>
                        <div className="section-title">
                          Lịch sử Rà soát, Đánh giá & Sửa lại ({evalHistoryMessages.length})
                        </div>
                        {evalHistoryMessages.length === 0 ? (
                          <div style={{ fontSize: 13, color: "var(--muted)" }}>
                            Chưa có sự kiện đánh giá hoặc yêu cầu làm lại nào.
                          </div>
                        ) : (
                          <div style={{ display: "flex", flexDirection: "column", gap: 6 }}>
                            {evalHistoryMessages.map((msg) => {
                              const kb = messageKindBadge(msg.kind);
                              return (
                                <div
                                  key={msg.id}
                                  style={{
                                    border: "1px solid var(--border)",
                                    borderRadius: 8,
                                    padding: "8px 10px",
                                    background:
                                      msg.kind === "rework" ? "#fffbeb" : "var(--surface)",
                                  }}
                                >
                                  <div
                                    style={{
                                      display: "flex",
                                      justifyContent: "space-between",
                                      marginBottom: 4,
                                    }}
                                  >
                                    <span style={{ fontSize: 12, fontWeight: 600 }}>
                                      <span
                                        className="badge"
                                        style={{
                                          background: kb.bg,
                                          color: kb.color,
                                          marginRight: 6,
                                        }}
                                      >
                                        {kb.label}
                                      </span>
                                      @{msg.fromAgent} → @{msg.toAgent}
                                    </span>
                                    <span style={{ fontSize: 11, color: "var(--muted)" }}>
                                      {formatTimeShort(msg.createdAt)}
                                    </span>
                                  </div>
                                  <div style={{ fontSize: 13, whiteSpace: "pre-wrap" }}>
                                    {msg.content}
                                  </div>
                                </div>
                              );
                            })}
                          </div>
                        )}
                      </div>
                    </div>
                  )}

                  {/* Tab 4: Cải tiến Skill */}
                  {activeTab === "skills" && (
                    <div style={{ display: "flex", flexDirection: "column", gap: 10 }}>
                      <div
                        style={{
                          display: "flex",
                          justifyContent: "space-between",
                          alignItems: "center",
                          gap: 8,
                          flexWrap: "wrap",
                        }}
                      >
                        <div style={{ fontSize: 13, color: "var(--muted)" }}>
                          Đề xuất từ tiến trình nền <strong>Skill-Improver</strong> (chạy ngầm, gửi
                          thông báo trực tiếp vào Copilot Chat) giúp Skill (<code>SKILL.md</code>) tự
                          hoàn thiện sau mỗi lần chạy.
                        </div>
                        {onOpenSkillManager && (
                          <button onClick={onOpenSkillManager}>Mở Quản lý Skills</button>
                        )}
                      </div>

                      {(detail?.proposals ?? []).length === 0 ? (
                        <div style={{ fontSize: 13, color: "var(--muted)" }}>
                          Chưa có đề xuất cải tiến Skill nào cho phiên Swarm này.
                        </div>
                      ) : (
                        detail!.proposals.map((prop: SkillImprovementProposal) => {
                          const isExpanded = Boolean(expandedProposals[prop.id]);
                          const busy = proposalBusyId === prop.id;
                          return (
                            <div
                              key={prop.id}
                              style={{
                                border: "1px solid var(--border)",
                                borderRadius: 8,
                                padding: "10px 12px",
                                background:
                                  prop.status === "pending"
                                    ? "#faf5ff"
                                    : "var(--surface-alt)",
                              }}
                            >
                              <div
                                style={{
                                  display: "flex",
                                  justifyContent: "space-between",
                                  alignItems: "center",
                                  gap: 8,
                                  flexWrap: "wrap",
                                  marginBottom: 6,
                                }}
                              >
                                <div
                                  style={{
                                    display: "flex",
                                    alignItems: "center",
                                    gap: 6,
                                    flexWrap: "wrap",
                                  }}
                                >
                                  <span
                                    className="badge"
                                    style={{ background: "#ede9fe", color: "#5b21b6" }}
                                  >
                                    ✦ {prop.skillName}
                                  </span>
                                  <span className="badge primary">
                                    {prop.isNewSkill ? "Skill mới" : "Cập nhật Skill"}
                                  </span>
                                  <strong>{prop.title}</strong>
                                </div>
                                <span
                                  className={`badge ${
                                    prop.status === "applied"
                                      ? "ok"
                                      : prop.status === "pending"
                                        ? "warn"
                                        : ""
                                  }`}
                                >
                                  {prop.status === "applied"
                                    ? "Đã áp dụng"
                                    : prop.status === "dismissed"
                                      ? "Đã bỏ qua"
                                      : "Chờ duyệt"}
                                </span>
                              </div>

                              <div style={{ fontSize: 12, marginBottom: 4 }}>
                                <strong>Lý do:</strong> {prop.rationale}
                              </div>
                              <div
                                style={{
                                  fontSize: 12,
                                  color: "var(--muted)",
                                  marginBottom: 8,
                                }}
                              >
                                <strong>Thay đổi chính:</strong> {prop.diffSummary}
                              </div>

                              <div
                                style={{
                                  display: "flex",
                                  gap: 8,
                                  alignItems: "center",
                                  flexWrap: "wrap",
                                }}
                              >
                                <button
                                  onClick={() =>
                                    setExpandedProposals((prev) => ({
                                      ...prev,
                                      [prop.id]: !prev[prop.id],
                                    }))
                                  }
                                  style={{ fontSize: 12, padding: "4px 10px" }}
                                >
                                  {isExpanded ? "Ẩn nội dung .md" : "Xem trước .md"}
                                </button>
                                {prop.status === "pending" && (
                                  <>
                                    <button
                                      className="primary"
                                      disabled={busy}
                                      onClick={() => handleApplyProposal(prop.id)}
                                      style={{ fontSize: 12, padding: "4px 10px" }}
                                    >
                                      {busy ? "Đang áp dụng..." : "Áp dụng vào Skill (.md)"}
                                    </button>
                                    <button
                                      disabled={busy}
                                      onClick={() => handleDismissProposal(prop.id)}
                                      style={{ fontSize: 12, padding: "4px 10px" }}
                                    >
                                      Bỏ qua
                                    </button>
                                  </>
                                )}
                              </div>

                              {isExpanded && (
                                <pre
                                  style={{
                                    marginTop: 8,
                                    marginBottom: 0,
                                    padding: 10,
                                    borderRadius: 6,
                                    background: "#0f172a",
                                    color: "#e2e8f0",
                                    fontSize: 12,
                                    overflowX: "auto",
                                    whiteSpace: "pre-wrap",
                                  }}
                                >
                                  {prop.proposedContent}
                                </pre>
                              )}
                            </div>
                          );
                        })
                      )}
                    </div>
                  )}
                  {/* Tab 5: Token theo Agent */}
                  {activeTab === "tokens" && (
                    <div style={{ display: "flex", flexDirection: "column", gap: 10 }}>
                      {(detail?.agents ?? []).length === 0 ? (
                        <div style={{ fontSize: 13, color: "var(--muted)" }}>
                          Chưa có dữ liệu Agent cho phiên Swarm này.
                        </div>
                      ) : (
                        <table className="agent-token-table">
                          <thead>
                            <tr>
                              <th>Agent</th>
                              <th>Vai trò</th>
                              <th className="num">Input</th>
                              <th className="num">Output</th>
                              <th className="num">Tổng</th>
                              <th style={{ width: 140 }}>% Tỉ lệ</th>
                            </tr>
                          </thead>
                          <tbody>
                            {detail!.agents.map((ag) => {
                              const rMeta = roleMeta(ag.role);
                              const agTotal = ag.tokenIn + ag.tokenOut;
                              const pct =
                                taskTotalTokens > 0
                                  ? Math.min(100, (agTotal / taskTotalTokens) * 100)
                                  : 0;
                              return (
                                <tr
                                  key={ag.id}
                                  style={{ cursor: "pointer" }}
                                  onClick={() => setSelectedAgentKey(ag.agentKey)}
                                >
                                  <td>
                                    <div style={{ fontWeight: 600 }}>{ag.agentKey}</div>
                                    {ag.name && ag.name !== ag.agentKey && (
                                      <div style={{ fontSize: 11, color: "var(--muted)" }}>
                                        {ag.name}
                                      </div>
                                    )}
                                    {ag.model && ag.model.trim() && (
                                      <span
                                        className="badge"
                                        style={{
                                          marginTop: 2,
                                          background: "#ecfeff",
                                          color: "#0e7490",
                                          border: "1px solid #a5f3fc",
                                          fontSize: 10,
                                        }}
                                      >
                                        🤖 {ag.model}
                                      </span>
                                    )}
                                  </td>
                                  <td>
                                    <span style={{ color: rMeta.accent, fontWeight: 600 }}>
                                      {rMeta.icon} {rMeta.label}
                                    </span>
                                  </td>
                                  <td className="num" title={ag.tokenIn.toLocaleString()}>
                                    {ag.tokenIn.toLocaleString()}
                                  </td>
                                  <td className="num" title={ag.tokenOut.toLocaleString()}>
                                    {ag.tokenOut.toLocaleString()}
                                  </td>
                                  <td className="num" title={agTotal.toLocaleString()}>
                                    <strong>{agTotal.toLocaleString()}</strong>
                                  </td>
                                  <td>
                                    <div style={{ display: "flex", alignItems: "center", gap: 6 }}>
                                      <div className="token-bar-track" style={{ flex: 1 }}>
                                        <div
                                          className="token-bar-fill"
                                          style={{ width: `${pct}%`, background: rMeta.accent }}
                                        />
                                      </div>
                                      <span style={{ fontSize: 11, minWidth: 38, textAlign: "right" }}>
                                        {pct.toFixed(1)}%
                                      </span>
                                    </div>
                                  </td>
                                </tr>
                              );
                            })}
                            <tr className="total-row">
                              <td colSpan={2}>Tổng toàn bộ Task (Swarm Run)</td>
                              <td className="num">{currentRun.tokenIn.toLocaleString()}</td>
                              <td className="num">{currentRun.tokenOut.toLocaleString()}</td>
                              <td className="num">{taskTotalTokens.toLocaleString()}</td>
                              <td>
                                <div style={{ display: "flex", alignItems: "center", gap: 6 }}>
                                  <div className="token-bar-track" style={{ flex: 1 }}>
                                    <div
                                      className="token-bar-fill"
                                      style={{ width: taskTotalTokens > 0 ? "100%" : "0%" }}
                                    />
                                  </div>
                                  <span style={{ fontSize: 11, minWidth: 38, textAlign: "right" }}>
                                    {taskTotalTokens > 0 ? "100.0%" : "0.0%"}
                                  </span>
                                </div>
                              </td>
                            </tr>
                          </tbody>
                        </table>
                      )}
                    </div>
                  )}
                </div>
              </div>
            </>
          )}
        </div>
      </div>

      {/* ARTIFACT QUICK PREVIEW DRAWER */}
      {previewArtifactPath && allArtifacts.length > 0 && (
        <ArtifactPreviewPanel
          artifacts={allArtifacts}
          selectedPath={previewArtifactPath}
          onSelectPath={(fp) => setPreviewArtifactPath(fp)}
          onClose={() => setPreviewArtifactPath(null)}
          mode="drawer"
          refreshToken={detail?.run.updatedAt}
          onRequestEdit={
            onEditArtifactInChat && detail?.run?.jobId
              ? async (art, instr) => {
                  await onEditArtifactInChat(detail.run.jobId, art, instr);
                }
              : undefined
          }
        />
      )}

      {/* LAUNCHER MODAL */}
      {launcherOpen && (
        <div
          className="swarm-modal-backdrop"
          role="dialog"
          aria-modal="true"
          aria-labelledby="swarm-launcher-title"
          onClick={closeLauncher}
        >
          <div ref={launcherDialogRef} className="swarm-modal" onClick={(e) => e.stopPropagation()}>
            <div
              style={{
                display: "flex",
                justifyContent: "space-between",
                alignItems: "center",
                marginBottom: 14,
              }}
            >
              <h2 id="swarm-launcher-title" style={{ margin: 0, fontSize: 18 }}>
                Khởi chạy Agent Swarm mới
              </h2>
              <button disabled={launching} onClick={closeLauncher}>
                Đóng
              </button>
            </div>

            <div className="form-field">
              <label htmlFor="swarm-prompt-input">Yêu cầu công việc (Prompt)</label>
              <textarea
                id="swarm-prompt-input"
                rows={4}
                placeholder="Mô tả mục tiêu tổng thể để Orchestrator tự động phân tích, chọn Claude Skills, chia các Worker chạy song song và Evaluator kiểm tra chéo..."
                value={promptInput}
                onChange={(e) => setPromptInput(e.target.value)}
              />
              <div style={{ display: "flex", flexWrap: "wrap", gap: 6, marginTop: 6 }}>
                {PROMPT_EXAMPLES.map((ex, i) => (
                  <button
                    key={i}
                    type="button"
                    onClick={() => setPromptInput(ex)}
                    style={{
                      fontSize: 11,
                      padding: "3px 8px",
                      background: "var(--surface-alt)",
                      color: "var(--muted)",
                    }}
                  >
                    Ví dụ {i + 1}
                  </button>
                ))}
              </div>
            </div>

            <div className="form-field">
              <label htmlFor="swarm-input-path">Tệp đầu vào đính kèm (tùy chọn)</label>
              <div style={{ display: "flex", gap: 8, alignItems: "center" }}>
                <input
                  id="swarm-input-path"
                  type="text"
                  placeholder="Chưa chọn tệp (PDF, Excel, Word, DXF, TXT...)"
                  value={inputPath}
                  onChange={(e) => setInputPath(e.target.value)}
                />
                <button type="button" onClick={handlePickInputFile}>
                  Chọn tệp
                </button>
                {inputPath && (
                  <button type="button" onClick={() => setInputPath("")}>
                    Xóa
                  </button>
                )}
              </div>
            </div>

            <div
              style={{
                display: "grid",
                gridTemplateColumns: "1fr 1fr",
                gap: 12,
                marginBottom: 12,
              }}
            >
              <div className="form-field" style={{ marginBottom: 0 }}>
                <label htmlFor="swarm-max-rework-rounds">Số vòng làm lại tối đa (0–10 vòng)</label>
                <input
                  id="swarm-max-rework-rounds"
                  type="number"
                  min={0}
                  max={10}
                  value={maxReworkRounds}
                  onChange={(e) =>
                    setMaxReworkRounds(Math.max(0, Math.min(10, Number(e.target.value) || 0)))
                  }
                />
              </div>
              <div
                className="form-field"
                style={{
                  marginBottom: 0,
                  display: "flex",
                  alignItems: "flex-end",
                  paddingBottom: 6,
                }}
              >
                <label
                  htmlFor="swarm-auto-apply-skills"
                  style={{
                    display: "flex",
                    alignItems: "center",
                    gap: 8,
                    marginBottom: 0,
                    cursor: "pointer",
                  }}
                >
                  <input
                    id="swarm-auto-apply-skills"
                    type="checkbox"
                    checked={autoApplySkills}
                    onChange={(e) => setAutoApplySkills(e.target.checked)}
                  />
                  Tự động áp dụng cải tiến Skill
                </label>
              </div>
            </div>

            <div className="form-field">
              <div id="swarm-skill-hints-label" style={{ fontWeight: 600, marginBottom: 6 }}>
                Gợi ý Claude Skills ưu tiên (tùy chọn — {selectedSkillHints.length} đã chọn)
              </div>
              {skills.length === 0 ? (
                <div style={{ fontSize: 12, color: "var(--muted)" }}>
                  Chưa có Skill nào được nạp. Orchestrator sẽ tự lập kế hoạch theo ngữ cảnh.
                </div>
              ) : (
                <div role="group" aria-labelledby="swarm-skill-hints-label" style={{ display: "flex", flexWrap: "wrap", gap: 6 }}>
                  {skills.map((sk) => {
                    const picked = selectedSkillHints.includes(sk.frontmatter.name);
                    return (
                      <button
                        key={sk.id}
                        type="button"
                        title={sk.frontmatter.description}
                        onClick={() => toggleSkillHint(sk.frontmatter.name)}
                        style={{
                          fontSize: 12,
                          padding: "4px 10px",
                          borderRadius: 999,
                          background: picked ? "#6d28d9" : "var(--surface-alt)",
                          color: picked ? "#fff" : "var(--text)",
                          borderColor: picked ? "#6d28d9" : "var(--border)",
                          opacity: sk.frontmatter.enabled ? 1 : 0.6,
                        }}
                      >
                        ✦ {sk.frontmatter.name}
                      </button>
                    );
                  })}
                </div>
              )}
            </div>

            <div style={{ display: "flex", justifyContent: "flex-end", gap: 8, marginTop: 14 }}>
              <button disabled={launching} onClick={() => setLauncherOpen(false)}>
                Hủy
              </button>
              <button className="primary" disabled={launching} onClick={handleStartSwarm}>
                {launching ? "Đang khởi chạy..." : "Khởi chạy Swarm"}
              </button>
            </div>
          </div>
        </div>
      )}
    </div>
  );
}

export default SwarmTopologyView;
