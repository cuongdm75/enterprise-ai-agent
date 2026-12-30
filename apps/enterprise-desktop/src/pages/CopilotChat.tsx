import { memo, useCallback, useEffect, useMemo, useRef, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { open } from "@tauri-apps/plugin-dialog";
import { reportNonFatalError } from "../utils/errorReport";
import {
  AgentStreamEvent,
  api,
  ArtifactDto,
  ChatLogEntry,
  ChatMessageItem,
  ClarificationRecord,
  ConversationSummaryDto,
  ExecutionPlan,
  formatCostUsd,
  formatTokens,
  Job,
  JobDetailDto,
  JobUpdatedEvent,
  KbWorkspaceProgressDto,
  LlmGatewayStatusDto,
  PendingApprovalDto,
  ResearchProgressEvent,
  ResearchSourceCardDto,
  RollbackSnapshotResponse,
  SessionHistoryDto,
  SetupStateDto,
  SwarmDetailDto,
  SwarmStatus,
  SwarmUpdatedEvent,
  SyncToolsReport,
  TaskCheckpointDto,
  TaskCheckpointRecord,
  LlmRouteFallbackEvent,
  ToolsIndexUpdatedEvent,
  WebAccountInfo,
  WebProviderAttentionEvent,
  WebProviderId,
} from "../api";
import ChatMarkdown, { stripMarkdown } from "../components/ChatMarkdown";
import ModelSelector from "../components/ModelSelector";
import {
  DEFAULT_WEB_ACCOUNTS,
  getWebProviderMeta,
  mergeWebAccounts,
  upsertWebAccount,
  WEB_PROVIDER_LIST,
} from "../components/WebAccountsPanel";
import {
  badgeClassForKind,
  fallbackArtifactsFromSnapshots,
  openArtifactExternal,
} from "../utils/artifacts";
import { confirmAction } from "../utils/dialog";
import ArtifactPreviewPanel from "../components/ArtifactPreviewPanel";
import CitationChips, {
  CitationChipItem,
  hybridHitToCitationChip,
  parseCitationString,
} from "../components/CitationChips";
import ClarificationCard from "../components/ClarificationCard";
import ExecutionPlanTracker, { LiveToolCallItem } from "../components/ExecutionPlanTracker";
import HitlApprovalModal from "../components/HitlApprovalModal";
import ResearchSourceCards, { ResearchProgressBanner } from "../components/ResearchSourceCards";
import RightInspectorPane, { LiveTokenSnapshot } from "../components/RightInspectorPane";
import SkillImproverChatCard from "../components/SkillImproverChatCard";
import SwarmChatInlinePanel from "../components/SwarmChatInlinePanel";

const ACTIVE_SWARM_STATUSES = new Set<SwarmStatus>([
  "analyzing",
  "planning",
  "executing",
  "reviewing",
  "evaluating",
  "reworking",
  "improving_skills",
]);

interface Props {
  activeConversationId: string | null;
  onSelectConversation: (id: string | null) => void;
  onOpenFlow?: (flowId: string) => void;
  onOpenSwarm?: (swarmId: string) => void;
  onOpenWebAccountsSettings?: () => void;
  focusedArtifactPath?: string | null;
  onClearFocusedArtifact?: () => void;
}

interface StreamingThought {
  key: string;
  messageIndex: number;
  role: string;
  content: string;
  timestamp: string;
}

interface InlineOptimizationCard {
  proposalId: string;
  jobId: string;
  targetToolFullName: string;
  humanReadableSummary: string;
  proposedTags: string[];
  confidence: number;
  timestamp: string;
}

function formatConfidencePercent(confidence: number): string {
  if (!Number.isFinite(confidence)) return "0%";
  const pct = confidence <= 1 ? Math.round(confidence * 100) : Math.round(confidence);
  return `${Math.max(0, Math.min(100, pct))}%`;
}

const CHAT_LEFT_COLLAPSED_STORAGE_KEY = "eaa_chat_left_collapsed_v1";
const COMPACT_INSPECTOR_MEDIA_QUERY = "(max-width: 1180px)";
export const MAX_LIVE_TOOL_CALLS = 100;
export const MAX_TOOL_RESULT_SUMMARY_CHARS = 500;

export function truncateToolResultSummary(
  raw: string | null | undefined,
): string | null | undefined {
  if (typeof raw !== "string" || raw.length <= MAX_TOOL_RESULT_SUMMARY_CHARS) {
    return raw;
  }
  return `${raw.slice(0, MAX_TOOL_RESULT_SUMMARY_CHARS)}…`;
}

export function appendCappedLiveToolCall(
  prev: LiveToolCallItem[],
  item: LiveToolCallItem,
): LiveToolCallItem[] {
  const cappedItem: LiveToolCallItem = {
    ...item,
    resultSummary: truncateToolResultSummary(item.resultSummary),
  };
  const idx = prev.findIndex((x) => x.id === cappedItem.id);
  const next = idx >= 0 ? [...prev] : [...prev, cappedItem];
  if (idx >= 0) {
    next[idx] = cappedItem;
  }
  return next.length > MAX_LIVE_TOOL_CALLS
    ? next.slice(next.length - MAX_LIVE_TOOL_CALLS)
    : next;
}

function formatDisplayTitle(raw: string): string {
  return raw.replace(/`+/g, "").replace(/\s+/g, " ").trim();
}

const RUNNING_STATUSES = new Set(["queued", "planning", "executing", "verifying"]);

function isSyntheticRetryPrompt(content: string): boolean {
  const trimmed = content.trim();
  return (
    trimmed.startsWith("Your previous response was empty") ||
    trimmed.startsWith("[System Recovery]")
  );
}

function isInternalToolCallLog(content: string): boolean {
  const trimmed = content.trim();
  return /^\[tool_calls:\s*[\s\S]*\]$/.test(trimmed);
}

function normalizeMessageForDedupe(content: string): string {
  return content
    .replace(/<request_plan>[\s\S]*?<\/request_plan>/g, "")
    .replace(/<workspace_files>[\s\S]*?<\/workspace_files>/g, "")
    .trim();
}

function assistantTextMatches(persisted: string, streaming: string): boolean {
  const p = persisted.trim();
  const s = streaming.trim();
  if (!p || !s) return false;
  if (p === s) return true;
  // agent-harness truncates persisted chat_logs assistant entries at 2000 chars.
  const prefixLen = Math.min(p.length, 1800);
  if (prefixLen >= 120 && s.startsWith(p.slice(0, prefixLen))) {
    return true;
  }
  return false;
}

function parseJsonObjectFromToolResult(raw: string): Record<string, unknown> | null {
  const trimmed = raw.trim();
  if (!trimmed) return null;
  try {
    const parsed = JSON.parse(trimmed) as unknown;
    if (parsed && typeof parsed === "object" && !Array.isArray(parsed)) {
      return parsed as Record<string, unknown>;
    }
  } catch (err) {
    reportNonFatalError("CopilotChat.parseToolJsonObject", err);
    // Fall through to scan outermost JSON object when wrapped/suffixed by guard or warnings
  }
  const start = trimmed.indexOf("{");
  const end = trimmed.lastIndexOf("}");
  if (start >= 0 && end > start) {
    try {
      const parsed = JSON.parse(trimmed.slice(start, end + 1)) as unknown;
      if (parsed && typeof parsed === "object" && !Array.isArray(parsed)) {
        return parsed as Record<string, unknown>;
      }
    } catch {
      return null;
    }
  }
  return null;
}

function normalizeResearchSourceCard(
  raw: Record<string, unknown>,
  fallbackIndex: number,
): ResearchSourceCardDto | null {
  const url = String(raw.url ?? raw.source_url ?? raw.sourceUrl ?? "").trim();
  const docId = String(raw.docId ?? raw.doc_id ?? "").trim();
  if (!url && !docId) return null;

  let domain = String(raw.domain ?? "").trim();
  if (!domain && url) {
    try {
      domain = new URL(url).hostname;
    } catch {
      domain = "";
    }
  }

  return {
    docId: docId || url,
    citationIndex:
      typeof raw.citationIndex === "number"
        ? raw.citationIndex
        : typeof raw.citation_index === "number"
          ? raw.citation_index
          : fallbackIndex + 1,
    title: String(raw.title ?? domain ?? url).trim() || "Nguồn Web",
    domain,
    url,
    faviconUrl:
      raw.faviconUrl !== undefined
        ? (raw.faviconUrl as string | null)
        : raw.favicon_url !== undefined
          ? (raw.favicon_url as string | null)
          : null,
    snippet: String(raw.snippet ?? "").trim(),
    savedToWorkspace: Boolean(raw.savedToWorkspace ?? raw.saved_to_workspace ?? false),
    expiresAt:
      raw.expiresAt !== undefined
        ? (raw.expiresAt as string | null)
        : raw.expires_at !== undefined
          ? (raw.expires_at as string | null)
          : null,
  };
}

function parseCheckpointRecord(cp: TaskCheckpointRecord | null | undefined): {
  plan: ExecutionPlan | null;
  stepIndex: number;
  activeSessionTools: string[];
  tempFiles: string[];
  hasHandoff: boolean;
} {
  if (!cp) {
    return {
      plan: null,
      stepIndex: 0,
      activeSessionTools: [],
      tempFiles: [],
      hasHandoff: false,
    };
  }
  let plan: ExecutionPlan | null = null;
  if (cp.plan_json) {
    try {
      plan = JSON.parse(cp.plan_json) as ExecutionPlan;
    } catch {
      plan = null;
    }
  }
  let activeSessionTools: string[] = [];
  try {
    const parsed = JSON.parse(cp.active_session_tools_json);
    if (Array.isArray(parsed)) {
      activeSessionTools = parsed.filter((x): x is string => typeof x === "string");
    }
  } catch {
    activeSessionTools = [];
  }
  let tempFiles: string[] = [];
  try {
    const parsed = JSON.parse(cp.temp_files_json);
    if (Array.isArray(parsed)) {
      tempFiles = parsed.filter((x): x is string => typeof x === "string");
    }
  } catch {
    tempFiles = [];
  }
  return {
    plan,
    stepIndex: cp.step_index,
    activeSessionTools,
    tempFiles,
    hasHandoff: Boolean(cp.handoff_state_json),
  };
}

interface ChatDisplayMessage {
  id: string;
  role: "user" | "assistant";
  content: string;
  toolName: string | null;
  effectiveProvider?: string | null;
  effectiveModel?: string | null;
  requestedRoute?: string | null;
  fallbackReason?: string | null;
}

function formatMessageFallbackBadge(m: ChatDisplayMessage): {
  label: string;
  title: string;
} | null {
  if (m.role !== "assistant") return null;
  const effProvider = m.effectiveProvider ?? null;
  const effModel = m.effectiveModel ?? null;
  const reqRoute = m.requestedRoute ?? null;
  const reason = m.fallbackReason ?? null;
  const isFallback = Boolean(
    reason ||
      (reqRoute &&
        effProvider &&
        reqRoute.toLowerCase() !== effProvider.toLowerCase()),
  );
  if (!isFallback) return null;
  const target = effModel || effProvider || "fallback";
  const source = reqRoute || "primary";
  return {
    label: `Fallback: ${source} → ${target}`,
    title: reason || `Đã chuyển dự phòng từ ${source} sang ${target}`,
  };
}

const ChatMessagesList = memo(function ChatMessagesList({
  messages,
  activeSwarmDetail,
  onOpenSwarm,
  onCancelSwarm,
  swarmCancelling,
}: {
  messages: ChatDisplayMessage[];
  activeSwarmDetail: SwarmDetailDto | null;
  onOpenSwarm?: (swarmId: string) => void;
  onCancelSwarm: (swarmId: string) => void;
  swarmCancelling: boolean;
}) {
  const renderBubble = (m: ChatDisplayMessage) => {
    const fb = formatMessageFallbackBadge(m);
    return (
      <div
        key={m.id}
        className={`msg-bubble ${m.role === "user" ? "user" : "assistant"}`}
      >
        {fb && (
          <div style={{ marginBottom: 6 }}>
            <span className="model-fallback-badge" title={fb.title}>
              ⚠ {fb.label}
            </span>
          </div>
        )}
        {m.role === "assistant" ? <ChatMarkdown content={m.content} /> : m.content}
      </div>
    );
  };

  if (!activeSwarmDetail) {
    return <>{messages.map(renderBubble)}</>;
  }

  const swarmPromptNorm = normalizeMessageForDedupe(activeSwarmDetail.run.userPrompt);
  let anchorUserIdx = -1;
  if (swarmPromptNorm.length > 0) {
    for (let i = messages.length - 1; i >= 0; i--) {
      if (
        messages[i].role === "user" &&
        normalizeMessageForDedupe(messages[i].content) === swarmPromptNorm
      ) {
        anchorUserIdx = i;
        break;
      }
    }
  }
  if (anchorUserIdx < 0) {
    anchorUserIdx = messages.findIndex((m) => m.role === "user");
  }
  const hasFinalMessageInChat =
    anchorUserIdx >= 0
      ? messages.slice(anchorUserIdx + 1).some((m) => m.role === "assistant")
      : messages.some((m) => m.role === "assistant");
  const swarmPanel = (
    <SwarmChatInlinePanel
      key={`swarm-panel-${activeSwarmDetail.run.id}`}
      detail={activeSwarmDetail}
      hasFinalMessageInChat={hasFinalMessageInChat}
      onOpenSwarmDashboard={onOpenSwarm}
      onCancelSwarm={onCancelSwarm}
      cancelling={swarmCancelling}
    />
  );

  if (anchorUserIdx < 0) {
    return (
      <>
        {swarmPanel}
        {messages.map(renderBubble)}
      </>
    );
  }

  return (
    <>
      {messages.flatMap((m, idx) => {
        const bubble = renderBubble(m);
        return idx === anchorUserIdx ? [bubble, swarmPanel] : [bubble];
      })}
    </>
  );
});

export default function CopilotChat({
  activeConversationId,
  onSelectConversation,
  onOpenFlow,
  onOpenSwarm,
  onOpenWebAccountsSettings,
  focusedArtifactPath,
  onClearFocusedArtifact,
}: Props) {
  const [conversations, setConversations] = useState<ConversationSummaryDto[]>([]);
  const [checkpoints, setCheckpoints] = useState<TaskCheckpointDto[]>([]);
  const [chatLogCounts, setChatLogCounts] = useState<Record<string, number>>({});
  const [leftTab, setLeftTab] = useState<"sessions" | "checkpoints">("sessions");
  const [leftCollapsed, setLeftCollapsed] = useState<boolean>(() => {
    try {
      const saved = localStorage.getItem(CHAT_LEFT_COLLAPSED_STORAGE_KEY);
      return saved === null ? true : saved === "true";
    } catch {
      return true;
    }
  });
  const [isCompactViewport, setIsCompactViewport] = useState<boolean>(() =>
    typeof window !== "undefined" ? window.matchMedia(COMPACT_INSPECTOR_MEDIA_QUERY).matches : false,
  );
  const [rightCollapsed, setRightCollapsed] = useState<boolean>(() =>
    typeof window !== "undefined" ? window.matchMedia(COMPACT_INSPECTOR_MEDIA_QUERY).matches : false,
  );
  const [composerExpanded, setComposerExpanded] = useState(false);

  const [settings, setSettings] = useState<SetupStateDto | null>(null);
  const [activeRouteId, setActiveRouteId] = useState<string | null>(null);
  const [gatewayStatus, setGatewayStatus] = useState<LlmGatewayStatusDto | null>(null);
  const [switchingModel, setSwitchingModel] = useState(false);
  const [webAccounts, setWebAccounts] = useState<WebAccountInfo[]>(DEFAULT_WEB_ACCOUNTS);
  const [webAttentionAlerts, setWebAttentionAlerts] = useState<WebProviderAttentionEvent[]>([]);
  const [routeFallbackAlert, setRouteFallbackAlert] = useState<LlmRouteFallbackEvent | null>(null);
  const [openingWebProvider, setOpeningWebProvider] = useState<WebProviderId | null>(null);
  const [searchQuery, setSearchQuery] = useState("");
  const [input, setInput] = useState("");
  const [attachedInputPath, setAttachedInputPath] = useState<string | null>(null);
  const [swarmMode, setSwarmMode] = useState(false);
  const [lastSwarmId, setLastSwarmId] = useState<string | null>(null);
  const [activeSwarmDetail, setActiveSwarmDetail] = useState<SwarmDetailDto | null>(null);
  const [swarmCancelling, setSwarmCancelling] = useState(false);
  const [skillProposalBusyId, setSkillProposalBusyId] = useState<string | null>(null);

  const [sessionHistory, setSessionHistory] = useState<SessionHistoryDto | null>(null);
  const [detail, setDetail] = useState<JobDetailDto | null>(null);
  const [sending, setSending] = useState(false);
  const [retrying, setRetrying] = useState(false);
  const [resumingCheckpointId, setResumingCheckpointId] = useState<string | null>(null);
  const [rollingBack, setRollingBack] = useState(false);

  const [renamingId, setRenamingId] = useState<string | null>(null);
  const [renameText, setRenameText] = useState("");
  const [infoMsg, setInfoMsg] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [streamError, setStreamError] = useState<string | null>(null);

  const [bubbleOpen, setBubbleOpen] = useState(false);
  const [selectedArtifactPath, setSelectedArtifactPath] = useState<string | null>(null);
  const [manuallyClosedSig, setManuallyClosedSig] = useState<string | null>(null);
  const [lastAutoOpenedSig, setLastAutoOpenedSig] = useState<string | null>(null);

  const [gateNote, setGateNote] = useState("");
  const [gateBusy, setGateBusy] = useState(false);

  // Live agent://stream state for the active session
  const [streamingThoughts, setStreamingThoughts] = useState<StreamingThought[]>([]);
  const pendingThoughtDeltasRef = useRef<
    Map<string, { messageIndex: number; role: string; delta: string; timestamp: string }>
  >(new Map());
  const thoughtRafRef = useRef<number | null>(null);

  const clearPendingThoughtDeltas = useCallback(() => {
    if (thoughtRafRef.current !== null) {
      cancelAnimationFrame(thoughtRafRef.current);
      thoughtRafRef.current = null;
    }
    pendingThoughtDeltasRef.current.clear();
  }, []);

  const flushPendingThoughtDeltas = useCallback(() => {
    thoughtRafRef.current = null;
    const pending = pendingThoughtDeltasRef.current;
    if (pending.size === 0) return;
    const batch = Array.from(pending.entries());
    pending.clear();
    setStreamingThoughts((prev) => {
      let next = prev;
      for (const [key, entry] of batch) {
        const idx = next.findIndex((t) => t.key === key);
        if (idx >= 0) {
          if (next === prev) next = [...prev];
          next[idx] = {
            ...next[idx],
            content: next[idx].content + entry.delta,
            timestamp: entry.timestamp,
          };
        } else {
          if (next === prev) next = [...prev];
          next.push({
            key,
            messageIndex: entry.messageIndex,
            role: entry.role,
            content: entry.delta,
            timestamp: entry.timestamp,
          });
        }
      }
      return next;
    });
  }, []);
  const [streamPlan, setStreamPlan] = useState<ExecutionPlan | null>(null);
  const [streamStepIndex, setStreamStepIndex] = useState<number>(0);
  const [streamActiveTools, setStreamActiveTools] = useState<string[]>([]);
  const [streamTempFiles, setStreamTempFiles] = useState<string[]>([]);
  const [streamHasHandoff, setStreamHasHandoff] = useState(false);
  const [liveToolCalls, setLiveToolCalls] = useState<LiveToolCallItem[]>([]);
  const [liveApproval, setLiveApproval] = useState<PendingApprovalDto | null>(null);
  const [hitlModalOpen, setHitlModalOpen] = useState(false);
  const [pendingClarification, setPendingClarification] = useState<ClarificationRecord | null>(
    null,
  );
  const [dismissedClarificationId, setDismissedClarificationId] = useState<string | null>(null);

  const [liveTokens, setLiveTokens] = useState<{
    tokenIn: number;
    tokenOut: number;
    totalTokens: number;
    costUsd: number;
  }>({ tokenIn: 0, tokenOut: 0, totalTokens: 0, costUsd: 0 });
  const [lastTokenEvent, setLastTokenEvent] = useState<LiveTokenSnapshot | null>(null);
  const [toolsSyncVersion, setToolsSyncVersion] = useState(0);
  const [gatewayVersion, setGatewayVersion] = useState(0);
  const [optimizationsVersion, setOptimizationsVersion] = useState(0);
  const [inlineOptimizations, setInlineOptimizations] = useState<InlineOptimizationCard[]>([]);
  const [optBusyId, setOptBusyId] = useState<string | null>(null);

  const [researchProgress, setResearchProgress] = useState<ResearchProgressEvent | null>(null);
  const [liveResearchSources, setLiveResearchSources] = useState<ResearchSourceCardDto[]>([]);
  const [savedResearchDocIds, setSavedResearchDocIds] = useState<Record<string, boolean>>({});
  const [kbWorkspaces, setKbWorkspaces] = useState<KbWorkspaceProgressDto[]>([]);
  const [optimisticUserMsg, setOptimisticUserMsg] = useState<{
    conversationId: string | null;
    content: string;
  } | null>(null);

  const messagesBoxRef = useRef<HTMLDivElement | null>(null);
  const messagesEndRef = useRef<HTMLDivElement | null>(null);
  const composerTextareaRef = useRef<HTMLTextAreaElement | null>(null);
  const activeConvRef = useRef<string | null>(activeConversationId);
  const activeSwarmIdRef = useRef<string | null>(null);
  const justCreatedConvRef = useRef<string | null>(null);
  const prevMsgCountRef = useRef<number>(0);
  const isNearBottomRef = useRef<boolean>(true);
  const forceScrollBottomRef = useRef<boolean>(false);
  const dismissedApprovalIdRef = useRef<string | null>(null);
  const approvedApprovalIdRef = useRef<string | null>(null);
  const lastStreamDeltaAtRef = useRef<number>(0);
  const lastSwarmEventAtRef = useRef<number>(0);
  const swarmRefreshTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const lastRefreshTriggerRef = useRef<{ sig: string; at: number }>({ sig: "", at: 0 });

  useEffect(() => {
    activeConvRef.current = activeConversationId;
  }, [activeConversationId]);

  useEffect(() => {
    try {
      localStorage.setItem(CHAT_LEFT_COLLAPSED_STORAGE_KEY, String(leftCollapsed));
    } catch (err) {
      reportNonFatalError("CopilotChat.persistLeftCollapsed", err);
    }
  }, [leftCollapsed]);

  useEffect(() => {
    if (typeof window === "undefined") return;
    const mq = window.matchMedia(COMPACT_INSPECTOR_MEDIA_QUERY);
    const onChange = (e: MediaQueryListEvent) => {
      setIsCompactViewport(e.matches);
      if (e.matches) {
        setRightCollapsed(true);
      }
    };
    setIsCompactViewport(mq.matches);
    mq.addEventListener("change", onChange);
    return () => mq.removeEventListener("change", onChange);
  }, []);

  useEffect(() => {
    if (!isCompactViewport || rightCollapsed) return;
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        setRightCollapsed(true);
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [isCompactViewport, rightCollapsed]);

  useEffect(() => {
    const el = composerTextareaRef.current;
    if (!el) return;
    if (composerExpanded) {
      el.style.height = "";
      return;
    }
    el.style.height = "auto";
    const nextHeight = Math.min(Math.max(el.scrollHeight, 32), 160);
    el.style.height = `${nextHeight}px`;
  }, [input, composerExpanded]);

  const loadConversations = useCallback(async () => {
    try {
      const [list, cfg] = await Promise.all([api.listConversations(), api.getSettings()]);
      setConversations(list);
      setSettings(cfg);
      const curId = activeConvRef.current;
      if (curId && !list.some((c) => c.id === curId)) {
        onSelectConversation(list[0]?.id ?? null);
      }
    } catch (e) {
      setError(String(e));
    }
  }, [onSelectConversation]);

  const loadCheckpoints = useCallback(async () => {
    try {
      const list = await api.listTaskCheckpoints();
      setCheckpoints(list);
    } catch (err) {
      reportNonFatalError("CopilotChat.listTaskCheckpoints", err);
    }
  }, []);

  const loadSession = useCallback(async (sessionId: string) => {
    try {
      const history = await api.getSessionHistory(sessionId);
      if (activeConvRef.current !== sessionId) return;
      setSessionHistory(history);
      setDetail(history.detail);
      setChatLogCounts((prev) => ({
        ...prev,
        [sessionId]: history.chatLogs.length,
      }));
      if (!RUNNING_STATUSES.has(history.job.status)) {
        setStreamingThoughts([]);
      }
      if (history.job.status !== "failed") {
        setStreamError(null);
      } else if (history.job.last_error) {
        setStreamError(history.job.last_error);
      }
      if (history.latestCheckpoint) {
        const parsed = parseCheckpointRecord(history.latestCheckpoint);
        setStreamPlan(parsed.plan);
        setStreamStepIndex(parsed.stepIndex);
        setStreamActiveTools(parsed.activeSessionTools);
        setStreamTempFiles(parsed.tempFiles);
        setStreamHasHandoff(parsed.hasHandoff);
      }
      if (history.pendingApproval) {
        const pendingId = history.pendingApproval.approval.id;
        if (approvedApprovalIdRef.current !== pendingId) {
          approvedApprovalIdRef.current = null;
          setLiveApproval(history.pendingApproval);
          if (dismissedApprovalIdRef.current !== pendingId) {
            setHitlModalOpen(true);
          }
        }
      } else {
        approvedApprovalIdRef.current = null;
        setLiveApproval(null);
      }
      setLiveTokens({
        tokenIn: history.job.token_in,
        tokenOut: history.job.token_out,
        totalTokens: history.detail.totalTokens ?? history.job.token_in + history.job.token_out,
        costUsd: history.job.cost_usd,
      });
    } catch {
      // Fallback to legacy getJobDetail if session history isn't available yet
      const d = await api.getJobDetail(sessionId);
      if (activeConvRef.current !== sessionId) return;
      setDetail(d);
      setSessionHistory(null);
    }
  }, []);

  const loadSwarmById = useCallback(async (swarmId: string) => {
    try {
      const sw = await api.getSwarmDetail(swarmId);
      if (activeConvRef.current && sw.run.jobId !== activeConvRef.current) {
        return;
      }
      activeSwarmIdRef.current = sw.run.id;
      setLastSwarmId(sw.run.id);
      setActiveSwarmDetail(sw);
    } catch (err) {
      reportNonFatalError("CopilotChat.loadSwarmById", err);
    }
  }, []);

  const refreshAfterJobUpdate = useCallback(
    (jobId: string | undefined, status: string | undefined, reloadActiveSession: boolean) => {
      const sig = `${jobId ?? "*"}:${status ?? "*"}`;
      const now = Date.now();
      const prev = lastRefreshTriggerRef.current;
      if (prev.sig === sig && now - prev.at < 250) {
        return;
      }
      lastRefreshTriggerRef.current = { sig, at: now };
      void loadConversations();
      void loadCheckpoints();
      const curId = activeConvRef.current;
      if (reloadActiveSession && curId && (!jobId || jobId === curId)) {
        void loadSession(curId);
        if (activeSwarmIdRef.current) {
          void loadSwarmById(activeSwarmIdRef.current);
        }
      }
    },
    [loadCheckpoints, loadConversations, loadSession, loadSwarmById],
  );

  const loadSwarmForJob = useCallback(
    async (jobId: string) => {
      try {
        const run = await api.getSwarmByJob(jobId);
        if (activeConvRef.current !== jobId) return;
        if (!run) {
          activeSwarmIdRef.current = null;
          setActiveSwarmDetail(null);
          return;
        }
        await loadSwarmById(run.id);
      } catch {
        if (activeConvRef.current === jobId) {
          activeSwarmIdRef.current = null;
          setActiveSwarmDetail(null);
        }
      }
    },
    [loadSwarmById],
  );

  // Register listeners for agent://stream, job-updated, swarm-updated, and tools-synced once on mount
  useEffect(() => {
    let active = true;
    void loadConversations();
    void loadCheckpoints();
    api
      .kbListWorkspaces()
      .then((ws) => {
        if (active) setKbWorkspaces(ws);
      })
      .catch((err) => {
        reportNonFatalError("CopilotChat.kbListWorkspaces", err);
      });
    api
      .getLlmGatewayStatus()
      .then((gw) => {
        if (!active) return;
        setGatewayStatus(gw);
        setActiveRouteId(gw.activeRouteId ?? gw.activeProvider);
      })
      .catch((err) => {
        reportNonFatalError("CopilotChat.getLlmGatewayStatus", err);
      });
    api
      .getAllWebProvidersStatus()
      .then((list) => {
        if (active) setWebAccounts(mergeWebAccounts(list));
      })
      .catch((err) => {
        reportNonFatalError("CopilotChat.getAllWebProvidersStatus", err);
      });

    const unlistenWebStatusPromise = listen<WebAccountInfo>(
      "web-provider-status-changed",
      (ev) => {
        if (!active) return;
        const payload = ev.payload;
        if (!payload?.provider) return;
        setWebAccounts((prev) => upsertWebAccount(prev, payload));
        if (payload.status === "connected" || payload.status === "disconnected") {
          setWebAttentionAlerts((prev) =>
            prev.filter((a) => a.provider !== payload.provider),
          );
        }
        setGatewayVersion((v) => v + 1);
        api
          .getLlmGatewayStatus()
          .then((gw) => {
            if (!active) return;
            setGatewayStatus(gw);
            setActiveRouteId(gw.activeRouteId ?? gw.activeProvider);
          })
          .catch((err) => {
            reportNonFatalError("CopilotChat.refreshGatewayOnWebEvent", err);
          });
      },
    );

    const unlistenWebAttentionPromise = listen<WebProviderAttentionEvent>(
      "web-provider-attention-needed",
      (ev) => {
        if (!active) return;
        const payload = ev.payload;
        if (!payload?.provider) return;
        setWebAttentionAlerts((prev) => {
          const filtered = prev.filter((a) => a.provider !== payload.provider);
          return [...filtered, payload];
        });
        setWebAccounts((prev) =>
          prev.map((a) =>
            a.provider === payload.provider
              ? { ...a, status: "requires_attention" }
              : a,
          ),
        );
      },
    );

    const unlistenRouteFallbackPromise = listen<LlmRouteFallbackEvent>(
      "llm-route-fallback",
      (ev) => {
        if (!active) return;
        const payload = ev.payload;
        if (!payload?.toModel) return;
        const curId = activeConvRef.current;
        if (curId && payload.jobId && payload.jobId !== curId) {
          return;
        }
        setRouteFallbackAlert(payload);
      },
    );

    const unlistenKbUpdatedPromise = listen("kb-indexing-updated", () => {
      if (!active) return;
      api
        .kbListWorkspaces()
        .then((ws) => {
          if (active) setKbWorkspaces(ws);
        })
        .catch((err) => {
          reportNonFatalError("CopilotChat.refreshKbWorkspaces", err);
        });
    });

    const unlistenResearchProgressPromise = listen<ResearchProgressEvent>(
      "research-progress",
      (ev) => {
        if (!active) return;
        const payload = ev.payload;
        if (!payload) return;
        const curId = activeConvRef.current;
        if (curId && payload.jobId && payload.jobId !== curId) {
          return;
        }
        setResearchProgress(payload);
        if (Array.isArray(payload.sources) && payload.sources.length > 0) {
          setLiveResearchSources(payload.sources);
        }
      },
    );

    const unlistenJobPromise = listen<JobUpdatedEvent>("job-updated", (ev) => {
      if (!active) return;
      refreshAfterJobUpdate(ev.payload?.jobId, ev.payload?.status, true);
    });

    const unlistenSwarmPromise = listen<SwarmUpdatedEvent>("swarm-updated", (ev) => {
      if (!active) return;
      const payload = ev.payload;
      if (!payload) return;
      const isTerminal =
        payload.status === "completed" ||
        payload.status === "failed" ||
        payload.status === "cancelled";
      const curId = activeConvRef.current;
      const curSwarmId = activeSwarmIdRef.current;
      if (
        (curId && payload.jobId === curId) ||
        (curSwarmId && payload.swarmId === curSwarmId)
      ) {
        lastSwarmEventAtRef.current = Date.now();
        if (isTerminal) {
          if (swarmRefreshTimerRef.current) {
            clearTimeout(swarmRefreshTimerRef.current);
            swarmRefreshTimerRef.current = null;
          }
          void loadSwarmById(payload.swarmId);
          if (payload.jobId) {
            void loadSession(payload.jobId);
          }
          void loadConversations();
        } else if (!swarmRefreshTimerRef.current) {
          const targetSwarmId = payload.swarmId;
          swarmRefreshTimerRef.current = setTimeout(() => {
            swarmRefreshTimerRef.current = null;
            if (active) void loadSwarmById(targetSwarmId);
          }, 250);
        }
      } else if (isTerminal || payload.status === "analyzing") {
        void loadConversations();
      }
    });

    const unlistenSkillProposalsPromise = listen<string>("skill-proposals-updated", () => {
      if (!active) return;
      const curSwarmId = activeSwarmIdRef.current;
      if (curSwarmId) {
        void loadSwarmById(curSwarmId);
      }
    });

    const unlistenToolsPromise = listen<SyncToolsReport>("tools-synced", (ev) => {
      if (!active) return;
      setToolsSyncVersion((v) => v + 1);
      if (ev.payload?.totalTools !== undefined && Array.isArray(ev.payload?.serversSynced)) {
        setInfoMsg(
          `Đã đồng bộ ${ev.payload.totalTools} MCP tools (${ev.payload.serversSynced.length} servers).`,
        );
      }
    });

    const unlistenToolsIndexPromise = listen<ToolsIndexUpdatedEvent>("tools-index-updated", () => {
      if (!active) return;
      setToolsSyncVersion((v) => v + 1);
      setOptimizationsVersion((v) => v + 1);
    });

    const unlistenSettingsPromise = listen<SetupStateDto>("settings-updated", (ev) => {
      if (!active) return;
      if (ev.payload) {
        setSettings(ev.payload);
      }
      setGatewayVersion((v) => v + 1);
      api
        .getLlmGatewayStatus()
        .then((gw) => {
          if (!active) return;
          setGatewayStatus(gw);
          setActiveRouteId(gw.activeRouteId ?? gw.activeProvider);
        })
        .catch((err) => {
          reportNonFatalError("CopilotChat.refreshGatewayOnFallback", err);
        });
    });

    const unlistenStreamPromise = listen<AgentStreamEvent>("agent://stream", (ev) => {
      if (!active) return;
      const payload = ev.payload;
      if (!payload) return;

      if (payload.kind === "tokenUsage") {
        setLastTokenEvent({
          tokenIn: payload.tokenIn,
          tokenOut: payload.tokenOut,
          totalTokens: payload.totalTokens,
          costUsd: payload.costUsd,
          provider: payload.provider,
          model: payload.model,
          routeId: payload.routeId,
          effectiveProvider: payload.effectiveProvider,
          effectiveModel: payload.effectiveModel,
          requestedRoute: payload.requestedRoute,
          fallbackUsed: payload.fallbackUsed,
          fallbackReason: payload.fallbackReason,
          timestamp: payload.timestamp,
        });
      }

      if (payload.kind === "optimizationSuggested") {
        setOptimizationsVersion((v) => v + 1);
        const curId = activeConvRef.current;
        if (!curId || payload.jobId === curId) {
          setInlineOptimizations((prev) => {
            const nextItem: InlineOptimizationCard = {
              proposalId: payload.proposalId,
              jobId: payload.jobId,
              targetToolFullName: payload.targetToolFullName,
              humanReadableSummary: payload.humanReadableSummary,
              proposedTags: payload.proposedTags,
              confidence: payload.confidence,
              timestamp: payload.timestamp,
            };
            const idx = prev.findIndex((x) => x.proposalId === payload.proposalId);
            if (idx >= 0) {
              const copy = [...prev];
              copy[idx] = nextItem;
              return copy;
            }
            return [...prev, nextItem];
          });
        }
        return;
      }

      const curId = activeConvRef.current;
      if (!curId || payload.jobId !== curId) {
        if (payload.kind === "statusChanged") {
          void loadConversations();
          void loadCheckpoints();
        }
        return;
      }

      switch (payload.kind) {
        case "thoughtDelta": {
          if (payload.role !== "assistant" || !payload.delta) {
            break;
          }
          lastStreamDeltaAtRef.current = Date.now();
          const key = `${payload.messageIndex}:${payload.role}`;
          const existing = pendingThoughtDeltasRef.current.get(key);
          if (existing) {
            existing.delta += payload.delta;
            existing.timestamp = payload.timestamp;
          } else {
            pendingThoughtDeltasRef.current.set(key, {
              messageIndex: payload.messageIndex,
              role: payload.role,
              delta: payload.delta,
              timestamp: payload.timestamp,
            });
          }
          if (thoughtRafRef.current === null) {
            thoughtRafRef.current = requestAnimationFrame(flushPendingThoughtDeltas);
          }
          break;
        }
        case "thought": {
          if (payload.role !== "assistant" || isSyntheticRetryPrompt(payload.content)) {
            break;
          }
          const key = `${payload.messageIndex}:${payload.role}`;
          pendingThoughtDeltasRef.current.delete(key);
          setStreamingThoughts((prev) => {
            const idx = prev.findIndex((t) => t.key === key);
            const item: StreamingThought = {
              key,
              messageIndex: payload.messageIndex,
              role: payload.role,
              content: payload.content,
              timestamp: payload.timestamp,
            };
            if (idx >= 0) {
              const copy = [...prev];
              copy[idx] = item;
              return copy;
            }
            return [...prev, item];
          });
          break;
        }
        case "planCommitted": {
          setStreamPlan(payload.plan);
          setStreamStepIndex(payload.stepIndex);
          break;
        }
        case "toolCall": {
          setLiveToolCalls((prev) =>
            appendCappedLiveToolCall(prev, {
              id: `${payload.stepNo}:${payload.toolName}:${payload.phase}`,
              stepNo: payload.stepNo,
              toolName: payload.toolName,
              phase: payload.phase,
              status: payload.status,
              latencyMs: payload.latencyMs,
              resultSummary: payload.resultSummary,
              timestamp: payload.timestamp,
            }),
          );
          setStreamActiveTools((prev) =>
            prev.includes(payload.toolName) ? prev : [...prev, payload.toolName],
          );
          break;
        }
        case "tokenUsage": {
          setLiveTokens((prev) => ({
            tokenIn: Math.max(prev.tokenIn, payload.tokenIn),
            tokenOut: Math.max(prev.tokenOut, payload.tokenOut),
            totalTokens: Math.max(prev.totalTokens, payload.totalTokens),
            costUsd: Math.max(prev.costUsd, payload.costUsd),
          }));
          break;
        }
        case "checkpointProgress": {
          setStreamStepIndex(payload.stepIndex);
          setStreamActiveTools(payload.activeTools);
          setStreamTempFiles(payload.tempFiles);
          setStreamHasHandoff(payload.hasHandoff);
          void loadCheckpoints();
          break;
        }
        case "requireApproval": {
          if (approvedApprovalIdRef.current === payload.approvalId) {
            break;
          }
          approvedApprovalIdRef.current = null;
          const pending: PendingApprovalDto = {
            approval: {
              id: payload.approvalId,
              job_id: payload.jobId,
              step_id: payload.stepId,
              tool_name: payload.toolName,
              args_json: payload.argsJson,
              summary: payload.summary,
              decision: "pending",
              reviewer_note: null,
              created_at: payload.timestamp,
              decided_at: null,
            },
            approvalKind: payload.approvalKind,
            isDestructive: payload.isDestructive,
            snapshots: payload.snapshots,
          };
          dismissedApprovalIdRef.current = null;
          setLiveApproval(pending);
          setHitlModalOpen(true);
          void loadSession(payload.jobId);
          break;
        }
        case "routeFallback": {
          setRouteFallbackAlert({
            jobId: payload.jobId,
            fromRouteId: payload.fromRouteId,
            fromModel: payload.fromModel,
            toRouteId: payload.toRouteId,
            toModel: payload.toModel,
            reason: payload.reason,
            circuitOpened: payload.circuitOpened,
            latencyMs: payload.latencyMs,
            timestamp: payload.timestamp,
          });
          break;
        }
        case "statusChanged": {
          if (payload.status === "failed" && payload.error) {
            setStreamError(payload.error);
          } else if (RUNNING_STATUSES.has(payload.status) || payload.status === "completed") {
            setStreamError(null);
          }
          if (payload.status === "executing") {
            setLiveApproval(null);
            setHitlModalOpen(false);
          }
          setDetail((prev) =>
            prev && prev.job.id === payload.jobId
              ? {
                  ...prev,
                  job: {
                    ...prev.job,
                    status: payload.status as Job["status"],
                    last_error:
                      payload.status === "failed"
                        ? (payload.error ?? prev.job.last_error)
                        : RUNNING_STATUSES.has(payload.status) || payload.status === "completed"
                          ? null
                          : (payload.error ?? prev.job.last_error),
                  },
                }
              : prev,
          );
          if (!RUNNING_STATUSES.has(payload.status)) {
            clearPendingThoughtDeltas();
            setStreamingThoughts([]);
            lastStreamDeltaAtRef.current = 0;
          }
          refreshAfterJobUpdate(payload.jobId, payload.status, true);
          break;
        }
      }
    });

    return () => {
      active = false;
      clearPendingThoughtDeltas();
      if (swarmRefreshTimerRef.current) {
        clearTimeout(swarmRefreshTimerRef.current);
        swarmRefreshTimerRef.current = null;
      }
      void unlistenJobPromise.then((u) => u());
      void unlistenSwarmPromise.then((u) => u());
      void unlistenSkillProposalsPromise.then((u) => u());
      void unlistenToolsPromise.then((u) => u());
      void unlistenToolsIndexPromise.then((u) => u());
      void unlistenSettingsPromise.then((u) => u());
      void unlistenStreamPromise.then((u) => u());
      void unlistenResearchProgressPromise.then((u) => u());
      void unlistenKbUpdatedPromise.then((u) => u());
      void unlistenRouteFallbackPromise.then((u) => u());
      void unlistenWebStatusPromise.then((u) => u());
      void unlistenWebAttentionPromise.then((u) => u());
    };
  }, [
    clearPendingThoughtDeltas,
    flushPendingThoughtDeltas,
    loadCheckpoints,
    loadConversations,
    loadSession,
    loadSwarmById,
    refreshAfterJobUpdate,
  ]);

  const isRunning = Boolean(
    detail && detail.job.id === activeConversationId && RUNNING_STATUSES.has(detail.job.status),
  );

  // Reset per-session streaming overlays and load full SessionHistoryDto when activeConversationId changes
  useEffect(() => {
    if (activeConversationId && justCreatedConvRef.current === activeConversationId) {
      justCreatedConvRef.current = null;
      return;
    }
    setError(null);
    setStreamError(null);
    clearPendingThoughtDeltas();
    setStreamingThoughts([]);
    setOptimisticUserMsg(null);
    prevMsgCountRef.current = 0;
    isNearBottomRef.current = true;
    forceScrollBottomRef.current = true;
    lastStreamDeltaAtRef.current = 0;
    setLiveToolCalls([]);
    setStreamPlan(null);
    setStreamStepIndex(0);
    setStreamActiveTools([]);
    setStreamTempFiles([]);
    setStreamHasHandoff(false);
    setLiveApproval(null);
    setHitlModalOpen(false);
    setPendingClarification(null);
    setDismissedClarificationId(null);
    setLastTokenEvent(null);
    setSavedResearchDocIds({});
    setManuallyClosedSig(null);
    setLastAutoOpenedSig(null);
    setSelectedArtifactPath(null);
    setBubbleOpen(false);
    setResearchProgress(null);
    setLiveResearchSources([]);
    dismissedApprovalIdRef.current = null;
    approvedApprovalIdRef.current = null;
    setInlineOptimizations((prev) =>
      activeConversationId ? prev.filter((c) => c.jobId === activeConversationId) : [],
    );

    if (!activeConversationId) {
      activeSwarmIdRef.current = null;
      setActiveSwarmDetail(null);
      setSessionHistory(null);
      setDetail(null);
      setLiveTokens({ tokenIn: 0, tokenOut: 0, totalTokens: 0, costUsd: 0 });
      return;
    }
    let cancelled = false;
    void loadSession(activeConversationId).catch((e) => {
      if (!cancelled) setError(String(e));
    });
    void loadSwarmForJob(activeConversationId);
    return () => {
      cancelled = true;
    };
  }, [activeConversationId, loadSession, loadSwarmForJob]);

  const isSwarmActive = Boolean(
    activeSwarmDetail && ACTIVE_SWARM_STATUSES.has(activeSwarmDetail.run.status),
  );

  // Live fallback poll while an inline Swarm run is active; suppressed while events are flowing
  useEffect(() => {
    if (!activeSwarmDetail || !isSwarmActive) return;
    const swarmId = activeSwarmDetail.run.id;
    const timer = setInterval(() => {
      if (Date.now() - lastSwarmEventAtRef.current < 2500) {
        return;
      }
      void loadSwarmById(swarmId);
    }, 1500);
    return () => clearInterval(timer);
  }, [activeSwarmDetail, isSwarmActive, loadSwarmById]);

  // Light fallback poll while running; suppressed while live thoughtDelta chunks are flowing
  useEffect(() => {
    if (!activeConversationId || !isRunning) return;
    const timer = setInterval(() => {
      if (Date.now() - lastStreamDeltaAtRef.current < 4000) {
        return;
      }
      void loadSession(activeConversationId);
    }, 1800);
    return () => {
      clearInterval(timer);
    };
  }, [activeConversationId, isRunning, loadSession]);

  // Keep inline optimization suggestion cards synchronized with backend pending proposals
  useEffect(() => {
    let cancelled = false;
    api
      .listImprovementProposals("pending")
      .then((res) => {
        if (cancelled) return;
        const pendingIds = new Set(res.proposals.map((p) => p.proposalId));
        if (!activeConversationId) {
          setInlineOptimizations((prev) => prev.filter((c) => pendingIds.has(c.proposalId)));
          return;
        }
        const forActive: InlineOptimizationCard[] = res.proposals
          .filter((p) => p.jobId === activeConversationId)
          .map((p) => ({
            proposalId: p.proposalId,
            jobId: p.jobId ?? activeConversationId,
            targetToolFullName: p.targetToolFullName,
            humanReadableSummary: p.humanReadableSummary,
            proposedTags: p.proposedTags,
            confidence: p.confidence,
            timestamp: p.createdAt,
          }));
        setInlineOptimizations(forActive);
      })
      .catch((err) => {
        reportNonFatalError("CopilotChat.loadInlineOptimizations", err);
      });
    return () => {
      cancelled = true;
    };
  }, [activeConversationId, optimizationsVersion]);

  const chatLogMessages = useMemo(() => {
    const parsedJsonMessages: Array<{
      id: string;
      role: "user" | "assistant";
      content: string;
      toolName: string | null;
    }> = [];
    if (detail?.job.messages_json) {
      try {
        const parsed = JSON.parse(detail.job.messages_json) as ChatMessageItem[];
        parsed.forEach((m, idx) => {
          if (
            (m.role === "user" || m.role === "assistant") &&
            m.content.trim().length > 0 &&
            !(m.role === "user" && isSyntheticRetryPrompt(m.content))
          ) {
            parsedJsonMessages.push({
              id: `msg-${idx}`,
              role: m.role as "user" | "assistant",
              content: m.content,
              toolName: m.tool_name ?? null,
            });
          }
        });
      } catch (err) {
        reportNonFatalError("CopilotChat.parseMessagesJson", err);
      }
    }

    const logs: ChatLogEntry[] = sessionHistory?.chatLogs ?? [];
    let items: ChatDisplayMessage[];

    if (logs.length > 0) {
      // Strictly sort by monotonic auto-increment id so older messages always stay on top
      // and newer messages always append at the bottom even if turn_no resets after compaction/retry.
      items = [...logs]
        .sort((a, b) => a.id - b.id)
        .filter(
          (l) =>
            (l.role === "user" || l.role === "assistant") &&
            l.content.trim().length > 0 &&
            !(l.role === "user" && isSyntheticRetryPrompt(l.content)) &&
            !(l.role === "assistant" && isInternalToolCallLog(l.content)),
        )
        .map((l) => ({
          id: `log-${l.id}`,
          role: l.role as "user" | "assistant",
          content: l.content,
          toolName: l.tool_name,
          effectiveProvider: l.effective_provider ?? null,
          effectiveModel: l.effective_model ?? null,
          requestedRoute: l.requested_route ?? null,
          fallbackReason: l.fallback_reason ?? null,
        }));

      // If the user just sent a follow-up message, messages_json already has it before
      // agent-harness asynchronously appends it to chat_logs; append it at the bottom now
      // so the streaming assistant response never appears above or without the user turn.
      const lastJsonMsg = parsedJsonMessages[parsedJsonMessages.length - 1];
      if (lastJsonMsg && lastJsonMsg.role === "user") {
        const lastLogItem = items[items.length - 1];
        const lastJsonNorm = normalizeMessageForDedupe(lastJsonMsg.content);
        const alreadyTrailing =
          lastLogItem?.role === "user" &&
          normalizeMessageForDedupe(lastLogItem.content) === lastJsonNorm;
        if (!alreadyTrailing && lastJsonNorm.length > 0) {
          items.push({
            id: `pending-${lastJsonMsg.id}`,
            role: "user",
            content: lastJsonMsg.content,
            toolName: null,
          });
        }
      }
    } else {
      items = [...parsedJsonMessages];
    }

    if (
      optimisticUserMsg &&
      optimisticUserMsg.conversationId === activeConversationId &&
      optimisticUserMsg.content.trim().length > 0
    ) {
      const optNorm = normalizeMessageForDedupe(optimisticUserMsg.content);
      const lastItem = items[items.length - 1];
      const alreadyAtEnd =
        lastItem?.role === "user" &&
        normalizeMessageForDedupe(lastItem.content) === optNorm;
      if (!alreadyAtEnd) {
        items.push({
          id: "optimistic-user-msg",
          role: "user",
          content: optimisticUserMsg.content,
          toolName: null,
        });
      }
    }

    return items;
  }, [sessionHistory?.chatLogs, detail?.job.messages_json, optimisticUserMsg, activeConversationId]);

  const visibleStreamingThoughts = useMemo(() => {
    if (streamingThoughts.length === 0) return [];
    const existingAssistantTexts = chatLogMessages
      .filter((m) => m.role === "assistant")
      .map((m) => m.content);
    return [...streamingThoughts]
      .sort(
        (a, b) =>
          a.messageIndex - b.messageIndex || a.timestamp.localeCompare(b.timestamp),
      )
      .filter((th) => {
        if (th.role !== "assistant") return false;
        const trimmed = th.content.trim();
        if (!trimmed || isSyntheticRetryPrompt(trimmed)) return false;
        return !existingAssistantTexts.some((persisted) =>
          assistantTextMatches(persisted, trimmed),
        );
      });
  }, [streamingThoughts, chatLogMessages]);

  const streamingContentLen = useMemo(
    () => visibleStreamingThoughts.reduce((sum, th) => sum + th.content.length, 0),
    [visibleStreamingThoughts],
  );

  // Auto-scroll when messages arrive or streaming response grows while near bottom
  useEffect(() => {
    const totalCount = chatLogMessages.length + visibleStreamingThoughts.length;
    const box = messagesBoxRef.current;
    const countIncreased = totalCount > prevMsgCountRef.current;
    if (box && (forceScrollBottomRef.current || countIncreased || isNearBottomRef.current)) {
      const isStreamingDeltaGrowth =
        streamingContentLen > 0 && !countIncreased && !forceScrollBottomRef.current;
      if (isStreamingDeltaGrowth) {
        box.scrollTop = box.scrollHeight;
      } else {
        box.scrollTo({ top: box.scrollHeight, behavior: "smooth" });
      }
      forceScrollBottomRef.current = false;
    }
    prevMsgCountRef.current = totalCount;
  }, [
    chatLogMessages.length,
    visibleStreamingThoughts.length,
    streamingContentLen,
    detail?.job.status,
    activeConversationId,
  ]);

  const handleNewConversation = () => {
    justCreatedConvRef.current = null;
    activeConvRef.current = null;
    activeSwarmIdRef.current = null;
    approvedApprovalIdRef.current = null;
    onSelectConversation(null);
    setActiveSwarmDetail(null);
    setSessionHistory(null);
    setDetail(null);
    setAttachedInputPath(null);
    setInfoMsg(null);
    setError(null);
    setStreamError(null);
    clearPendingThoughtDeltas();
    setStreamingThoughts([]);
    setOptimisticUserMsg(null);
    prevMsgCountRef.current = 0;
    isNearBottomRef.current = true;
    forceScrollBottomRef.current = true;
    lastStreamDeltaAtRef.current = 0;
    setLiveToolCalls([]);
    setInlineOptimizations([]);
    setResearchProgress(null);
    setLiveResearchSources([]);
  };

  const handleAttachFile = async () => {
    const selected = await open({ multiple: false });
    if (typeof selected === "string") {
      setAttachedInputPath(selected);
    }
  };

  const handleChangeWorkspaceDir = async () => {
    const selected = await open({ directory: true, multiple: false });
    if (typeof selected !== "string") return;
    setError(null);
    setInfoMsg(null);
    try {
      const cur = settings ?? (await api.getSettings());
      const updated = await api.saveSettings({
        provider: cur.providerMode,
        baseUrl: cur.baseUrl,
        model: cur.model,
        pollSecs: cur.pollSecs,
        workspacesDir: selected,
      });
      setSettings(updated);
      setInfoMsg(`Đã đổi thư mục Workspace mặc định sang: ${updated.workspacesDir}`);
    } catch (e) {
      setError(String(e));
    }
  };

  const isWaitingApproval = detail?.job.status === "waiting_approval";
  const isAwaitingInput = detail?.job.status === "awaiting_input";

  useEffect(() => {
    const jobId = detail?.job.id ?? null;
    if (!jobId || !isAwaitingInput) {
      setPendingClarification(null);
      return;
    }
    let cancelled = false;
    api
      .getPendingClarification(jobId)
      .then((rec) => {
        if (!cancelled) {
          setPendingClarification(rec);
        }
      })
      .catch(() => {
        if (!cancelled) {
          setPendingClarification(null);
        }
      });
    return () => {
      cancelled = true;
    };
  }, [detail?.job.id, isAwaitingInput]);

  const handleSend = async () => {
    const text = input.trim();
    if (!text || isWaitingApproval) return;
    setSending(true);
    setError(null);
    setStreamError(null);
    setInfoMsg(null);
    try {
      if (swarmMode) {
        if (isSwarmActive || isRunning) {
          return;
        }
        const run = await api.startSwarm({
          prompt: text,
          conversationId: activeConversationId ?? undefined,
          inputPath: attachedInputPath ?? undefined,
          maxReworkRounds: 2,
        });
        setInput("");
        setAttachedInputPath(null);
        setLastSwarmId(run.id);
        activeSwarmIdRef.current = run.id;
        if (activeConvRef.current !== run.jobId) {
          justCreatedConvRef.current = run.jobId;
        }
        activeConvRef.current = run.jobId;
        onSelectConversation(run.jobId);
        await Promise.all([
          loadSession(run.jobId),
          loadSwarmById(run.id),
          loadConversations(),
        ]);
        setInfoMsg(
          `Đã khởi chạy Swarm "${run.goal || text}" — kết quả từng Agent đang được trả trực tiếp vào khung chat.`,
        );
        return;
      }

      clearPendingThoughtDeltas();
      setStreamingThoughts([]);
      setOptimisticUserMsg({ conversationId: activeConversationId, content: text });
      isNearBottomRef.current = true;
      forceScrollBottomRef.current = true;

      if (!activeConversationId) {
        setLiveToolCalls([]);
        setStreamPlan(null);
        setStreamStepIndex(0);
        setStreamActiveTools([]);
        setStreamTempFiles([]);
        setStreamHasHandoff(false);
        setLiveApproval(null);
        setHitlModalOpen(false);
        setResearchProgress(null);
        setLiveResearchSources([]);
        dismissedApprovalIdRef.current = null;
        approvedApprovalIdRef.current = null;
      }

      lastStreamDeltaAtRef.current = 0;
      const resp = await api.sendMessage(
        text,
        activeConversationId ?? undefined,
        attachedInputPath ?? undefined,
        activeRouteId ?? undefined,
      );
      setInput("");
      setAttachedInputPath(null);
      setOptimisticUserMsg({ conversationId: resp.jobId, content: text });
      if (activeConvRef.current !== resp.jobId) {
        justCreatedConvRef.current = resp.jobId;
      }
      activeConvRef.current = resp.jobId;
      onSelectConversation(resp.jobId);
      lastRefreshTriggerRef.current = { sig: `${resp.jobId}:${resp.status}`, at: Date.now() };
      await Promise.all([
        loadSession(resp.jobId),
        loadConversations(),
        loadCheckpoints(),
      ]);
      setOptimisticUserMsg(null);
    } catch (e) {
      setOptimisticUserMsg(null);
      setError(String(e));
    } finally {
      setSending(false);
    }
  };

  const handleCancelActiveSwarm = useCallback(
    async (swarmId: string) => {
      setSwarmCancelling(true);
      setError(null);
      try {
        await api.cancelSwarm(swarmId);
        await loadSwarmById(swarmId);
        if (activeConvRef.current) {
          await loadSession(activeConvRef.current);
        }
        await loadConversations();
        setInfoMsg("Đã dừng phiên Swarm.");
      } catch (e) {
        setError(String(e));
      } finally {
        setSwarmCancelling(false);
      }
    },
    [loadConversations, loadSession, loadSwarmById],
  );

  const handleCancelActiveSwarmClick = useCallback(
    (sid: string) => {
      void handleCancelActiveSwarm(sid);
    },
    [handleCancelActiveSwarm],
  );

  const handleApproveSkillProposal = async (proposalId: string) => {
    setSkillProposalBusyId(proposalId);
    setError(null);
    try {
      const updatedSkill = await api.applySkillProposal(proposalId);
      if (activeSwarmIdRef.current) {
        await loadSwarmById(activeSwarmIdRef.current);
      }
      setInfoMsg(
        `Đã đồng ý và áp dụng cải tiến cho Skill "${updatedSkill.frontmatter.name || updatedSkill.id}".`,
      );
    } catch (e) {
      setError(String(e));
    } finally {
      setSkillProposalBusyId(null);
    }
  };

  const handleRejectSkillProposal = async (proposalId: string) => {
    setSkillProposalBusyId(proposalId);
    setError(null);
    try {
      await api.dismissSkillProposal(proposalId);
      if (activeSwarmIdRef.current) {
        await loadSwarmById(activeSwarmIdRef.current);
      }
      setInfoMsg("Đã từ chối đề xuất cải tiến Skill.");
    } catch (e) {
      setError(String(e));
    } finally {
      setSkillProposalBusyId(null);
    }
  };

  const handleSaveEditSkillProposal = async (
    proposalId: string,
    proposedContent: string,
    title?: string,
    andApprove = false,
  ) => {
    setSkillProposalBusyId(proposalId);
    setError(null);
    try {
      const updatedProposal = await api.updateSkillProposal(proposalId, proposedContent, title);
      if (andApprove) {
        const updatedSkill = await api.applySkillProposal(proposalId);
        setInfoMsg(
          `Đã lưu chỉnh sửa và áp dụng cải tiến cho Skill "${updatedSkill.frontmatter.name || updatedSkill.id}".`,
        );
      } else {
        setInfoMsg(`Đã lưu chỉnh sửa cho đề xuất "${updatedProposal.title}".`);
      }
      if (activeSwarmIdRef.current) {
        await loadSwarmById(activeSwarmIdRef.current);
      }
    } catch (e) {
      setError(String(e));
      throw e;
    } finally {
      setSkillProposalBusyId(null);
    }
  };

  const handleRetryFailedJob = async () => {
    if (!detail || retrying || isRunning) return;
    setRetrying(true);
    setError(null);
    setStreamError(null);
    setInfoMsg(null);
    setStreamingThoughts([]);
    try {
      await api.retryJob(detail.job.id);
      setDetail((prev) =>
        prev && prev.job.id === detail.job.id
          ? {
              ...prev,
              job: {
                ...prev.job,
                status: "queued",
                last_error: null,
              },
            }
          : prev,
      );
      await loadSession(detail.job.id);
      await loadConversations();
      await loadCheckpoints();
    } catch (e) {
      setError(String(e));
    } finally {
      setRetrying(false);
    }
  };

  const handleApproveGate = async () => {
    if (!detail || gateBusy) return;
    setGateBusy(true);
    setError(null);
    setStreamError(null);
    setInfoMsg(null);
    try {
      const approvedId = effectivePendingApproval?.approval.id ?? null;
      const job = await api.approveDestructiveAction(
        detail.job.id,
        gateNote.trim() ? gateNote.trim() : undefined,
      );
      approvedApprovalIdRef.current = approvedId;
      setGateNote("");
      setHitlModalOpen(false);
      setLiveApproval(null);
      setDetail((prev) =>
        prev && prev.job.id === job.id
          ? {
              ...prev,
              job: {
                ...prev.job,
                status: job.status,
              },
            }
          : prev,
      );
      await loadConversations();
      await loadCheckpoints();
    } catch (e) {
      setError(String(e));
    } finally {
      setGateBusy(false);
    }
  };

  const handleRejectGate = async () => {
    if (!detail || gateBusy) return;
    setGateBusy(true);
    setError(null);
    setInfoMsg(null);
    try {
      const res = await api.rollbackSnapshot(
        detail.job.id,
        true,
        gateNote.trim() ? gateNote.trim() : undefined,
      );
      setGateNote("");
      setHitlModalOpen(false);
      await loadSession(detail.job.id);
      await loadConversations();
      await loadCheckpoints();
      setInfoMsg(
        res.restoredFiles.length > 0
          ? `Đã từ chối thao tác và hoàn tác ${res.restoredFiles.length} tệp từ snapshot.`
          : "Đã từ chối thao tác và hoàn tác trạng thái trước Gate.",
      );
    } catch (e) {
      setError(String(e));
    } finally {
      setGateBusy(false);
    }
  };

  const handleManualRollbackSnapshots = async () => {
    if (!detail || rollingBack) return;
    setRollingBack(true);
    setError(null);
    setInfoMsg(null);
    try {
      const res = await api.rollbackSnapshot(detail.job.id, isWaitingApproval);
      await loadSession(detail.job.id);
      await loadConversations();
      await loadCheckpoints();
      setInfoMsg(
        res.restoredFiles.length > 0
          ? `Đã rollback ${res.restoredFiles.length} tệp: ${res.restoredFiles.join(", ")}`
          : `Rollback hoàn tất (${res.status}).`,
      );
    } catch (e) {
      setError(String(e));
    } finally {
      setRollingBack(false);
    }
  };

  const handleResumeCheckpoint = async (jobId: string) => {
    if (resumingCheckpointId) return;
    setResumingCheckpointId(jobId);
    setError(null);
    setStreamError(null);
    setInfoMsg(null);
    try {
      const job = await api.resumeTaskCheckpoint(jobId);
      if (activeConvRef.current !== job.id) {
        justCreatedConvRef.current = job.id;
      }
      activeConvRef.current = job.id;
      onSelectConversation(job.id);
      await loadSession(job.id);
      await loadConversations();
      await loadCheckpoints();
      setInfoMsg(`Đã khôi phục checkpoint cho phiên ${job.id.slice(0, 8)} (${job.status}).`);
    } catch (e) {
      setError(String(e));
    } finally {
      setResumingCheckpointId(null);
    }
  };

  const handleApproveInlineOptimization = async (proposalId: string) => {
    if (optBusyId) return;
    setOptBusyId(proposalId);
    setError(null);
    try {
      const report = await api.approveImprovementProposal(proposalId);
      const tagsNote =
        report.addedTags.length > 0
          ? ` (+${report.addedTags.join(", ")})`
          : "";
      setInfoMsg(
        `Đã áp dụng tự tối ưu${tagsNote} và làm mới chỉ mục ${report.totalToolsReindexed} công cụ.`,
      );
      setInlineOptimizations((prev) => prev.filter((c) => c.proposalId !== proposalId));
      setOptimizationsVersion((v) => v + 1);
      setToolsSyncVersion((v) => v + 1);
    } catch (e) {
      setError(String(e));
    } finally {
      setOptBusyId(null);
    }
  };

  const handleDismissInlineOptimization = async (proposalId: string) => {
    if (optBusyId) return;
    setOptBusyId(proposalId);
    setError(null);
    try {
      await api.rejectImprovementProposal(proposalId);
      setInlineOptimizations((prev) => prev.filter((c) => c.proposalId !== proposalId));
      setOptimizationsVersion((v) => v + 1);
    } catch (e) {
      setError(String(e));
    } finally {
      setOptBusyId(null);
    }
  };

  const handleSaveAsFlow = async () => {
    if (!detail) return;
    setError(null);
    try {
      const flow = await api.convertJobToFlow(detail.job.id);
      if (onOpenFlow) {
        onOpenFlow(flow.id);
      }
    } catch (e) {
      setError(String(e));
    }
  };

  const handleStartRename = (conv: ConversationSummaryDto, e: React.MouseEvent) => {
    e.stopPropagation();
    setRenamingId(conv.id);
    setRenameText(conv.title);
  };

  const handleSubmitRename = async (jobId: string) => {
    const trimmed = renameText.trim();
    if (!trimmed) {
      setRenamingId(null);
      return;
    }
    try {
      await api.renameConversation(jobId, trimmed);
      setRenamingId(null);
      await loadConversations();
      if (activeConversationId === jobId) {
        await loadSession(jobId);
      }
    } catch (e) {
      setError(String(e));
    }
  };

  const handleDeleteConversation = async (jobId: string, e: React.MouseEvent) => {
    e.stopPropagation();
    const confirmed = await confirmAction(
      "Bạn có chắc chắn muốn xóa cuộc hội thoại này không? Hành động này không thể hoàn tác.",
    );
    if (!confirmed) return;
    setError(null);
    try {
      await api.deleteConversation(jobId);
      setChatLogCounts((prev) => {
        if (!(jobId in prev)) return prev;
        const next = { ...prev };
        delete next[jobId];
        return next;
      });
      if (activeConversationId === jobId) {
        onSelectConversation(null);
        setSessionHistory(null);
        setDetail(null);
      }
      await loadConversations();
      await loadCheckpoints();
    } catch (e) {
      setError(String(e));
    }
  };

  const artifacts: ArtifactDto[] = useMemo(() => {
    if (detail?.artifacts && detail.artifacts.length > 0) {
      return detail.artifacts;
    }
    return fallbackArtifactsFromSnapshots(detail?.snapshots, detail?.job.id ?? null);
  }, [detail]);

  const artifactsSig = useMemo(
    () =>
      `${detail?.job.id ?? ""}:${artifacts.map((a) => `${a.filePath}@${a.modifiedAt}`).join("|")}`,
    [detail?.job.id, artifacts],
  );

  useEffect(() => {
    if (focusedArtifactPath) {
      setSelectedArtifactPath(focusedArtifactPath);
      setBubbleOpen(true);
      onClearFocusedArtifact?.();
    }
  }, [focusedArtifactPath, onClearFocusedArtifact]);

  useEffect(() => {
    if (artifacts.length === 0) {
      setBubbleOpen(false);
      setSelectedArtifactPath(null);
      return;
    }
    if (!selectedArtifactPath || !artifacts.some((a) => a.filePath === selectedArtifactPath)) {
      setSelectedArtifactPath(artifacts[0].filePath);
    }
    if (
      detail?.job.status !== "waiting_approval" &&
      artifactsSig !== lastAutoOpenedSig &&
      artifactsSig !== manuallyClosedSig
    ) {
      setBubbleOpen(true);
      setLastAutoOpenedSig(artifactsSig);
    }
  }, [
    artifacts,
    artifactsSig,
    detail?.job.status,
    selectedArtifactPath,
    lastAutoOpenedSig,
    manuallyClosedSig,
  ]);

  const handleOpenArtifactBubble = (filePath?: string) => {
    if (filePath) {
      setSelectedArtifactPath(filePath);
    } else if (!selectedArtifactPath && artifacts[0]) {
      setSelectedArtifactPath(artifacts[0].filePath);
    }
    setManuallyClosedSig(null);
    setBubbleOpen(true);
  };

  const handleCloseArtifactBubble = useCallback(() => {
    setManuallyClosedSig(artifactsSig);
    setBubbleOpen(false);
  }, [artifactsSig]);

  const handleEditArtifactFromBubble = useCallback(
    async (artifact: ArtifactDto, instruction: string) => {
      setError(null);
      setStreamError(null);
      setInfoMsg(null);
      const jobId = await api.editArtifactWithEaa(
        artifact.filePath,
        instruction,
        activeConversationId ?? undefined,
      );
      if (activeConvRef.current !== jobId) {
        justCreatedConvRef.current = jobId;
      }
      activeConvRef.current = jobId;
      onSelectConversation(jobId);
      setSelectedArtifactPath(artifact.filePath);
      setManuallyClosedSig(null);
      setBubbleOpen(true);
      await loadSession(jobId);
      await loadConversations();
    },
    [activeConversationId, loadConversations, loadSession, onSelectConversation],
  );

  const filteredConversations = useMemo(() => {
    const q = searchQuery.trim().toLowerCase();
    if (!q) return conversations;
    return conversations.filter(
      (c) => c.title.toLowerCase().includes(q) || c.lastMessage.toLowerCase().includes(q),
    );
  }, [conversations, searchQuery]);

  const pendingApprovals = useMemo(
    () => (detail?.approvals ?? []).filter((a) => a.decision === "pending"),
    [detail?.approvals],
  );

  const effectivePendingApproval: PendingApprovalDto | null = useMemo(() => {
    if (liveApproval) return liveApproval;
    if (sessionHistory?.pendingApproval) return sessionHistory.pendingApproval;
    const first = pendingApprovals[0];
    if (!first || !detail) return null;
    return {
      approval: first,
      approvalKind:
        first.tool_name === "request_user_checkpoint" ? "intermediate_checkpoint" : undefined,
      isDestructive: first.tool_name !== "request_user_checkpoint",
      snapshots: detail.snapshots ?? [],
    };
  }, [liveApproval, sessionHistory?.pendingApproval, pendingApprovals, detail]);

  const parsedLatestCheckpoint = useMemo(
    () => parseCheckpointRecord(sessionHistory?.latestCheckpoint),
    [sessionHistory?.latestCheckpoint],
  );

  const effectivePlan = streamPlan ?? parsedLatestCheckpoint.plan;
  const effectiveStepIndex = Math.max(
    streamStepIndex,
    parsedLatestCheckpoint.stepIndex,
  );
  const effectiveActiveTools = useMemo(() => {
    const set = new Set<string>([
      ...streamActiveTools,
      ...parsedLatestCheckpoint.activeSessionTools,
      ...(detail?.steps ?? []).map((s) => s.tool_name).filter((t): t is string => Boolean(t)),
    ]);
    return Array.from(set);
  }, [streamActiveTools, parsedLatestCheckpoint.activeSessionTools, detail?.steps]);

  const effectiveToolCalls: LiveToolCallItem[] = useMemo(() => {
    if (liveToolCalls.length > 0) return liveToolCalls;
    return (detail?.steps ?? [])
      .filter((s) => Boolean(s.tool_name))
      .map((s) => ({
        id: s.id,
        stepNo: s.step_no,
        toolName: s.tool_name ?? s.phase,
        phase: s.phase,
        status: s.status,
        latencyMs: s.latency_ms,
        resultSummary: s.result_ref,
        timestamp: s.created_at,
      }));
  }, [liveToolCalls, detail?.steps]);

  const activeToolBadges = useMemo(
    () =>
      liveToolCalls.filter(
        (c) => c.status === "running" || c.status === "started" || c.status === "pending",
      ),
    [liveToolCalls],
  );

  const detailTotalIn = Math.max(detail?.job.token_in ?? 0, liveTokens.tokenIn);
  const detailTotalOut = Math.max(detail?.job.token_out ?? 0, liveTokens.tokenOut);
  const detailTotalTokens = Math.max(
    detail ? (detail.totalTokens ?? detail.job.token_in + detail.job.token_out) : 0,
    liveTokens.totalTokens,
    detailTotalIn + detailTotalOut,
  );
  const detailCostUsd = Math.max(detail?.job.cost_usd ?? 0, liveTokens.costUsd);

  const activeWorkspace = detail?.job.workspace ?? settings?.workspacesDir ?? "";
  const showBubble = bubbleOpen && artifacts.length > 0;
  const hasSnapshots = (detail?.snapshots.length ?? 0) > 0;

  const chatCitations: CitationChipItem[] = useMemo(() => {
    const structured = detail?.citationHits ?? [];
    if (structured.length > 0) {
      return structured.map(hybridHitToCitationChip);
    }
    const legacy = detail?.citations ?? [];
    if (legacy.length > 0) {
      return legacy.map((raw, idx) => parseCitationString(raw, idx));
    }
    return [];
  }, [detail?.citationHits, detail?.citations]);

  const researchSources: ResearchSourceCardDto[] = useMemo(() => {
    const byKey = new Map<string, ResearchSourceCardDto>();
    const addSource = (card: ResearchSourceCardDto) => {
      const key = card.docId || card.url;
      if (!key) return;
      const existing = byKey.get(key);
      const saved =
        Boolean(existing?.savedToWorkspace) ||
        card.savedToWorkspace ||
        Boolean(savedResearchDocIds[card.docId]);
      byKey.set(key, {
        ...existing,
        ...card,
        savedToWorkspace: saved,
      });
    };

    for (const step of detail?.steps ?? []) {
      const tool = (step.tool_name ?? "").toLowerCase();
      if (
        !tool.includes("deep_research") &&
        !tool.includes("web_read_urls") &&
        !tool.includes("web_search")
      ) {
        continue;
      }
      if (!step.result_ref) continue;
      const parsed = parseJsonObjectFromToolResult(step.result_ref);
      if (!parsed) continue;
      if (Array.isArray(parsed.sources)) {
        parsed.sources.forEach((raw, idx) => {
          if (raw && typeof raw === "object") {
            const card = normalizeResearchSourceCard(raw as Record<string, unknown>, idx);
            if (card) addSource(card);
          }
        });
      } else if (Array.isArray(parsed.results)) {
        parsed.results.forEach((raw, idx) => {
          if (raw && typeof raw === "object") {
            const card = normalizeResearchSourceCard(raw as Record<string, unknown>, idx);
            if (card) addSource(card);
          }
        });
      }
    }

    for (const hit of detail?.citationHits ?? []) {
      if (hit.source_type === "web_research" || hit.source_url) {
        const url = hit.source_url || hit.file_path;
        let domain = hit.domain || "";
        if (!domain && url) {
          try {
            domain = new URL(url).hostname;
          } catch {
            domain = "";
          }
        }
        addSource({
          docId: hit.doc_id,
          citationIndex: byKey.size + 1,
          title: hit.file_name || domain || url,
          domain,
          url,
          faviconUrl: null,
          snippet: hit.content.slice(0, 240),
          savedToWorkspace: hit.workspace_id !== "ephemeral_research",
          expiresAt: null,
        });
      }
    }

    for (const src of liveResearchSources) {
      addSource(src);
    }

    return Array.from(byKey.values());
  }, [detail?.steps, detail?.citationHits, liveResearchSources, savedResearchDocIds]);
  const effectiveTempFiles = useMemo(
    () =>
      streamTempFiles.length > 0
        ? streamTempFiles
        : parsedLatestCheckpoint.tempFiles,
    [streamTempFiles, parsedLatestCheckpoint.tempFiles],
  );

  const handleQuickSwitchRoute = useCallback(
    async (routeIdOrProvider: string, model?: string) => {
      if (!routeIdOrProvider || switchingModel) return;
      setSwitchingModel(true);
      setError(null);
      try {
        const updated = await api.switchLlmRoute(routeIdOrProvider, model);
        setGatewayStatus(updated);
        setActiveRouteId(updated.activeRouteId ?? updated.activeProvider);
        setGatewayVersion((v) => v + 1);
        setInfoMsg(`Đã chuyển mô hình sang ${updated.activeModel || updated.activeProvider}.`);
      } catch (e) {
        setError(`Không thể chuyển mô hình: ${String(e)}`);
      } finally {
        setSwitchingModel(false);
      }
    },
    [switchingModel],
  );

  const handleOpenWebLogin = useCallback(
    async (provider: WebProviderId) => {
      if (openingWebProvider) return;
      setOpeningWebProvider(provider);
      setError(null);
      try {
        const updated = await api.openWebLoginWindow(provider);
        setWebAccounts((prev) => upsertWebAccount(prev, updated));
        const meta = getWebProviderMeta(provider);
        setInfoMsg(
          `Đã mở cửa sổ đăng nhập ${meta.name}. Hoàn tất đăng nhập hoặc xác nhận CAPTCHA để tiếp tục.`,
        );
      } catch (e) {
        setError(`Không thể mở cửa sổ đăng nhập Web: ${String(e)}`);
      } finally {
        setOpeningWebProvider(null);
      }
    },
    [openingWebProvider],
  );

  const handleSelectRouteProp = useCallback(
    (routeId: string, model?: string) => {
      void handleQuickSwitchRoute(routeId, model);
    },
    [handleQuickSwitchRoute],
  );

  const handleRequestWebLoginProp = useCallback(
    (provider: WebProviderId) => {
      void handleOpenWebLogin(provider);
    },
    [handleOpenWebLogin],
  );

  const handleInspectorGatewayChanged = useCallback((gw: LlmGatewayStatusDto) => {
    setGatewayStatus(gw);
    setActiveRouteId(gw.activeRouteId ?? gw.activeProvider);
    setInfoMsg(`Đã chuyển LLM Route sang ${gw.activeProvider} (${gw.activeModel}).`);
  }, []);

  const handleInspectorToolsSynced = useCallback((rep: SyncToolsReport) => {
    setInfoMsg(`Đã sync ${rep.totalTools} tools (${rep.serversSynced.length} servers).`);
  }, []);

  const handleInspectorOptimizationsChanged = useCallback((msg: string) => {
    setInfoMsg(msg);
    setOptimizationsVersion((v) => v + 1);
    setToolsSyncVersion((v) => v + 1);
  }, []);

  const handleHitlApproved = useCallback(
    (job: Job) => {
      approvedApprovalIdRef.current = effectivePendingApproval?.approval.id ?? null;
      setHitlModalOpen(false);
      setLiveApproval(null);
      setStreamError(null);
      setDetail((prev) =>
        prev && prev.job.id === job.id
          ? {
              ...prev,
              job: {
                ...prev.job,
                status: job.status,
              },
            }
          : prev,
      );
      void loadConversations();
      void loadCheckpoints();
    },
    [effectivePendingApproval?.approval.id, loadCheckpoints, loadConversations],
  );

  const handleHitlRolledBack = useCallback(
    (res: RollbackSnapshotResponse) => {
      setHitlModalOpen(false);
      setLiveApproval(null);
      setInfoMsg(
        res.restoredFiles.length > 0
          ? `Đã từ chối & rollback ${res.restoredFiles.length} tệp từ snapshot.`
          : "Đã từ chối thao tác và hoàn tác snapshot.",
      );
      void loadSession(res.jobId);
      void loadConversations();
      void loadCheckpoints();
    },
    [loadCheckpoints, loadConversations, loadSession],
  );

  const handleHitlDismiss = useCallback(() => {
    if (effectivePendingApproval) {
      dismissedApprovalIdRef.current = effectivePendingApproval.approval.id;
    }
    setHitlModalOpen(false);
  }, [effectivePendingApproval]);

  const hasConnectedWebAccount = useMemo(
    () => webAccounts.some((a) => a.status === "connected"),
    [webAccounts],
  );

  const showWebOnboardingCard = useMemo(
    () =>
      Boolean(settings) &&
      !settings?.hasApiKey &&
      !hasConnectedWebAccount,
    [settings, hasConnectedWebAccount],
  );

  const effectiveExecError =
    detail?.job.last_error ?? (detail?.job.status === "failed" ? streamError : null);
  const isFailed = detail?.job.status === "failed";

  return (
    <div
      className={`chat-layout three-pane ${leftCollapsed ? "left-collapsed" : ""} ${
        rightCollapsed ? "right-collapsed" : ""
      } ${showBubble ? "with-artifact" : ""}`}
    >
      {/* Left Pane: Sessions & Checkpoints */}
      {!leftCollapsed && (
        <aside className="chat-sidebar card">
          <div className="left-pane-top">
            <button className="primary" style={{ flex: 1 }} onClick={handleNewConversation}>
              + Hội thoại mới
            </button>
            <button
              type="button"
              className="pane-collapse-btn"
              title="Thu gọn cột trái"
              onClick={() => setLeftCollapsed(true)}
            >
              ‹
            </button>
          </div>

          <div className="left-pane-tabs">
            <button
              type="button"
              className={leftTab === "sessions" ? "active" : ""}
              onClick={() => setLeftTab("sessions")}
            >
              Sessions ({conversations.length})
            </button>
            <button
              type="button"
              className={leftTab === "checkpoints" ? "active" : ""}
              onClick={() => {
                setLeftTab("checkpoints");
                void loadCheckpoints();
              }}
            >
              Checkpoints ({checkpoints.length})
            </button>
          </div>

          {leftTab === "sessions" ? (
            <>
              <input
                type="text"
                placeholder="Tìm cuộc hội thoại..."
                value={searchQuery}
                onChange={(e) => setSearchQuery(e.target.value)}
              />

              <div className="chat-conv-list">
                {filteredConversations.length === 0 ? (
                  <div style={{ fontSize: 12, color: "var(--muted)", padding: 8 }}>
                    Chưa có cuộc hội thoại nào.
                  </div>
                ) : (
                  filteredConversations.map((c) => {
                    const isActive = c.id === activeConversationId;
                    const count = chatLogCounts[c.id] ?? c.messageCount;
                    return (
                      <div
                        key={c.id}
                        className={`chat-conv-item ${isActive ? "active" : ""}`}
                        onClick={() => {
                          setError(null);
                          setInfoMsg(null);
                          onSelectConversation(c.id);
                        }}
                      >
                        {renamingId === c.id ? (
                          <div
                            style={{ display: "flex", gap: 4 }}
                            onClick={(e) => e.stopPropagation()}
                          >
                            <input
                              type="text"
                              autoFocus
                              value={renameText}
                              onChange={(e) => setRenameText(e.target.value)}
                              onKeyDown={(e) => {
                                if (e.key === "Enter") void handleSubmitRename(c.id);
                                if (e.key === "Escape") setRenamingId(null);
                              }}
                            />
                            <button className="primary" onClick={() => void handleSubmitRename(c.id)}>
                              Lưu
                            </button>
                          </div>
                        ) : (
                          <>
                            <div className="chat-conv-title" title={formatDisplayTitle(c.title)}>
                              {formatDisplayTitle(c.title)}
                            </div>
                            <div className="chat-conv-meta">
                              {(c.source === "swarm" || c.swarmId) && (
                                <span className="badge swarm" title="Phiên Multi-Agent Swarm">
                                  Swarm
                                </span>
                              )}
                              <span className="badge">{c.status}</span>
                              <span title="chat_logs count">{count} logs</span>
                            </div>
                            {c.lastMessage && (
                              <div className="chat-conv-preview">
                                {stripMarkdown(c.lastMessage)}
                              </div>
                            )}
                            <div className="chat-conv-actions">
                              <button onClick={(e) => handleStartRename(c, e)}>Đổi tên</button>
                              <button
                                className="danger"
                                onClick={(e) => void handleDeleteConversation(c.id, e)}
                              >
                                Xóa
                              </button>
                            </div>
                          </>
                        )}
                      </div>
                    );
                  })
                )}
              </div>
            </>
          ) : (
            <div className="chat-conv-list">
              {checkpoints.length === 0 ? (
                <div style={{ fontSize: 12, color: "var(--muted)", padding: 8 }}>
                  Chưa có checkpoint nào được lưu.
                </div>
              ) : (
                checkpoints.map((cp) => (
                  <div key={cp.id} className="checkpoint-card">
                    <div className="checkpoint-card-head">
                      <code style={{ fontSize: 11 }}>{cp.taskId.slice(0, 8)}</code>
                      <span className="badge">{cp.jobStatus || cp.status}</span>
                    </div>
                    {(() => {
                      const cpTitle = formatDisplayTitle(
                        cp.plan?.task_summary ||
                          cp.taskTitle ||
                          `Checkpoint #${cp.id} (Step ${cp.stepIndex})`,
                      );
                      return (
                        <div className="checkpoint-card-title" title={cpTitle}>
                          {cpTitle}
                        </div>
                      );
                    })()}
                    <div className="checkpoint-card-meta">
                      <span>Step {cp.stepIndex}</span>
                      <span>• {cp.activeSessionTools.length} tools</span>
                      {cp.hasHandoff && <span className="badge primary">Handoff</span>}
                    </div>
                    <div style={{ display: "flex", justifyContent: "space-between", gap: 6 }}>
                      <button
                        type="button"
                        style={{ padding: "3px 8px", fontSize: 11 }}
                        onClick={() => onSelectConversation(cp.taskId)}
                      >
                        Mở
                      </button>
                      {(cp.resumable || resumingCheckpointId === cp.taskId) && (
                        <button
                          type="button"
                          className="primary"
                          style={{ padding: "3px 10px", fontSize: 11 }}
                          disabled={!cp.resumable || resumingCheckpointId === cp.taskId}
                          onClick={() => void handleResumeCheckpoint(cp.taskId)}
                        >
                          {resumingCheckpointId === cp.taskId ? "Resuming…" : "Resume"}
                        </button>
                      )}
                    </div>
                  </div>
                ))
              )}
            </div>
          )}
        </aside>
      )}

      {/* Center Pane: Execution Timeline, Plan Tracker, HITL, Composer */}
      <section className="chat-main">
        <div className="page-header chat-page-header" style={{ marginBottom: 4, flexShrink: 0 }}>
          <div style={{ display: "flex", alignItems: "center", gap: 8, flex: "1 1 180px", minWidth: 0 }}>
            {leftCollapsed && (
              <button
                type="button"
                className="pane-collapse-btn"
                title="Mở cột trái (Sessions & Checkpoints)"
                onClick={() => setLeftCollapsed(false)}
              >
                ›
              </button>
            )}
            <h1
              style={{ overflow: "hidden", textOverflow: "ellipsis", whiteSpace: "nowrap" }}
              title={detail ? formatDisplayTitle(detail.job.title) : "Copilot Chat — Hội thoại mới"}
            >
              {detail ? formatDisplayTitle(detail.job.title) : "Copilot Chat — Hội thoại mới"}
            </h1>
          </div>

          <div className="toolbar chat-header-toolbar">
            {detail && (
              <>
                <span
                  className={`badge ${isWaitingApproval || isAwaitingInput ? "warn" : "primary"}`}
                >
                  {detail.job.status}
                </span>
                {(() => {
                  const lastAssistant = [...chatLogMessages]
                    .reverse()
                    .find((m) => m.role === "assistant");
                  const fbFromMsg = lastAssistant
                    ? formatMessageFallbackBadge(lastAssistant)
                    : null;
                  const fbFromAlert =
                    routeFallbackAlert &&
                    (!routeFallbackAlert.jobId || routeFallbackAlert.jobId === detail.job.id)
                      ? {
                          label: `Fallback: ${routeFallbackAlert.fromRouteId || routeFallbackAlert.fromModel} → ${routeFallbackAlert.toModel}`,
                          title: routeFallbackAlert.reason,
                        }
                      : null;
                  const fbFromToken =
                    lastTokenEvent &&
                    (lastTokenEvent.fallbackUsed ||
                      Boolean(lastTokenEvent.fallbackReason) ||
                      (lastTokenEvent.requestedRoute &&
                        (lastTokenEvent.effectiveProvider || lastTokenEvent.provider) &&
                        lastTokenEvent.requestedRoute.toLowerCase() !==
                          (lastTokenEvent.effectiveProvider || lastTokenEvent.provider).toLowerCase()))
                      ? {
                          label: `Fallback: ${lastTokenEvent.requestedRoute || "primary"} → ${lastTokenEvent.effectiveModel || lastTokenEvent.model}`,
                          title:
                            lastTokenEvent.fallbackReason ||
                            `Đã chuyển dự phòng sang ${lastTokenEvent.effectiveModel || lastTokenEvent.model}`,
                        }
                      : null;
                  const activeFb = fbFromAlert || fbFromToken || fbFromMsg;
                  return activeFb ? (
                    <span className="model-fallback-badge" title={activeFb.title}>
                      ⚠ {activeFb.label}
                    </span>
                  ) : null;
                })()}
                <span
                  className="token-pill"
                  title={`Input: ${detailTotalIn.toLocaleString()} / Output: ${detailTotalOut.toLocaleString()} • Nén ngữ cảnh: ${detail.compactionCount} lần`}
                >
                  🪙 {formatTokens(detailTotalTokens)}
                  {detailCostUsd > 0 ? ` • ${formatCostUsd(detailCostUsd)}` : ""}
                </span>
              </>
            )}
            {detail && hasSnapshots && (
              <button
                type="button"
                className="warn"
                disabled={rollingBack}
                onClick={() => void handleManualRollbackSnapshots()}
                title="Hoàn tác tệp về pre-execution snapshot mới nhất"
              >
                {rollingBack ? "Rolling back…" : `Rollback Snapshots (${detail.snapshots.length})`}
              </button>
            )}
            {artifacts.length > 0 && (
              <button
                className={showBubble ? "primary" : ""}
                onClick={() =>
                  showBubble ? handleCloseArtifactBubble() : handleOpenArtifactBubble()
                }
              >
                Artifacts ({artifacts.length})
              </button>
            )}
            <button onClick={handleChangeWorkspaceDir}>Workspace...</button>
            <button onClick={handleAttachFile}>Đính kèm...</button>
            {detail && isFailed && (
              <button
                type="button"
                className="primary"
                disabled={retrying}
                onClick={() => void handleRetryFailedJob()}
                title="Chạy lại phiên bị lỗi này"
              >
                {retrying ? "Đang thử lại…" : "↻ Thử lại"}
              </button>
            )}
            {detail && detail.job.status === "completed" && (
              <button onClick={handleSaveAsFlow}>Lưu Flow</button>
            )}
            <button
              type="button"
              className={!rightCollapsed ? "primary" : ""}
              title={rightCollapsed ? "Mở Inspector (MCP & Gateway)" : "Thu gọn Inspector"}
              onClick={() => setRightCollapsed((v) => !v)}
            >
              {rightCollapsed ? "Inspector ‹" : "Inspector ›"}
            </button>
          </div>
        </div>

        {activeWorkspace && (
          <div style={{ fontSize: 12, color: "var(--muted)" }}>
            Thư mục lưu: <code>{activeWorkspace}</code>
          </div>
        )}

        {(attachedInputPath || detail?.job.input_path) && (
          <div style={{ display: "flex", gap: 8, flexWrap: "wrap" }}>
            {attachedInputPath && (
              <span className="chat-attachment-chip" title={attachedInputPath}>
                📎 Tệp đính kèm mới: <strong>{attachedInputPath.split(/[\\/]/).pop()}</strong>
                <button type="button" onClick={() => setAttachedInputPath(null)}>
                  ×
                </button>
              </span>
            )}
            {!attachedInputPath && detail?.job.input_path && (
              <span className="chat-attachment-chip" title={detail.job.input_path}>
                📎 Tệp đầu vào: <strong>{detail.job.input_path.split(/[\\/]/).pop()}</strong>
              </span>
            )}
          </div>
        )}

        <ExecutionPlanTracker
          plan={effectivePlan}
          stepIndex={effectiveStepIndex}
          jobStatus={detail?.job.status}
          activeTools={effectiveActiveTools}
          toolCalls={effectiveToolCalls}
          runningToolCalls={activeToolBadges}
          hasHandoff={streamHasHandoff || parsedLatestCheckpoint.hasHandoff}
          tempFiles={effectiveTempFiles}
        />

        {infoMsg && (
          <div
            className="warn-box"
            style={{
              display: "flex",
              justifyContent: "space-between",
              alignItems: "center",
              gap: 8,
              flexWrap: "wrap",
            }}
          >
            <span>{infoMsg}</span>
            {lastSwarmId && onOpenSwarm && (
              <button
                className="primary"
                style={{ padding: "4px 10px", fontSize: 12 }}
                onClick={() => onOpenSwarm(lastSwarmId)}
              >
                Mở trên Sơ đồ Swarm
              </button>
            )}
          </div>
        )}
        {error &&
          error !== effectiveExecError &&
          error !== `Lỗi thực thi: ${effectiveExecError ?? ""}` && (
            <div className="alert-box">{error}</div>
          )}
        {(effectiveExecError || isFailed) && (
          <div
            className="alert-box"
            style={{
              display: "flex",
              justifyContent: "space-between",
              alignItems: "center",
              gap: 10,
              flexWrap: "wrap",
            }}
          >
            <span>
              Lỗi thực thi: {effectiveExecError || "Phiên thực thi thất bại không rõ nguyên nhân."}
            </span>
            {detail && isFailed && (
              <button
                type="button"
                className="primary"
                style={{ padding: "4px 10px", fontSize: 12, flexShrink: 0 }}
                disabled={retrying}
                onClick={() => void handleRetryFailedJob()}
              >
                {retrying ? "Đang thử lại..." : "↻ Thử lại (Retry)"}
              </button>
            )}
          </div>
        )}

        {routeFallbackAlert && (
          <div className="web-attention-banner-stack">
            <div className="web-attention-banner" role="status">
              <div className="web-attention-banner-body">
                <strong>
                  ⚠ Đã tự động chuyển dự phòng: {routeFallbackAlert.fromModel} →{" "}
                  {routeFallbackAlert.toModel}
                </strong>
                <div className="web-attention-banner-msg">
                  Lý do: {routeFallbackAlert.reason}
                  {routeFallbackAlert.latencyMs > 0
                    ? ` (sau ${(routeFallbackAlert.latencyMs / 1000).toFixed(1)}s)`
                    : ""}
                  {routeFallbackAlert.circuitOpened
                    ? " · Circuit breaker tạm mở để tránh chờ lặp lại."
                    : ""}
                </div>
              </div>
              <div className="web-attention-banner-actions">
                <button
                  type="button"
                  onClick={() => setRouteFallbackAlert(null)}
                  style={{ fontSize: 12, padding: "4px 8px" }}
                >
                  Đóng
                </button>
              </div>
            </div>
          </div>
        )}

        {webAttentionAlerts.length > 0 && (
          <div className="web-attention-banner-stack">
            {webAttentionAlerts.map((alert) => {
              const meta = getWebProviderMeta(alert.provider);
              return (
                <div key={alert.provider} className="web-attention-banner" role="alert">
                  <div className="web-attention-banner-body">
                    <strong>
                      ⚠ Tài khoản Web {meta.name} cần xác nhận lại
                    </strong>
                    <div className="web-attention-banner-msg">
                      {alert.message ||
                        `Phiên ${meta.name} đã hết hạn hoặc cần xác minh CAPTCHA (${alert.reason}).`}
                    </div>
                  </div>
                  <div className="web-attention-banner-actions">
                    <button
                      type="button"
                      className="warn"
                      disabled={openingWebProvider === alert.provider}
                      onClick={() => void handleOpenWebLogin(alert.provider)}
                    >
                      {openingWebProvider === alert.provider
                        ? "Đang mở..."
                        : "Mở cửa sổ xác nhận"}
                    </button>
                    <button
                      type="button"
                      onClick={() =>
                        setWebAttentionAlerts((prev) =>
                          prev.filter((a) => a.provider !== alert.provider),
                        )
                      }
                      style={{ fontSize: 12, padding: "4px 8px" }}
                    >
                      Đóng
                    </button>
                  </div>
                </div>
              );
            })}
          </div>
        )}

        <div
          ref={messagesBoxRef}
          className="chat-messages"
          onScroll={(e) => {
            const el = e.currentTarget;
            isNearBottomRef.current = el.scrollHeight - el.scrollTop - el.clientHeight < 140;
          }}
        >
          {chatLogMessages.length === 0 &&
          visibleStreamingThoughts.length === 0 &&
          !activeSwarmDetail ? (
            <div className="chat-empty-state">
              {showWebOnboardingCard && (
                <div className="web-onboarding-card">
                  <div className="web-onboarding-head">
                    <span className="web-cost-badge">Gói Web • $0</span>
                    <h3>Chưa có API Key? Kết nối Tài khoản Web để dùng ngay</h3>
                  </div>
                  <p className="web-onboarding-desc">
                    Bạn chưa cấu hình API Key hoặc Tài khoản Web nào. Kết nối trực tiếp tài khoản
                    ChatGPT, Claude hoặc Gemini hiện có của bạn (chạy qua WebView cô lập trên máy,
                    không tốn phí API).
                  </p>
                  <div className="web-onboarding-actions">
                    <button
                      type="button"
                      className="primary"
                      onClick={() => {
                        if (onOpenWebAccountsSettings) {
                          onOpenWebAccountsSettings();
                        } else {
                          void handleOpenWebLogin("chatgpt_web");
                        }
                      }}
                    >
                      Kết nối nhanh ChatGPT / Claude / Gemini
                    </button>
                    <div className="web-onboarding-quick-pills">
                      {WEB_PROVIDER_LIST.map((meta) => (
                        <button
                          key={meta.provider}
                          type="button"
                          disabled={openingWebProvider === meta.provider}
                          onClick={() => void handleOpenWebLogin(meta.provider)}
                          className="web-onboarding-pill-btn"
                        >
                          <span
                            className="model-selector-mini-mark"
                            style={{ background: meta.accentColor }}
                          >
                            {meta.shortMark}
                          </span>
                          <span>
                            {openingWebProvider === meta.provider
                              ? "Đang mở..."
                              : `Đăng nhập ${meta.name}`}
                          </span>
                        </button>
                      ))}
                    </div>
                  </div>
                </div>
              )}
              <div style={{ color: "var(--muted)", textAlign: "center" }}>
                Nhập yêu cầu công việc (VD: soạn tài liệu Word bằng WordCraft, lập bảng GridCraft...)
                hoặc nhấn <strong>Ctrl+K</strong> / <strong>Ctrl+Space</strong> để mở Command Palette.
              </div>
            </div>
          ) : (
            <>
              <ChatMessagesList
                messages={chatLogMessages}
                activeSwarmDetail={activeSwarmDetail}
                onOpenSwarm={onOpenSwarm}
                onCancelSwarm={handleCancelActiveSwarmClick}
                swarmCancelling={swarmCancelling}
              />
              {visibleStreamingThoughts.map((th) => (
                <div key={th.key} className="msg-bubble assistant streaming-thought">
                  <div className="streaming-thought-tag">Đang phản hồi…</div>
                  {th.content}
                </div>
              ))}
              {activeSwarmDetail && activeSwarmDetail.proposals.length > 0 && (
                <div className="skill-improver-chat-stack">
                  {activeSwarmDetail.proposals.map((prop) => (
                    <SkillImproverChatCard
                      key={prop.id}
                      proposal={prop}
                      busy={skillProposalBusyId === prop.id}
                      onApprove={handleApproveSkillProposal}
                      onReject={handleRejectSkillProposal}
                      onSaveEdit={handleSaveEditSkillProposal}
                    />
                  ))}
                </div>
              )}
            </>
          )}

          {chatCitations.length > 0 && (
            <CitationChips
              citations={chatCitations}
              title={`Nguồn trích dẫn tri thức (${chatCitations.length}) — bấm chip để xem đoạn trích & đường dẫn:`}
              compact
            />
          )}

          {isRunning &&
            researchProgress &&
            (!activeConversationId ||
              !researchProgress.jobId ||
              researchProgress.jobId === activeConversationId) && (
              <ResearchProgressBanner progress={researchProgress} />
            )}

          {researchSources.length > 0 &&
            (chatLogMessages.some((m) => m.role === "assistant") ||
              visibleStreamingThoughts.length > 0 ||
              liveResearchSources.length > 0) && (
              <ResearchSourceCards
                sources={researchSources}
                workspaces={kbWorkspaces}
                onSourceSaved={(docId, workspaceId) => {
                  setSavedResearchDocIds((prev) => ({ ...prev, [docId]: true }));
                  const wsName =
                    kbWorkspaces.find((w) => w.id === workspaceId)?.name || workspaceId;
                  setInfoMsg(`Đã lưu nguồn nghiên cứu vào Workspace "${wsName}".`);
                  api
                    .kbListWorkspaces()
                    .then((ws) => setKbWorkspaces(ws))
                    .catch((err) => {
                      reportNonFatalError("CopilotChat.refreshKbAfterSave", err);
                    });
                }}
              />
            )}

          {artifacts.length > 0 && (
            <div className="artifact-inline-strip">
              <div style={{ fontSize: 12, fontWeight: 600, marginBottom: 6 }}>
                Artifacts đã tạo ({artifacts.length}) — xem nhanh hoặc mở bằng ArtCraft:
              </div>
              <div style={{ display: "flex", gap: 6, flexWrap: "wrap" }}>
                {artifacts.map((art) => (
                  <div key={art.filePath} style={{ display: "inline-flex", gap: 4, alignItems: "center" }}>
                    <button
                      type="button"
                      className={`artifact-pill ${showBubble && selectedArtifactPath === art.filePath ? "active" : ""}`}
                      onClick={() => handleOpenArtifactBubble(art.filePath)}
                      title={art.filePath}
                    >
                      <span className={`artifact-ext-badge ${badgeClassForKind(art.kind)}`}>
                        {(art.extension || "FILE").toUpperCase()}
                      </span>
                      <span>{art.name}</span>
                      <span style={{ fontSize: 11, opacity: 0.75 }}>• {art.appLabel}</span>
                    </button>
                    <button
                      type="button"
                      style={{ padding: "3px 7px", fontSize: 11 }}
                      title={`Mở bằng ${art.appLabel}`}
                      onClick={() =>
                        void openArtifactExternal(art.filePath).catch((e) => setError(String(e)))
                      }
                    >
                      ↗
                    </button>
                  </div>
                ))}
              </div>
            </div>
          )}

          {isRunning && (
            <div className="msg-bubble assistant" style={{ fontStyle: "italic", color: "var(--muted)" }}>
              AI Agent đang xử lý ({detail?.job.status}, bước {detail?.job.step_count ?? 0})...
            </div>
          )}
          <div ref={messagesEndRef} />
        </div>

        {isAwaitingInput && pendingClarification && (
          pendingClarification.id !== dismissedClarificationId ? (
            <div style={{ padding: "0 14px 8px" }}>
              <ClarificationCard
                record={pendingClarification}
                onDismiss={() => setDismissedClarificationId(pendingClarification.id)}
                onSubmitted={(updatedJob, usedDefaults) => {
                  setPendingClarification(null);
                  setDismissedClarificationId(null);
                  setDetail((prev) =>
                    prev && prev.job.id === updatedJob.id
                      ? { ...prev, job: updatedJob }
                      : prev,
                  );
                  setInfoMsg(
                    usedDefaults
                      ? "Đã áp dụng mặc định hợp lý — Agent đang tiếp tục..."
                      : "Đã gửi câu trả lời — Agent đang tiếp tục...",
                  );
                  if (updatedJob.id && activeConversationId) {
                    void loadConversations();
                  }
                }}
              />
            </div>
          ) : (
            <div
              style={{
                padding: "0 14px 8px",
                display: "flex",
                justifyContent: "flex-end",
              }}
            >
              <button
                type="button"
                className="badge warn"
                style={{ cursor: "pointer", padding: "5px 10px", fontSize: 12 }}
                onClick={() => setDismissedClarificationId(null)}
              >
                Hiện câu hỏi làm rõ (Vòng {pendingClarification.round_no})
              </button>
            </div>
          )
        )}

        {isWaitingApproval && (() => {
          const gateKind =
            effectivePendingApproval?.approvalKind ??
            (effectivePendingApproval?.approval.tool_name === "request_user_checkpoint"
              ? "intermediate_checkpoint"
              : undefined);
          const isGateCheckpoint = gateKind === "intermediate_checkpoint";
          const isGateSystem = gateKind === "system_command";
          const gateTitle = isGateCheckpoint
            ? "📋 Yêu cầu xác nhận kết quả trung gian"
            : isGateSystem
              ? "⚠ Cảnh báo lệnh ảnh hưởng hệ thống Local"
              : "⚠ Yêu cầu phê duyệt Human Gate (Tier 3)";
          const gateBadgeClass = isGateCheckpoint
            ? "badge primary"
            : isGateSystem
              ? "badge danger"
              : "badge warn";
          const gateBadgeText = isGateCheckpoint
            ? "Đang chờ bạn xác nhận kết quả trung gian"
            : isGateSystem
              ? "Cảnh báo lệnh ảnh hưởng hệ thống local"
              : "Đang tạm dừng chờ bạn xác nhận";
          const gateApproveText = gateBusy
            ? "Đang thực thi..."
            : isGateCheckpoint
              ? "Xác nhận & Tiếp tục"
              : isGateSystem
                ? "Phê duyệt chạy lệnh"
                : "Approve & Thực thi";

          return (
            <div
              className={`chat-human-gate ${
                (effectivePendingApproval?.approval.summary ?? "").toLowerCase().includes("prompt injection") ||
                pendingApprovals.some((a) => a.summary.toLowerCase().includes("prompt injection"))
                  ? "injection"
                  : ""
              }`}
            >
              <div style={{ display: "flex", justifyContent: "space-between", alignItems: "center", gap: 8, flexWrap: "wrap" }}>
                <strong>{gateTitle}</strong>
                <div style={{ display: "flex", gap: 6, alignItems: "center" }}>
                  <span className={gateBadgeClass}>{gateBadgeText}</span>
                  {effectivePendingApproval && (
                    <button
                      type="button"
                      style={{ padding: "3px 9px", fontSize: 11 }}
                      onClick={() => setHitlModalOpen(true)}
                    >
                      Mở HITL Modal &amp; Snapshots
                    </button>
                  )}
                </div>
              </div>
              {effectivePendingApproval && (
                <div style={{ fontSize: 12, fontWeight: 600 }}>
                  Tool: <code>{effectivePendingApproval.approval.tool_name}</code> —{" "}
                  {effectivePendingApproval.approval.summary}
                </div>
              )}
              <div style={{ display: "flex", gap: 8, flexWrap: "wrap", alignItems: "center" }}>
                <input
                  type="text"
                  style={{ flex: 1, minWidth: 200 }}
                  placeholder={
                    isGateCheckpoint
                      ? "Phản hồi / chỉ dẫn tiếp theo (tùy chọn)..."
                      : "Ghi chú duyệt hoặc lý do từ chối (tùy chọn)..."
                  }
                  value={gateNote}
                  disabled={gateBusy}
                  onChange={(e) => setGateNote(e.target.value)}
                />
                <button
                  type="button"
                  className="primary"
                  disabled={gateBusy}
                  onClick={() => void handleApproveGate()}
                >
                  {gateApproveText}
                </button>
                <button
                  type="button"
                  className="danger"
                  disabled={gateBusy}
                  onClick={() => void handleRejectGate()}
                >
                  Từ chối &amp; Rollback
                </button>
              </div>
            </div>
          );
        })()}

        {inlineOptimizations.length > 0 && (
          <div className="chat-opt-stack">
            {inlineOptimizations.map((opt) => {
              const busy = optBusyId === opt.proposalId;
              return (
                <div key={opt.proposalId} className="chat-opt-card">
                  <div className="chat-opt-head">
                    <span className="chat-opt-title">✨ Đề xuất tự tối ưu 1 chạm</span>
                    <span className="badge primary">
                      {formatConfidencePercent(opt.confidence)}
                    </span>
                  </div>
                  <div className="chat-opt-summary">{opt.humanReadableSummary}</div>
                  {opt.proposedTags.length > 0 && (
                    <div className="chat-opt-tags">
                      {opt.proposedTags.slice(0, 4).map((tag) => (
                        <span key={tag} className="chat-opt-tag">
                          {tag}
                        </span>
                      ))}
                    </div>
                  )}
                  <div className="chat-opt-actions">
                    <button
                      type="button"
                      className="primary"
                      disabled={busy}
                      onClick={() => void handleApproveInlineOptimization(opt.proposalId)}
                    >
                      {busy ? "Đang áp dụng..." : "Áp dụng ngay"}
                    </button>
                    <button
                      type="button"
                      disabled={busy}
                      onClick={() => void handleDismissInlineOptimization(opt.proposalId)}
                    >
                      Bỏ qua
                    </button>
                  </div>
                </div>
              );
            })}
          </div>
        )}

        <div className={`chat-composer-float${composerExpanded ? " expanded" : ""}`}>
          <textarea
            ref={composerTextareaRef}
            className="chat-composer-textarea"
            rows={composerExpanded ? 8 : 1}
            disabled={!swarmMode && isWaitingApproval}
            placeholder={
              !swarmMode && isWaitingApproval
                ? "Vui lòng duyệt hoặc từ chối thao tác Human Gate ở trên trước khi nhắn tiếp..."
                : swarmMode
                  ? "Nhập mục tiêu phức tạp để Swarm chia nhiều Agent thực thi song song..."
                  : activeConversationId
                    ? "Nhập tin nhắn tiếp theo trong cuộc hội thoại này..."
                    : "VD: Dùng WordCraft soạn báo cáo tổng kết quý IV..."
            }
            value={input}
            onChange={(e) => setInput(e.target.value)}
            onKeyDown={(e) => {
              if (
                e.key === "Enter" &&
                !e.shiftKey &&
                !e.nativeEvent.isComposing &&
                !sending &&
                !isRunning &&
                !isSwarmActive &&
                (swarmMode || !isWaitingApproval)
              ) {
                e.preventDefault();
                void handleSend();
              }
            }}
          />
          <div className="chat-composer-footer">
            <div className="chat-composer-footer-left">
              <div className="chat-composer-model-picker">
                <ModelSelector
                  compact
                  gateway={gatewayStatus}
                  webAccounts={webAccounts}
                  activeRouteId={activeRouteId}
                  disabled={switchingModel}
                  onSelectRoute={handleSelectRouteProp}
                  onRequestWebLogin={handleRequestWebLoginProp}
                />
              </div>
              <label
                htmlFor="chat-swarm-mode-toggle"
                className={`swarm-mode-toggle ${swarmMode ? "active" : ""}`}
                title="Kích hoạt điều phối nhiều AI Agent chạy song song (Orchestrator → Worker Waves → Evaluator) và trả kết quả trực tiếp vào khung chat"
              >
                <input
                  id="chat-swarm-mode-toggle"
                  type="checkbox"
                  checked={swarmMode}
                  onChange={(e) => setSwarmMode(e.target.checked)}
                />
                <span>
                  Swarm<span className="swarm-label-extra"> (Đa Agent)</span>
                </span>
              </label>
              <span className="chat-composer-hint">
                Enter gửi • Shift+Enter xuống dòng
              </span>
            </div>
            <div className="chat-composer-footer-right">
              <button
                type="button"
                className={`chat-composer-expand-btn${composerExpanded ? " active" : ""}`}
                onClick={() => {
                  setComposerExpanded((v) => !v);
                  window.requestAnimationFrame(() => composerTextareaRef.current?.focus());
                }}
                title={
                  composerExpanded
                    ? "Thu gọn khung nhập liệu"
                    : "Mở rộng khung nhập liệu cho prompt dài"
                }
              >
                {composerExpanded ? "⤡ Thu gọn" : "⤢ Mở rộng"}
              </button>
              <button
                className="primary"
                disabled={
                  sending ||
                  isRunning ||
                  isSwarmActive ||
                  (!swarmMode && isWaitingApproval) ||
                  !input.trim()
                }
                onClick={() => void handleSend()}
              >
                {sending
                  ? "Đang gửi..."
                  : !swarmMode && isWaitingApproval
                    ? "Chờ duyệt..."
                    : isRunning || isSwarmActive
                      ? "Đang chạy..."
                      : swarmMode
                        ? "Chạy Swarm"
                        : "Gửi"}
              </button>
            </div>
          </div>
        </div>
      </section>

      {/* Right Pane: MCP Apps & Tool Index + LLM Gateway & Telemetry */}
      {!rightCollapsed && isCompactViewport && (
        <div
          className="chat-inspector-drawer-backdrop"
          onClick={() => setRightCollapsed(true)}
          aria-hidden="true"
        />
      )}
      {!rightCollapsed && (
        <RightInspectorPane
          syncVersion={toolsSyncVersion}
          gatewayVersion={gatewayVersion}
          optimizationsVersion={optimizationsVersion}
          sessionTokenIn={detailTotalIn}
          sessionTokenOut={detailTotalOut}
          sessionCostUsd={detailCostUsd}
          lastTokenEvent={lastTokenEvent}
          webAccounts={webAccounts}
          isDrawer={isCompactViewport}
          onCloseDrawer={() => setRightCollapsed(true)}
          onRequestWebLogin={handleRequestWebLoginProp}
          onOpenWebAccountsSettings={onOpenWebAccountsSettings}
          onGatewayChanged={handleInspectorGatewayChanged}
          onToolsSynced={handleInspectorToolsSynced}
          onOptimizationsChanged={handleInspectorOptimizationsChanged}
        />
      )}

      {showBubble && (
        <ArtifactPreviewPanel
          artifacts={artifacts}
          selectedPath={selectedArtifactPath}
          onSelectPath={setSelectedArtifactPath}
          onClose={handleCloseArtifactBubble}
          mode="bubble"
          isEditing={isRunning}
          refreshToken={detail?.job.updated_at}
          onRequestEdit={handleEditArtifactFromBubble}
        />
      )}

      <HitlApprovalModal
        approval={effectivePendingApproval}
        open={hitlModalOpen}
        onApproved={handleHitlApproved}
        onRolledBack={handleHitlRolledBack}
        onDismiss={handleHitlDismiss}
      />
    </div>
  );
}
