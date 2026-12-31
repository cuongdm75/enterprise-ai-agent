import { invoke } from "@tauri-apps/api/core";

export type RoleId = "office" | "engineer" | "designer" | "manager";

export type JobStatus =
  | "queued"
  | "planning"
  | "executing"
  | "paused"
  | "waiting_approval"
  | "awaiting_input"
  | "verifying"
  | "completed"
  | "failed"
  | "cancelled"
  | "rolled_back";

export type PermissionTier =
  | "ReadOnly"
  | "DraftWrite"
  | "ExternalSideEffect"
  | "Disabled";

export type HitlLevel = "system_only" | "balanced" | "strict";

export type ApprovalKind =
  | "system_command"
  | "intermediate_checkpoint"
  | "external_action"
  | "destructive_tool";

export interface Job {
  id: string;
  title: string;
  source: string;
  flow_id: string | null;
  workspace: string;
  input_path: string | null;
  status: JobStatus;
  tainted: boolean;
  messages_json: string;
  active_servers_json: string;
  step_count: number;
  verify_attempts: number;
  token_in: number;
  token_out: number;
  cost_usd: number;
  last_error: string | null;
  created_at: string;
  updated_at: string;
}

export interface Step {
  id: string;
  job_id: string;
  step_no: number;
  phase: string;
  tool_name: string | null;
  args_json: string | null;
  result_ref: string | null;
  status: string;
  latency_ms: number;
  created_at: string;
}

export interface Approval {
  id: string;
  job_id: string;
  step_id: string;
  tool_name: string;
  args_json: string;
  summary: string;
  decision: "pending" | "approved" | "rejected";
  reviewer_note: string | null;
  created_at: string;
  decided_at: string | null;
}

// ---- Phase 3: Global Clarification Protocol & Multi-Session Design Projects ----

export type ClarificationInputType =
  | "select"
  | "multi_select"
  | "number"
  | "text"
  | "boolean"
  | "file_path";

export type ClarificationStatus =
  | "pending"
  | "answered"
  | "skipped_defaults"
  | "superseded";

export interface ClarificationOption {
  value: string;
  label: string;
  description?: string | null;
}

export interface ClarificationValidation {
  min?: number | null;
  max?: number | null;
  unit?: string | null;
  pattern?: string | null;
}

export interface ClarificationQuestion {
  id: string;
  prompt: string;
  input_type: ClarificationInputType;
  options?: ClarificationOption[];
  default?: unknown;
  required: boolean;
  rationale?: string | null;
  validation?: ClarificationValidation | null;
}

export interface ClarificationRecord {
  id: string;
  job_id: string;
  session_id: string | null;
  round_no: number;
  status: ClarificationStatus;
  domain: string;
  reason: string;
  questions: ClarificationQuestion[];
  answers: Record<string, unknown> | null;
  used_defaults: boolean;
  created_at: string;
  answered_at: string | null;
}

export type DesignProjectPhase =
  | "brief"
  | "clarifying"
  | "detail_2d"
  | "detail_3d"
  | "iterating"
  | "finalized";

export interface DesignProjectRecord {
  id: string;
  slug: string;
  title: string;
  domain: string;
  root_dir: string;
  phase: DesignProjectPhase;
  active_revision_id: string | null;
  latest_manifest_json: string | null;
  created_at: string;
  updated_at: string;
}

export interface DesignRevisionRecord {
  id: string;
  project_id: string;
  rev_no: number;
  parent_rev_id: string | null;
  slug: string;
  summary: string;
  dir_path: string;
  manifest_json: string;
  files_json: string;
  created_by_job_id: string | null;
  created_at: string;
}

export interface DesignRevisionDiff {
  project_id: string;
  rev_a: number;
  rev_b: number;
  manifest_changes: Record<string, unknown>[];
  added_files: string[];
  removed_files: string[];
  changed_files: string[];
  summary: string;
}

export interface TaskRecord {
  id: string;
  job_id: string;
  assignee: string;
  title: string;
  attachment_paths_json: string;
  status: string;
  due_at: string | null;
  priority: string | null;
  summary: string | null;
  created_at: string;
}

export interface SnapshotRecord {
  id: string;
  job_id: string;
  file_path: string;
  existed: boolean;
  blake3_hash: string | null;
  compressed_size: number;
  created_at: string;
}

export interface PreviewImageDto {
  filePath: string;
  pngPath: string;
  dataUrl: string;
}

export interface ArtifactDto {
  id: string;
  name: string;
  filePath: string;
  extension: string;
  kind:
    | "document"
    | "spreadsheet"
    | "presentation"
    | "pdf"
    | "cad"
    | "vector"
    | "image"
    | "video"
    | "vfx"
    | "subtitle"
    | "design"
    | "markdown"
    | "text"
    | "file"
    | string;
  appLabel: string;
  sizeBytes: number;
  modifiedAt: string;
  exists: boolean;
  previewImageUrl: string | null;
  jobId: string | null;
  producer: string | null;
}

export interface ArtifactPreviewDto {
  artifact: ArtifactDto;
  previewKind:
    | "markdown"
    | "table"
    | "svg"
    | "image"
    | "ooxml_text"
    | "pdf_info"
    | "cad_summary"
    | "text"
    | "binary"
    | string;
  textContent: string | null;
  tableRows: string[][] | null;
  imageDataUrl: string | null;
  summaryNote: string | null;
  truncated: boolean;
}

export interface AgentTokenUsage {
  agentKey: string;
  name: string;
  role: string;
  tokenIn: number;
  tokenOut: number;
  totalTokens: number;
}

export interface JobUpdatedEvent {
  jobId: string;
  status: string;
  error?: string | null;
}

export interface SwarmUpdatedEvent {
  swarmId: string;
  jobId: string;
  status: string;
}

export function formatCostUsd(cost: number | null | undefined): string {
  const num = Number(cost ?? 0);
  if (!Number.isFinite(num) || num <= 0) return "$0.00";
  if (num < 0.01) return `$${num.toFixed(4)}`;
  return `$${num.toFixed(2)}`;
}

export function formatTokens(n: number | null | undefined): string {
  const num = Number(n ?? 0);
  const val = Number.isFinite(num) ? Math.max(0, Math.round(num)) : 0;
  if (val >= 1_000_000) {
    return `${(val / 1_000_000).toFixed(2).replace(/\.?0+$/, "")}M`;
  }
  if (val >= 1_000) {
    return `${(val / 1_000).toFixed(1).replace(/\.0$/, "")}K`;
  }
  return val.toLocaleString();
}

export interface JobCardDto {
  job: Job;
  taskCount: number;
  assignedTaskCount: number;
  pendingApprovalSummary: string | null;
  artifacts: ArtifactDto[];
  totalTokens: number;
  agentTokens: AgentTokenUsage[];
}

export interface JobDetailDto {
  job: Job;
  steps: Step[];
  approvals: Approval[];
  tasks: TaskRecord[];
  snapshots: SnapshotRecord[];
  citations: string[];
  citationHits?: HybridCitationHit[];
  previews: PreviewImageDto[];
  artifacts: ArtifactDto[];
  totalTokens: number;
  agentTokens: AgentTokenUsage[];
  compactionCount: number;
}

export interface RolePack {
  role: RoleId;
  nameVi: string;
  descriptionVi: string;
  apps: string[];
  flows: string[];
  knowledgeTemplates: string[];
}

export interface AppStatusDto {
  name: string;
  displayName: string;
  inRoles: boolean;
  status: "Ready" | "Running" | "NotInstalled" | "NotAvailable" | string;
  source: string;
  version: string | null;
  latestVersion: string | null;
  updateAvailable: boolean;
  repo: string | null;
  upstreamRepo: string | null;
  releaseSource: string | null;
}

export interface AppUpdateItemDto {
  app: string;
  displayName: string;
  fromVersion: string | null;
  toVersion: string;
  source: string;
  repo: string;
}

export interface AppUpdateErrorDto {
  app: string;
  error: string;
}

export interface AppUpdateSummaryDto {
  checked: number;
  updated: AppUpdateItemDto[];
  available: AppUpdateItemDto[];
  upToDate: number;
  failed: AppUpdateErrorDto[];
  checkedAt: string;
}

export interface AppsUpdateEvent {
  phase: "checking" | "completed" | "error" | string;
  summary?: AppUpdateSummaryDto | null;
  error?: string | null;
}

export interface AppIndexUpdatedEvent {
  reason: string;
  addedApps: string[];
  updatedApps: string[];
  removedApps: string[];
  activatedOverrides: number;
  invalidatedCacheEntries: number;
  affectedDomains: string[];
  timestamp: string;
}

export interface LlmModelProfile {
  id: string;
  label: string;
  model: string;
  provider?: string | null;
  baseUrl?: string | null;
  role: string;
  strengths: string;
  supportsVision: boolean;
}

export type ProviderMode =
  | "ollama_cloud"
  | "ollama_local"
  | "scripted"
  | "openai"
  | "openai_compatible"
  | "anthropic"
  | "gemini"
  | "local_bridge"
  | "gateway"
  | "chatgpt_web"
  | "claude_web"
  | "gemini_web"
  | (string & {});

export type WebProviderId = "chatgpt_web" | "claude_web" | "gemini_web";

export type WebProviderStatus =
  | "disconnected"
  | "logging_in"
  | "connected"
  | "requires_attention";

export type WebModelAlias =
  | "web/chatgpt-default"
  | "web/claude-default"
  | "web/gemini-default"
  | `web/chatgpt/${string}`
  | `web/claude/${string}`
  | `web/gemini/${string}`;

export interface WebDiscoveredModel {
  id: string;
  label: string;
  modelAlias: string;
  tier?: string | null;
  isActive?: boolean;
  discovered?: boolean;
}

export interface WebAccountInfo {
  provider: WebProviderId;
  status: WebProviderStatus;
  displayName: string | null;
  lastVerifiedAt: number | null;
  modelAlias: WebModelAlias;
  activeModel?: string | null;
  selectedModel?: string | null;
  availableModels?: WebDiscoveredModel[];
  lastAccountUrl?: string | null;
}

export interface WebProviderAttentionEvent {
  provider: WebProviderId;
  reason: string;
  message: string;
}

export interface LlmRouteFallbackEvent {
  jobId?: string | null;
  fromRouteId: string;
  fromProviderKind?: string;
  fromModel: string;
  toRouteId: string;
  toProviderKind?: string;
  toModel: string;
  reason: string;
  circuitOpened: boolean;
  latencyMs: number;
  timestamp: string;
}

export interface SetupStateDto {
  completed: boolean;
  roles: RoleId[];
  knowledgeDirs: string[];
  providerMode: ProviderMode;
  baseUrl: string;
  model: string;
  visionModel: string | null;
  models: LlmModelProfile[];
  pollSecs: number;
  hasApiKey: boolean;
  allowExternalRead: boolean;
  allowedReadDirs: string[];
  manifestUrl: string | null;
  workspacesDir: string;
  autoUpdateOnStartup: boolean;
  hitlLevel?: HitlLevel;
  fallbackRoutes?: string[];
}

export interface AgentRule {
  id: string;
  name: string;
  scope: string;
  enabled: boolean;
  content: string;
}

export interface CompleteSetupInput {
  roles: RoleId[];
  provider: ProviderMode;
  baseUrl: string;
  model: string;
  apiKey?: string;
  knowledgeDir?: string;
}

export interface VisionStatusDto {
  provider: string;
  primaryModel: string;
  primarySupportsVision: boolean;
  visionModel: string | null;
  visionModelSupportsVision: boolean;
  effectiveVisionReady: boolean;
  warningVi: string | null;
  guidanceVi: string | null;
  recommendedCloudModels: string[];
}

export interface SaveSettingsInput {
  provider: ProviderMode;
  baseUrl: string;
  model: string;
  visionModel?: string;
  models?: LlmModelProfile[];
  pollSecs: number;
  apiKey?: string;
  roles?: RoleId[];
  allowExternalRead?: boolean;
  allowedReadDirs?: string[];
  manifestUrl?: string;
  workspacesDir?: string;
  autoUpdateOnStartup?: boolean;
  hitlLevel?: HitlLevel;
  fallbackRoutes?: string[];
}

export interface ConversationSummaryDto {
  id: string;
  title: string;
  status: JobStatus | string;
  workspace: string;
  inputPath: string | null;
  messageCount: number;
  lastMessage: string;
  createdAt: string;
  updatedAt: string;
  source?: string;
  swarmId?: string | null;
}

export interface KnowledgeHit {
  id: string;
  file_path: string;
  heading: string;
  content: string;
  rank: number;
  tag?: string;
  match_source?: string;
}

export interface ProviderPingResult {
  model: string;
  reply: string;
}

export interface ChatMessageItem {
  role: "system" | "user" | "assistant" | "tool";
  content: string;
  tool_name?: string;
}

export type FlowNodeKind =
  | "trigger"
  | "knowledge"
  | "craft_action"
  | "business_mcp_action"
  | "logic_ai"
  | "human_gate";

export interface FlowNode {
  id: string;
  kind: FlowNodeKind;
  label: string;
  x: number;
  y: number;
  config: Record<string, unknown>;
}

export interface FlowEdge {
  id: string;
  source: string;
  target: string;
  condition?: string | null;
}

export interface FlowGraph {
  id: string;
  name: string;
  description: string;
  tainted_input: boolean;
  nodes: FlowNode[];
  edges: FlowEdge[];
  tool_tiers: Record<string, PermissionTier>;
  updated_at?: string | null;
}

export interface FlowDefinition {
  id: string;
  name: string;
  description: string;
  tainted_input: boolean;
  servers: string[];
  tool_tiers: Record<string, PermissionTier>;
  steps: {
    id: string;
    description: string;
    server: string;
    expected_output: string | null;
  }[];
}

export type McpTransportKind = "stdio" | "streamable_http" | "sse";
export type McpAuthKind = "none" | "api_key" | "bearer" | "o_auth2_pkce";

export interface OAuthConfig {
  auth_url: string;
  token_url: string;
  client_id: string;
  scopes: string[];
  redirect_uri?: string | null;
}

export interface BusinessMcpDto {
  id: string;
  displayName: string;
  transport: McpTransportKind;
  url: string | null;
  command: string;
  args: string[];
  authKind: McpAuthKind;
  authHeader: string | null;
  hasSecret: boolean;
  enabled: boolean;
  oauth: OAuthConfig | null;
}

export interface BusinessMcpToolDto {
  fullName: string;
  name: string;
  description: string;
  tier: PermissionTier;
}

export interface SaveBusinessMcpInput {
  id: string;
  displayName?: string;
  transport: McpTransportKind;
  url?: string;
  command?: string;
  args?: string[];
  authKind: McpAuthKind;
  authHeader?: string;
  secret?: string;
  enabled: boolean;
  oauth?: OAuthConfig;
}

export interface SkillFrontmatter {
  name: string;
  description: string;
  allowedTools: string[];
  tags: string[];
  model: string | null;
  argumentHint: string | null;
  userInvocable: boolean;
  disableModelInvocation: boolean;
  version: string;
  enabled: boolean;
  extra?: Record<string, unknown>;
}

export interface SkillDocument {
  id: string;
  frontmatter: SkillFrontmatter;
  body: string;
  rawMarkdown: string;
  filePath: string;
  source: string;
  updatedAt: string;
}

export interface SaveSkillInput {
  id?: string;
  rawMarkdown?: string;
  frontmatter?: SkillFrontmatter;
  body?: string;
}

export interface SkillImprovementProposal {
  id: string;
  swarmId: string;
  skillName: string;
  isNewSkill: boolean;
  title: string;
  rationale: string;
  diffSummary: string;
  proposedContent: string;
  status: string;
  createdAt: string;
  decidedAt: string | null;
}

export type SwarmStatus =
  | "analyzing"
  | "planning"
  | "executing"
  | "reviewing"
  | "evaluating"
  | "reworking"
  | "improving_skills"
  | "completed"
  | "failed"
  | "cancelled";

export type SwarmAgentRole =
  | "orchestrator"
  | "subagent"
  | "evaluator"
  | "skill_improver";

export type SwarmAgentStatus =
  | "queued"
  | "thinking"
  | "running"
  | "reviewing"
  | "reworking"
  | "completed"
  | "failed"
  | "skipped";

export type SwarmBoardLayer =
  | "session"
  | "orchestrator"
  | "wave"
  | "worker"
  | "evaluator";

export interface SwarmBoardMeta {
  layer?: SwarmBoardLayer;
  sessionTurn?: number;
  round?: number;
  waveIndex?: number;
  parentSwarmId?: string;
  subtaskKey?: string;
  artifactCount?: number;
  beforeTokens?: number;
  afterTokens?: number;
  stageReached?: number | string;
  checkpointRef?: string;
  savedTokens?: number;
  nextAction?: string;
  artifacts?: string[];
  completedSubtasks?: string[];
  verifiedArtifacts?: string[];
  unresolvedFindings?: string[];
}

export interface SessionHandoffPacket {
  jobId: string;
  swarmId: string;
  sessionTurn: number;
  round: number;
  waveIndex?: number | null;
  goal: string;
  completedSubtasks: string[];
  pendingSubtasks: string[];
  verifiedArtifacts: string[];
  unresolvedFindings: string[];
  evaluationScore?: number | null;
  summary: string;
}

export type SwarmMessageKind =
  | "plan"
  | "skill_selected"
  | "dispatch"
  | "progress"
  | "tool_call"
  | "result"
  | "review"
  | "evaluation"
  | "rework"
  | "skill_proposal"
  | "handoff"
  | "compact"
  | "checkpoint"
  | "done"
  | "error";

export interface SwarmPlanTask {
  agentKey: string;
  name: string;
  objective: string;
  assignedSkills: string[];
  servers: string[];
  dependsOn: string[];
  expectedOutputs: string[];
  model?: string | null;
}

export interface SwarmPlan {
  goal: string;
  analysis: string;
  selectedSkills: string[];
  tasks: SwarmPlanTask[];
}

export interface SwarmRun {
  id: string;
  jobId: string;
  userPrompt: string;
  goal: string;
  status: SwarmStatus;
  plan: SwarmPlan | null;
  selectedSkills: string[];
  reworkRound: number;
  maxReworkRounds: number;
  evaluationScore: number | null;
  evaluationSummary: string | null;
  finalOutput: string | null;
  tokenIn: number;
  tokenOut: number;
  createdAt: string;
  updatedAt: string;
}

export interface SwarmAgentNode {
  id: string;
  swarmId: string;
  agentKey: string;
  name: string;
  role: SwarmAgentRole;
  status: SwarmAgentStatus;
  assignedSkills: string[];
  servers: string[];
  dependsOn: string[];
  objective: string;
  model?: string | null;
  attempt: number;
  outputSummary: string | null;
  artifacts: string[];
  error: string | null;
  tokenIn: number;
  tokenOut: number;
  startedAt: string | null;
  finishedAt: string | null;
}

export interface SwarmMessage {
  id: number;
  swarmId: string;
  fromAgent: string;
  toAgent: string;
  kind: SwarmMessageKind;
  content: string;
  metadata: unknown;
  createdAt: string;
}

export interface SwarmDetailDto {
  run: SwarmRun;
  agents: SwarmAgentNode[];
  messages: SwarmMessage[];
  proposals: SkillImprovementProposal[];
}

export interface SwarmBoardFilter {
  layer?: string;
  kind?: SwarmMessageKind;
  round?: number;
  limit?: number;
}

export interface StartSwarmInput {
  prompt: string;
  conversationId?: string;
  inputPath?: string;
  maxReworkRounds?: number;
  skillHints?: string[];
  autoApplySkillImprovements?: boolean;
}

export interface RerunSwarmInput {
  swarmId: string;
  maxReworkRounds?: number;
  skillHints?: string[];
  autoApplySkillImprovements?: boolean;
}

// ---- Session 8: Agent Stream Events, Checkpoints, HITL, MCP Inventory & LLM Gateway ----

export interface ExecutionPlan {
  task_summary: string;
  steps: string[];
  target_domains: string[];
}

export interface ChatLogEntry {
  id: number;
  session_id: string;
  turn_no: number;
  role: string;
  content: string;
  tool_name: string | null;
  tool_args_json: string | null;
  tool_result_summary: string | null;
  is_error: boolean;
  latency_ms: number;
  created_at: string;
  effective_provider?: string | null;
  effective_model?: string | null;
  requested_route?: string | null;
  fallback_reason?: string | null;
}

export type AgentStreamEvent =
  | {
      kind: "thought";
      jobId: string;
      messageIndex: number;
      role: string;
      content: string;
      timestamp: string;
    }
  | {
      kind: "thoughtDelta";
      jobId: string;
      messageIndex: number;
      role: string;
      delta: string;
      timestamp: string;
    }
  | {
      kind: "planCommitted";
      jobId: string;
      plan: ExecutionPlan;
      stepIndex: number;
      timestamp: string;
    }
  | {
      kind: "toolCall";
      jobId: string;
      stepNo: number;
      toolName: string;
      phase: string;
      status: string;
      latencyMs: number;
      resultSummary?: string | null;
      timestamp: string;
    }
  | {
      kind: "tokenUsage";
      jobId: string;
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
  | {
      kind: "checkpointProgress";
      jobId: string;
      checkpointId: number;
      stepIndex: number;
      status: string;
      activeTools: string[];
      tempFiles: string[];
      hasHandoff: boolean;
      timestamp: string;
    }
  | {
      kind: "requireApproval";
      jobId: string;
      approvalId: string;
      stepId: string;
      toolName: string;
      argsJson: string;
      summary: string;
      approvalKind?: ApprovalKind;
      isDestructive: boolean;
      snapshots: SnapshotRecord[];
      timestamp: string;
    }
  | {
      kind: "statusChanged";
      jobId: string;
      status: string;
      error?: string | null;
      timestamp: string;
    }
  | {
      kind: "optimizationSuggested";
      jobId: string;
      proposalId: string;
      targetToolFullName: string;
      humanReadableSummary: string;
      proposedTags: string[];
      confidence: number;
      timestamp: string;
    }
  | {
      kind: "routeFallback";
      jobId: string;
      fromRouteId: string;
      fromModel: string;
      toRouteId: string;
      toModel: string;
      reason: string;
      circuitOpened: boolean;
      latencyMs: number;
      timestamp: string;
    };

export interface SendMessageResponse {
  jobId: string;
  status: string;
}

export interface RollbackSnapshotResponse {
  jobId: string;
  status: string;
  restoredFiles: string[];
}

export interface TaskCheckpointRecord {
  id: number;
  task_id: string;
  step_index: number;
  plan_json: string | null;
  active_session_tools_json: string;
  temp_files_json: string;
  handoff_state_json: string | null;
  status: string;
  created_at: string;
  updated_at: string;
}

export interface TaskCheckpointDto {
  id: number;
  taskId: string;
  taskTitle: string;
  jobStatus: string;
  stepIndex: number;
  plan: ExecutionPlan | null;
  activeSessionTools: string[];
  tempFiles: string[];
  hasHandoff: boolean;
  status: string;
  createdAt: string;
  updatedAt: string;
  resumable: boolean;
}

export interface PendingApprovalDto {
  approval: Approval;
  approvalKind?: ApprovalKind;
  isDestructive: boolean;
  snapshots: SnapshotRecord[];
}

export interface SessionHistoryDto {
  sessionId: string;
  job: Job;
  detail: JobDetailDto;
  chatLogs: ChatLogEntry[];
  latestCheckpoint: TaskCheckpointRecord | null;
  pendingApproval: PendingApprovalDto | null;
}

export interface SyncedToolItemDto {
  fullName: string;
  serverId: string;
  domain: string | null;
  description: string;
  isCore: boolean;
  isDestructive: boolean;
  tags: string[];
}

export interface SyncedToolsInventoryDto {
  indexPath: string;
  indexSizeBytes: number;
  routingCachePath: string;
  routingCacheExists: boolean;
  embedderId: string;
  totalTools: number;
  domains: Record<string, number>;
  tools: SyncedToolItemDto[];
}

export interface SyncToolsReport {
  serversSynced: string[];
  serverCounts: Record<string, number>;
  failedServers: [string, string][];
  totalTools: number;
  embedderId: string;
  embeddingDim: number;
  indexPath: string;
  indexSizeBytes: number;
  overridesApplied: number;
}

export interface ToolsIndexUpdatedEvent {
  reason: string;
  totalTools: number;
}

export interface RoutingDiagnosticRow {
  rank: number;
  full_name: string;
  server_id: string;
  raw_name: string;
  domain: string | null;
  semantic_score: number;
  keyword_score: number;
  domain_bonus: number;
  total_score: number;
  is_core: boolean;
  is_destructive: boolean;
  description: string;
  matched_terms: string[];
  warnings: string[];
}

export interface RoutingDiagnosticReport {
  query: string;
  inferred_domains: string[];
  filter_domain: string | null;
  index_total_tools: number;
  embedder_id: string;
  latency_us: number;
  top_k: number;
  rows: RoutingDiagnosticRow[];
  overlap_warnings: string[];
}

export interface RoutingDiagnosticDto {
  report: RoutingDiagnosticReport;
  formattedTable: string;
}

export interface McpProcessStatusDto {
  serverId: string;
  displayName: string;
  transport: string;
  enabled: boolean;
  alive: boolean;
  idleSecs: number;
  restartCount: number;
  toolsCached: number;
  syncedToolCount: number;
  pingOk: boolean | null;
  pid: number | null;
  memoryKb: number | null;
}

export interface GatewayRouteInfoDto {
  id: string;
  provider: string;
  model: string;
  baseUrl: string | null;
  isPrimary: boolean;
  isFallback: boolean;
  hasApiKey: boolean;
  circuitOpen?: boolean;
}

export interface LlmGatewayStatusDto {
  activeProvider: string;
  activeModel: string;
  activeRouteId: string | null;
  gatewayEnabled: boolean;
  routes: GatewayRouteInfoDto[];
  fallbackRoutes: string[];
  totalInputTokens: number;
  totalOutputTokens: number;
  totalCostUsd: number;
  ledgerCalls: number;
  effectiveProvider?: string | null;
  effectiveModel?: string | null;
  requestedRoute?: string | null;
  fallbackUsed?: boolean | null;
  fallbackReason?: string | null;
  costPerTaskUsd?: number | null;
  passK?: number | null;
  passKTrials?: number | null;
}

// ---- Session 9: One-Click Self-Tuning Routing Proposals ----

export type RoutingProposalStatus = "pending" | "approved" | "rejected" | "reverted";
export type FrictionSignalKind = "retrieval_miss" | "validation_retry" | "user_correction";

export interface ImprovementProposalDto {
  proposalId: string;
  jobId: string | null;
  signalKind: FrictionSignalKind;
  userIntentSample: string;
  targetToolFullName: string;
  humanReadableSummary: string;
  proposedTags: string[];
  proposedAppendDescription: string;
  confidence: number;
  status: RoutingProposalStatus;
  createdAt: string;
}

export interface ImprovementProposalsListDto {
  proposals: ImprovementProposalDto[];
  historyCount: number;
  canUndo: boolean;
}

export interface ApplyImprovementReportDto {
  proposal: ImprovementProposalDto;
  snapshotId: string;
  addedTags: string[];
  updatedDescription: boolean;
  totalToolsReindexed: number;
  routingCacheWarmed: boolean;
}

export interface RevertImprovementReportDto {
  revertedSnapshotId: string;
  revertedProposalId: string | null;
  restoredOverrides: boolean;
  restoredRoutingCache: boolean;
  totalToolsReloaded: number;
  remainingHistoryCount: number;
}

// ---- Session 10: Optimization Pack (.eaa-opt) Export, Preview & Import ----

export type OptimizationPackMergeMode = "merge" | "replace";
export type EmbedderCompatibility =
  | "exact_match"
  | "compatible_reembed_required"
  | "unknown";
export type PackToolDiffKind = "added" | "updated" | "removed" | "unchanged";

export interface PackToolDiffItemDto {
  displayName: string;
  changeKind: PackToolDiffKind;
  addedTags: string[];
  removedTags: string[];
  descriptionChanged: boolean;
  flagsChanged: boolean;
  humanSummary: string;
}

export interface ExportOptimizationPackDto {
  outputPath: string;
  fileSizeBytes: number;
  packName: string;
  packDescription: string;
  author: string;
  createdAt: string;
  formatVersion: number;
  embedderFingerprint: string;
  toolOverrideCount: number;
  routingHintCount: number;
  humanSummary: string;
}

export interface PreviewOptimizationPackDto {
  packPath: string;
  packName: string;
  packDescription: string;
  author: string;
  createdAt: string;
  formatVersion: number;
  sha256Verified: boolean;
  packEmbedderFingerprint: string;
  localEmbedderFingerprint: string;
  embedderCompatibility: EmbedderCompatibility;
  compatibilityWarning: string | null;
  mergeMode: OptimizationPackMergeMode;
  addedTools: number;
  updatedTools: number;
  removedTools: number;
  unchangedTools: number;
  totalAddedTags: number;
  totalRemovedTags: number;
  items: PackToolDiffItemDto[];
  routingHintsCount: number;
  routingHintsPreview: string[];
  coveredDomains: string[];
  humanSummary: string;
}

export interface ImportOptimizationPackDto {
  packPath: string;
  packName: string;
  mergeMode: OptimizationPackMergeMode;
  snapshotId: string;
  sha256Verified: boolean;
  embedderCompatibility: EmbedderCompatibility;
  compatibilityWarning: string | null;
  addedTools: number;
  updatedTools: number;
  removedTools: number;
  totalAddedTags: number;
  totalOverridesAfter: number;
  totalToolsReindexed: number;
  routingHintsApplied: number;
  routingCacheWarmed: boolean;
  historyCount: number;
  humanSummary: string;
}

// ---- Phase 4: Dual-DB Knowledge Base & Hybrid RAG Citations ----

export interface HybridCitationHit {
  chunk_id: number;
  chunk_uid: string;
  doc_id: string;
  workspace_id: string;
  file_path: string;
  file_name: string;
  app_source: string;
  structural_path: string;
  heading: string;
  content: string;
  tag: string;
  rrf_score: number;
  fts_rank: number | null;
  vec_rank: number | null;
  source_type?: string;
  source_url?: string | null;
  domain?: string | null;
}

export interface KbWorkspaceProgressDto {
  id: string;
  name: string;
  rootPath: string | null;
  description: string;
  createdAt: string;
  updatedAt: string;
  totalDocs: number;
  totalChunks: number;
  indexed: number;
  pendingCli: number;
  indexing: number;
  failed: number;
  stale: number;
  missingCliApps: string[];
}

export interface KbAddWatchFolderResponse {
  workspace: KbWorkspaceProgressDto;
  queuedBackground: boolean;
  filesDiscovered: number;
}

export interface KbIndexingQueueItemDto {
  id: number;
  docId: string | null;
  workspaceId: string;
  filePath: string;
  requiredApp: string;
  reason: string;
  status: string;
  retryCount: number;
  lastError: string | null;
  enqueuedAt: string;
  updatedAt: string;
}

export interface KbIndexingProgressDto {
  workspaceId: string | null;
  totalDocs: number;
  totalChunks: number;
  indexed: number;
  pendingCli: number;
  indexing: number;
  failed: number;
  stale: number;
  missingCliApps: string[];
  pendingQueue: KbIndexingQueueItemDto[];
}

export interface KbBackupResponse {
  path: string;
  mode: "live" | "compacted";
  sizeBytes: number;
  blake3Hash: string;
}

export interface KbExportResponse {
  bundlePath: string;
  scope: string;
  workspaceIds: string[];
  docCount: number;
  chunkCount: number;
  bundleSizeBytes: number;
  sqliteBlake3: string;
  createdAt: string;
}

export interface KbRestoreResponse {
  preRestoreSnapshotPath: string;
  workspacesRestored: number;
  docsRestored: number;
  chunksRestored: number;
  embedderMismatchWarning: string | null;
}

export interface KbMergeResponse {
  docsInserted: number;
  docsSkippedDedup: number;
  docsUpdated: number;
  chunksInserted: number;
  reembedQueued: number;
  preMergeSnapshotPath: string;
}

export interface KbIndexingUpdatedEvent {
  workspaceId: string | null;
  reason: string;
}

export interface KbDocumentDto {
  id: string;
  workspaceId: string;
  filePath: string;
  relPath: string | null;
  fileName: string;
  ext: string;
  appSource: string;
  blake3Hash: string;
  sizeBytes: number;
  mtimeSecs: number;
  tag: string;
  indexStatus: string;
  requiredApp: string | null;
  errorMessage: string | null;
  chunkCount: number;
  indexedAt: string | null;
  createdAt: string;
  updatedAt: string;
  sourceType: string;
  sourceUrl: string | null;
  domain: string | null;
}

export interface KbDocumentListPageDto {
  items: KbDocumentDto[];
  total: number;
}

export interface KbChunkDto {
  id: number;
  chunkUid: string;
  docId: string;
  workspaceId: string;
  chunkIndex: number;
  structuralPath: string;
  heading: string;
  content: string;
  tokenEstimate: number;
  charCount: number;
  metadataJson: string | null;
  createdAt: string;
}

export interface KbHealthDto {
  totalWorkspaces: number;
  totalDocuments: number;
  indexedDocuments: number;
  failedDocuments: number;
  pendingCliDocuments: number;
  totalChunks: number;
  totalVecRows: number;
  totalFtsRows: number;
  orphanVecRows: number;
  embedderId: string;
  embedderDim: number;
  healthy: boolean;
}

export interface KbRepairDto {
  orphanVecsRemoved: number;
  ftsRebuilt: boolean;
  docCountsReconciled: number;
}

export interface KbAddFileResultDto {
  docId: string;
  status: string;
  totalChunks: number;
  embeddedChunks: number;
  reusedChunks: number;
  requiredApp: string | null;
}

export interface KbListDocumentsParams {
  workspaceId?: string | null;
  status?: string | null;
  tag?: string | null;
  sourceType?: string | null;
  query?: string | null;
  limit?: number | null;
  offset?: number | null;
}

export interface KbAddManualNoteInput {
  workspaceId: string;
  title: string;
  content: string;
  tag?: string | null;
  sourceKind?: string | null;
}

export interface KbUpdateDocumentMetadataInput {
  docId: string;
  title?: string | null;
  tag?: string | null;
  workspaceId?: string | null;
}

export interface KbUpdateDocumentContentInput {
  docId: string;
  content: string;
  title?: string | null;
  tag?: string | null;
}

export interface KbUpdateChunkInput {
  chunkId: number;
  heading?: string | null;
  content: string;
}

export interface KbRenameWorkspaceInput {
  workspaceId: string;
  name: string;
  description?: string | null;
}

// ---- Phase 4: Web Research & Deep Research ----

export type ResearchStage =
  | "decomposing_queries"
  | "searching"
  | "fetching"
  | "indexing"
  | "synthesizing"
  | "exporting"
  | "completed"
  | (string & {});

export interface ResearchSourceCardDto {
  docId: string;
  citationIndex: number;
  title: string;
  domain: string;
  url: string;
  faviconUrl: string | null;
  snippet: string;
  savedToWorkspace: boolean;
  expiresAt: string | null;
}

export interface ResearchProgressEvent {
  jobId: string;
  stage: ResearchStage;
  message: string;
  queriesDone: number;
  queriesTotal: number;
  urlsFetched: number;
  urlsTotal: number;
  chunksIndexed: number;
  contradictions: number;
  sources: ResearchSourceCardDto[];
}

export interface ResearchProviderDto {
  providerId: string;
  enabled: boolean;
  endpointUrl: string | null;
  priority: number;
  defaultTtlHours: number;
  hasApiKey: boolean;
  updatedAt: string;
}

export interface SaveResearchProviderInput {
  providerId: string;
  enabled: boolean;
  endpointUrl?: string | null;
  priority?: number | null;
  defaultTtlHours?: number | null;
  apiKey?: string | null;
}

export interface ResearchProviderDiagnosticDto {
  providerId: string;
  kind: string;
  enabled: boolean;
  activeInRouter: boolean;
  hasApiKey: boolean;
  endpointUrl: string | null;
  priority: number;
  coolingDown: boolean;
  source: string;
}

export interface ResearchConnectivityDiagnosticDto {
  routeOrder: string[];
  providers: ResearchProviderDiagnosticDto[];
  ollamaApiKeyPresent: boolean;
  proxyConfigured: boolean;
  proxyEnvVars: string[];
  noProxyConfigured: boolean;
  hiddenBrowserAttached: boolean;
  probeStatus: string;
  probeProvider: string | null;
  probeLatencyMs: number | null;
  probeResultCount: number | null;
  probeError: string | null;
  warnings: string[];
}

export interface SearchResultItemDto {
  url: string;
  canonicalUrl: string;
  title: string;
  snippet: string;
  content: string | null;
  domain: string;
  publishedAt: string | null;
  score: number | null;
  provider: string;
}

export interface SearchTelemetryDto {
  provider: string;
  providerId: string;
  queryCount: number;
  latencyMs: number;
  resultCount: number;
  fallbackUsed: boolean;
  dedupedCount: number;
}

export interface SearchResponseDto {
  results: SearchResultItemDto[];
  telemetry: SearchTelemetryDto;
  warnings: string[];
}

export interface WebReadUrlDocumentDto {
  docId: string;
  url: string;
  finalUrl: string;
  canonicalUrl: string;
  title: string;
  domain: string;
  contentType: string;
  markdown: string;
  chunksIndexed: number;
  savedToWorkspace: boolean;
  fetchedAt: string;
}

export interface WebReadUrlErrorDto {
  url: string;
  error: string;
}

export interface WebReadUrlsResponseDto {
  documents: WebReadUrlDocumentDto[];
  sources: ResearchSourceCardDto[];
  errors: WebReadUrlErrorDto[];
}

export interface ContradictionNoteDto {
  claim: string;
  sources: string[];
  summary: string;
}

export interface DeepResearchReportDto {
  topic: string;
  queries: string[];
  markdownReport: string;
  sources: ResearchSourceCardDto[];
  contradictions: ContradictionNoteDto[];
  chunksIndexed: number;
  searchTelemetry: SearchTelemetryDto;
  exportArtifactPath: string | null;
}

export interface DeepResearchInput {
  topic: string;
  depth?: "quick" | "deep";
  maxSources?: number;
  saveToWorkspace?: boolean;
  workspaceId?: string | null;
  ttlHours?: number | null;
  exportFormat?: "docx" | "xlsx" | "pptx" | null;
  allowPdfHandoff?: boolean;
}

// ---- EAA Desktop Self-Updater ----

export type EaaUpdatePhase =
  | "idle"
  | "checking"
  | "up_to_date"
  | "available"
  | "downloading"
  | "ready_to_install"
  | "installing"
  | "error";

export interface EaaUpdateInfo {
  currentVersion: string;
  latestVersion: string;
  tagName: string;
  releaseName: string;
  releaseUrl: string;
  publishedAt: string | null;
  changelogItems: string[];
  releaseNotes: string;
  assetName: string | null;
  assetDownloadUrl: string | null;
  assetSizeBytes: number | null;
  sha256Expected: string | null;
  signatureUrl?: string | null;
  signatureB64?: string | null;
  downloadedPath: string | null;
  updateAvailable: boolean;
}

export interface EaaUpdateEvent {
  phase: EaaUpdatePhase;
  info: EaaUpdateInfo | null;
  downloadedBytes: number;
  totalBytes: number | null;
  error: string | null;
}

export interface EaaUpdateSettingsDto {
  enabled: boolean;
  autoDownload: boolean;
  checkIntervalMins: number;
  githubRepo: string;
  dismissedVersion: string | null;
  currentVersion: string;
}

export interface SaveEaaUpdateSettingsInput {
  enabled: boolean;
  autoDownload: boolean;
  checkIntervalMins: number;
  githubRepo: string;
}

// ---- Session 13: Local Model Readiness & Hybrid Agent Debug ----

export type GpuVendor = "intel" | "amd" | "nvidia" | "apple" | "other";

export interface GpuInfo {
  name: string;
  vendor: GpuVendor;
  vramMb: number | null;
  vramGb: number | null;
  isDiscrete: boolean;
  isUnifiedMemory: boolean;
}

export interface HardwareProfile {
  os: string;
  cpuBrand: string;
  logicalCores: number;
  totalRamMb: number;
  availableRamMb: number | null;
  totalRamGb: number;
  availableRamGb: number | null;
  gpus: GpuInfo[];
  maxDiscreteVramMb: number | null;
  hasDiscreteGpu: boolean;
}

export type LocalRuntimeKind = "ollama" | "llama_cpp" | "vllm" | "open_ai_compatible";
export type LocalRuntimeStatusKind = "running" | "not_running" | "not_installed";

export interface LocalModelInfo {
  id: string;
  name: string;
  runtime: LocalRuntimeKind;
  sizeBytes: number | null;
  parameterSize: string | null;
  quantization: string | null;
  supportsNativeToolCalling: boolean;
  toolCallingSource: string;
  defaultNumCtx: number | null;
  supportsVision: boolean;
}

export interface LocalRuntimeEndpointStatus {
  kind: LocalRuntimeKind;
  name: string;
  url: string;
  installed: boolean | null;
  version: string | null;
  status: LocalRuntimeStatusKind;
  models: LocalModelInfo[];
  note: string | null;
}

export interface LocalReadinessPreset {
  id: string;
  label: string;
  recommendedDefaultMode: string;
  recommendedModelTier: string;
  recommendedVisionTier: string | null;
  recommendedNumCtxMin: number;
  recommendedNumCtxMax: number;
  recommendedWebModels: string[];
  webLlmNote: string;
  rationale: string;
}

export interface NumCtxWarning {
  scope: string;
  model: string;
  activeNumCtx: number;
  recommendedMinCtx: number;
  severity: string;
  message: string;
}

export interface LocalReadinessReportDto {
  checkedAt: string;
  hardware: HardwareProfile;
  runtimes: LocalRuntimeEndpointStatus[];
  preset: LocalReadinessPreset;
  anyLocalRuntimeRunning: boolean;
  availableLocalModelsCount: number;
  webLlmReadyNote: string;
  activeProvider: string;
  activeModel: string;
  effectiveProvider: string;
  effectiveModel: string;
  requestedRoute: string | null;
  fallbackChain: string[];
  fallbackUsed: boolean;
  fallbackReason: string | null;
  isLocalModel: boolean;
  isWebLlm: boolean;
  activeNumCtx: number | null;
  numCtxWarnings: NumCtxWarning[];
  prefixCacheStable: boolean;
  prefixStatus: string;
  compactTriggerRatio: number;
  effectiveCompactTriggerRatio: number;
}

export const api = {
  getSetupState: () => invoke<SetupStateDto>("get_setup_state"),
  listRoles: () => invoke<RolePack[]>("list_roles"),
  completeSetup: (input: CompleteSetupInput) =>
    invoke<AppStatusDto[]>("complete_setup", { input }),
  llmPing: () => invoke<ProviderPingResult>("llm_ping"),
  checkVisionStatus: () => invoke<VisionStatusDto>("check_vision_status"),
  listApps: () => invoke<AppStatusDto[]>("list_apps"),
  installApp: (app: string, manifestPath?: string) =>
    invoke<AppStatusDto>("install_app", { app, manifestPath }),
  uninstallApp: (app: string) => invoke<void>("uninstall_app", { app }),
  checkAppUpdates: () => invoke<AppUpdateSummaryDto>("check_app_updates"),
  updateApp: (app: string) => invoke<AppStatusDto>("update_app", { app }),
  updateAllApps: () => invoke<AppUpdateSummaryDto>("update_all_apps"),
  listJobs: () => invoke<JobCardDto[]>("list_jobs"),
  getJobDetail: (jobId: string) => invoke<JobDetailDto>("get_job_detail", { jobId }),
  startFlow1: (inputPath: string) => invoke<string>("start_flow1", { inputPath }),
  checkMail: () => invoke<string[]>("check_mail"),
  listConversations: () => invoke<ConversationSummaryDto[]>("list_conversations"),
  renameConversation: (jobId: string, title: string) =>
    invoke<void>("rename_conversation", { jobId, title }),
  deleteConversation: (jobId: string) => invoke<void>("delete_conversation", { jobId }),
  approveJob: (jobId: string, note?: string) =>
    invoke<Job>("approve_job", { jobId, note }),
  rejectJob: (jobId: string, note?: string) =>
    invoke<Job>("reject_job", { jobId, note }),
  rollbackJob: (jobId: string) => invoke<string[]>("rollback_job", { jobId }),
  pauseJob: (jobId: string) => invoke<Job>("pause_job", { jobId }),
  resumeJob: (jobId: string) => invoke<void>("resume_job", { jobId }),
  cancelJob: (jobId: string) => invoke<Job>("cancel_job", { jobId }),
  retryJob: (jobId: string) => invoke<void>("retry_job", { jobId }),
  assignTask: (taskId: string, assignee: string) =>
    invoke<void>("assign_task", { taskId, assignee }),
  listFlows: () => invoke<FlowGraph[]>("list_flows"),
  saveFlow: (graph: FlowGraph) => invoke<FlowDefinition>("save_flow", { graph }),
  deleteFlow: (id: string) => invoke<void>("delete_flow", { id }),
  exportFlow: (id: string, format: "json" | "yaml") =>
    invoke<string>("export_flow", { id, format }),
  importFlow: (raw: string, format?: "json" | "yaml") =>
    invoke<FlowGraph>("import_flow", { raw, format }),
  writeFlowExportFile: (filePath: string, content: string) =>
    invoke<void>("write_flow_export_file", { filePath, content }),
  startFlow: (flowId: string, inputPath?: string, prompt?: string) =>
    invoke<string>("start_flow", { flowId, inputPath, prompt }),
  convertJobToFlow: (jobId: string, name?: string) =>
    invoke<FlowGraph>("convert_job_to_flow", { jobId, name }),
  listBusinessMcps: () => invoke<BusinessMcpDto[]>("list_business_mcps"),
  saveBusinessMcp: (input: SaveBusinessMcpInput) =>
    invoke<BusinessMcpDto>("save_business_mcp", { input }),
  deleteBusinessMcp: (id: string) => invoke<void>("delete_business_mcp", { id }),
  testBusinessMcp: (id: string) =>
    invoke<BusinessMcpToolDto[]>("test_business_mcp", { id }),
  setToolPolicy: (toolName: string, tier: PermissionTier) =>
    invoke<void>("set_tool_policy", { toolName, tier }),
  getSettings: () => invoke<SetupStateDto>("get_settings"),
  saveSettings: (input: SaveSettingsInput) =>
    invoke<SetupStateDto>("save_settings", { input }),
  openFileInCraft: (filePath: string) =>
    invoke<string>("open_file_in_craft", { filePath }),
  launchCraftApp: (app: string) => invoke<string>("launch_craft_app", { app }),
  listAgentRules: () => invoke<AgentRule[]>("list_agent_rules"),
  saveAgentRules: (rules: AgentRule[]) => invoke<void>("save_agent_rules", { rules }),
  resetAgentRules: () => invoke<AgentRule[]>("reset_agent_rules"),
  listSkills: () => invoke<SkillDocument[]>("list_skills"),
  getSkill: (id: string) => invoke<SkillDocument>("get_skill", { id }),
  saveSkill: (input: SaveSkillInput) => invoke<SkillDocument>("save_skill", { input }),
  deleteSkill: (id: string) => invoke<void>("delete_skill", { id }),
  importSkillFile: (filePath: string) =>
    invoke<SkillDocument>("import_skill_file", { filePath }),
  resetDefaultSkills: () => invoke<SkillDocument[]>("reset_default_skills"),
  listSkillProposals: (swarmId?: string) =>
    invoke<SkillImprovementProposal[]>("list_skill_proposals", { swarmId }),
  applySkillProposal: (proposalId: string) =>
    invoke<SkillDocument>("apply_skill_proposal", { proposalId }),
  dismissSkillProposal: (proposalId: string) =>
    invoke<void>("dismiss_skill_proposal", { proposalId }),
  updateSkillProposal: (proposalId: string, proposedContent: string, title?: string) =>
    invoke<SkillImprovementProposal>("update_skill_proposal", {
      proposalId,
      proposedContent,
      title,
    }),
  startSwarm: (input: StartSwarmInput) => invoke<SwarmRun>("start_swarm", { input }),
  rerunSwarm: (input: RerunSwarmInput) => invoke<SwarmRun>("rerun_swarm", { input }),
  listSwarmRuns: () => invoke<SwarmRun[]>("list_swarm_runs"),
  getSwarmDetail: (swarmId: string) =>
    invoke<SwarmDetailDto>("get_swarm_detail", { swarmId }),
  listSwarmBoardMessages: (swarmId: string, filter?: SwarmBoardFilter) =>
    invoke<SwarmMessage[]>("list_swarm_board_messages", {
      swarmId,
      layer: filter?.layer,
      kind: filter?.kind,
      round: filter?.round,
      limit: filter?.limit,
    }),
  getSwarmByJob: (jobId: string) => invoke<SwarmRun | null>("get_swarm_by_job", { jobId }),
  cancelSwarm: (swarmId: string) => invoke<SwarmRun>("cancel_swarm", { swarmId }),
  listJobArtifacts: (jobId: string) => invoke<ArtifactDto[]>("list_job_artifacts", { jobId }),
  readArtifactPreview: (filePath: string) =>
    invoke<ArtifactPreviewDto>("read_artifact_preview", { filePath }),
  exportMarkdownToDocx: (
    filePath: string,
    outputPath?: string | null,
    templatePath?: string | null
  ) =>
    invoke<ArtifactDto>("export_markdown_to_docx", {
      filePath,
      outputPath: outputPath ?? null,
      templatePath: templatePath ?? null,
    }),
  revealArtifactInFolder: (filePath: string) =>
    invoke<void>("reveal_artifact_in_folder", { filePath }),
  editArtifactWithEaa: (
    filePath: string,
    instruction: string,
    conversationId?: string,
  ) =>
    invoke<string>("edit_artifact_with_eaa", {
      conversationId,
      filePath,
      instruction,
    }),

  // ---- Session 8 Commands ----
  sendMessage: (
    text: string,
    conversationId?: string,
    inputPath?: string,
    routeId?: string,
  ) =>
    invoke<SendMessageResponse>("send_message", {
      text,
      conversationId,
      inputPath,
      routeId,
    }),
  getSessionHistory: (sessionId: string) =>
    invoke<SessionHistoryDto>("get_session_history", { sessionId }),
  approveDestructiveAction: (jobId: string, note?: string) =>
    invoke<Job>("approve_destructive_action", { jobId, note }),
  rollbackSnapshot: (jobId: string, rejectPending?: boolean, note?: string) =>
    invoke<RollbackSnapshotResponse>("rollback_snapshot", {
      jobId,
      rejectPending,
      note,
    }),
  listSyncedTools: (domainFilter?: string, query?: string) =>
    invoke<SyncedToolsInventoryDto>("list_synced_tools", {
      domainFilter,
      query,
    }),
  diagnoseToolRouting: (prompt: string, topK?: number, domain?: string) =>
    invoke<RoutingDiagnosticDto>("diagnose_tool_routing", {
      prompt,
      topK,
      domain,
    }),
  inspectMcpProcesses: () =>
    invoke<McpProcessStatusDto[]>("inspect_mcp_processes"),
  syncMcpTools: (
    servers?: string[],
    appsConfigPath?: string,
    overridesPath?: string,
  ) =>
    invoke<SyncToolsReport>("sync_mcp_tools", {
      servers,
      appsConfigPath,
      overridesPath,
    }),
  getLlmGatewayStatus: () =>
    invoke<LlmGatewayStatusDto>("get_llm_gateway_status"),
  probeLocalReadiness: () =>
    invoke<LocalReadinessReportDto>("probe_local_readiness"),
  switchLlmRoute: (routeIdOrProvider: string, model?: string) =>
    invoke<LlmGatewayStatusDto>("switch_llm_route", {
      routeIdOrProvider,
      model,
    }),
  listTaskCheckpoints: (taskId?: string) =>
    invoke<TaskCheckpointDto[]>("list_task_checkpoints", { taskId }),
  resumeTaskCheckpoint: (jobId: string) =>
    invoke<Job>("resume_task_checkpoint", { jobId }),

  // ---- Session 9 Commands ----
  listImprovementProposals: (status?: RoutingProposalStatus) =>
    invoke<ImprovementProposalsListDto>("list_improvement_proposals", { status }),
  approveImprovementProposal: (proposalId: string) =>
    invoke<ApplyImprovementReportDto>("approve_improvement_proposal", { proposalId }),
  rejectImprovementProposal: (proposalId: string) =>
    invoke<ImprovementProposalDto>("reject_improvement_proposal", { proposalId }),
  revertLastImprovement: () =>
    invoke<RevertImprovementReportDto>("revert_last_improvement"),

  // ---- Session 10 Commands ----
  exportOptimizationPack: (
    outputPath: string,
    name?: string,
    description?: string,
    author?: string,
    includeRoutingHints?: boolean,
  ) =>
    invoke<ExportOptimizationPackDto>("export_optimization_pack", {
      outputPath,
      name,
      description,
      author,
      includeRoutingHints,
    }),
  previewOptimizationPack: (
    packPath: string,
    mergeMode?: OptimizationPackMergeMode,
  ) =>
    invoke<PreviewOptimizationPackDto>("preview_optimization_pack", {
      packPath,
      mergeMode,
    }),
  importOptimizationPack: (
    packPath: string,
    mergeMode?: OptimizationPackMergeMode,
  ) =>
    invoke<ImportOptimizationPackDto>("import_optimization_pack", {
      packPath,
      mergeMode,
    }),

  // ---- Phase 4: Knowledge Base Management & Hybrid RAG Commands ----
  kbAddWatchFolder: (folderPath: string, workspaceName?: string | null) =>
    invoke<KbAddWatchFolderResponse>("kb_add_watch_folder", {
      folderPath,
      workspaceName: workspaceName ?? null,
    }),
  kbRemoveWatchFolder: (workspaceId: string) =>
    invoke<boolean>("kb_remove_watch_folder", { workspaceId }),
  kbListWorkspaces: () => invoke<KbWorkspaceProgressDto[]>("kb_list_workspaces"),
  kbGetIndexingProgress: (workspaceId?: string | null) =>
    invoke<KbIndexingProgressDto>("kb_get_indexing_progress", {
      workspaceId: workspaceId ?? null,
    }),
  kbHybridSearch: (
    query: string,
    workspaceId?: string | null,
    topK?: number | null,
    tagFilter?: string | null,
    sourceTypeFilter?: string | null,
  ) =>
    invoke<HybridCitationHit[]>("kb_hybrid_search", {
      query,
      workspaceId: workspaceId ?? null,
      topK: topK ?? null,
      tagFilter: tagFilter ?? null,
      sourceTypeFilter: sourceTypeFilter ?? null,
    }),
  kbListDocuments: (params: KbListDocumentsParams = {}) =>
    invoke<KbDocumentListPageDto>("kb_list_documents", {
      workspaceId: params.workspaceId ?? null,
      status: params.status ?? null,
      tag: params.tag ?? null,
      sourceType: params.sourceType ?? null,
      query: params.query ?? null,
      limit: params.limit ?? null,
      offset: params.offset ?? null,
    }),
  kbGetDocumentChunks: (docId: string) =>
    invoke<KbChunkDto[]>("kb_get_document_chunks", { docId }),
  kbAddFile: (
    filePath: string,
    workspaceId?: string | null,
    tag?: string | null,
  ) =>
    invoke<KbAddFileResultDto>("kb_add_file", {
      filePath,
      workspaceId: workspaceId ?? null,
      tag: tag ?? null,
    }),
  kbAddManualNote: (input: KbAddManualNoteInput) =>
    invoke<KbDocumentDto>("kb_add_manual_note", {
      workspaceId: input.workspaceId,
      title: input.title,
      content: input.content,
      tag: input.tag ?? null,
      sourceKind: input.sourceKind ?? null,
    }),
  kbUpdateDocumentMetadata: (input: KbUpdateDocumentMetadataInput) =>
    invoke<KbDocumentDto>("kb_update_document_metadata", {
      docId: input.docId,
      title: input.title ?? null,
      tag: input.tag ?? null,
      workspaceId: input.workspaceId ?? null,
    }),
  kbUpdateDocumentContent: (input: KbUpdateDocumentContentInput) =>
    invoke<KbDocumentDto>("kb_update_document_content", {
      docId: input.docId,
      content: input.content,
      title: input.title ?? null,
      tag: input.tag ?? null,
    }),
  kbUpdateChunk: (input: KbUpdateChunkInput) =>
    invoke<KbChunkDto>("kb_update_chunk", {
      chunkId: input.chunkId,
      heading: input.heading ?? null,
      content: input.content,
    }),
  kbDeleteDocument: (docId: string) =>
    invoke<boolean>("kb_delete_document", { docId }),
  kbDeleteChunk: (chunkId: number) =>
    invoke<boolean>("kb_delete_chunk", { chunkId }),
  kbReindexDocument: (docId: string) =>
    invoke<KbAddFileResultDto>("kb_reindex_document", { docId }),
  kbRetryFailed: (workspaceId?: string | null) =>
    invoke<number>("kb_retry_failed", {
      workspaceId: workspaceId ?? null,
    }),
  kbRenameWorkspace: (input: KbRenameWorkspaceInput) =>
    invoke<boolean>("kb_rename_workspace", {
      workspaceId: input.workspaceId,
      name: input.name,
      description: input.description ?? null,
    }),
  kbGetHealth: () => invoke<KbHealthDto>("kb_get_health", {}),
  kbRepairIndex: () => invoke<KbRepairDto>("kb_repair_index", {}),
  kbBackupDb: (destPath?: string | null, compacted?: boolean | null) =>
    invoke<KbBackupResponse>("kb_backup_db", {
      destPath: destPath ?? null,
      compacted: compacted ?? null,
    }),
  kbExportWorkspace: (destPath: string, workspaceId?: string | null) =>
    invoke<KbExportResponse>("kb_export_workspace", {
      destPath,
      workspaceId: workspaceId ?? null,
    }),
  kbRestoreDb: (bundlePath: string, confirmed: boolean) =>
    invoke<KbRestoreResponse>("kb_restore_db", { bundlePath, confirmed }),
  kbMergeBundle: (bundlePath: string, targetWorkspaceId?: string | null) =>
    invoke<KbMergeResponse>("kb_merge_bundle", {
      bundlePath,
      targetWorkspaceId: targetWorkspaceId ?? null,
    }),
  kbSaveResearchSource: (docId: string, targetWorkspaceId?: string | null) =>
    invoke<boolean>("kb_save_research_source", {
      docId,
      targetWorkspaceId: targetWorkspaceId ?? null,
    }),
  kbPurgeExpiredResearch: () => invoke<number>("kb_purge_expired_research"),

  // ---- Phase 4: Web Research & Deep Research Commands ----
  researchWebSearch: (queries: string[], maxResults?: number | null) =>
    invoke<SearchResponseDto>("research_web_search", {
      queries,
      maxResults: maxResults ?? null,
    }),
  researchWebReadUrls: (
    urls: string[],
    saveToWorkspace?: boolean | null,
    workspaceId?: string | null,
  ) =>
    invoke<WebReadUrlsResponseDto>("research_web_read_urls", {
      urls,
      saveToWorkspace: saveToWorkspace ?? null,
      workspaceId: workspaceId ?? null,
    }),
  researchListProviders: () =>
    invoke<ResearchProviderDto[]>("research_list_providers"),
  researchSaveProvider: (input: SaveResearchProviderInput) =>
    invoke<ResearchProviderDto>("research_save_provider", { input }),
  researchDiagnoseConnectivity: (runProbe?: boolean) =>
    invoke<ResearchConnectivityDiagnosticDto>("research_diagnose_connectivity", {
      runProbe: runProbe ?? false,
    }),

  // ---- Phase 5: Web Account Provider (No API Key) Commands ----
  openWebLoginWindow: (provider: WebProviderId) =>
    invoke<WebAccountInfo>("open_web_login_window", { provider }),
  completeWebLoginManually: (provider: WebProviderId) =>
    invoke<WebAccountInfo>("complete_web_login_manually", { provider }),
  disconnectWebProvider: (provider: WebProviderId) =>
    invoke<WebAccountInfo>("disconnect_web_provider", { provider }),
  getAllWebProvidersStatus: () =>
    invoke<WebAccountInfo[]>("get_all_web_providers_status"),
  discoverWebProviderModels: (provider: WebProviderId) =>
    invoke<WebAccountInfo>("discover_web_provider_models", { provider }),
  selectWebProviderModel: (provider: WebProviderId, model: string) =>
    invoke<WebAccountInfo>("select_web_provider_model", { provider, model }),
  recoverWebProviderSession: (provider: WebProviderId) =>
    invoke<WebAccountInfo>("recover_web_provider_session", { provider }),

  // ---- EAA Desktop Self-Updater Commands ----
  eaaGetUpdateStatus: () => invoke<EaaUpdateEvent>("eaa_get_update_status"),
  eaaCheckForUpdates: (force: boolean) =>
    invoke<EaaUpdateEvent>("eaa_check_for_updates", { force }),
  eaaDownloadUpdate: () => invoke<EaaUpdateEvent>("eaa_download_update"),
  eaaInstallUpdate: () => invoke<string>("eaa_install_update"),
  eaaDismissUpdateVersion: (version: string) =>
    invoke<EaaUpdateSettingsDto>("eaa_dismiss_update_version", { version }),
  eaaGetUpdateSettings: () =>
    invoke<EaaUpdateSettingsDto>("eaa_get_update_settings"),
  eaaSaveUpdateSettings: (input: SaveEaaUpdateSettingsInput) =>
    invoke<EaaUpdateSettingsDto>("eaa_save_update_settings", { input }),

  // ---- Phase 3: Global Clarification Protocol & Multi-Session Design Projects ----
  getPendingClarification: (jobId: string) =>
    invoke<ClarificationRecord | null>("get_pending_clarification", { jobId }),
  submitClarification: (
    jobId: string,
    answers: Record<string, unknown>,
    useDefaults: boolean,
    freeText?: string,
  ) =>
    invoke<Job>("submit_clarification", {
      jobId,
      answers,
      useDefaults,
      freeText: freeText ?? null,
    }),
  listDesignProjects: () =>
    invoke<DesignProjectRecord[]>("list_design_projects"),
  getDesignProject: (idOrSlug: string) =>
    invoke<DesignProjectRecord | null>("get_design_project", { idOrSlug }),
  listProjectRevisions: (projectId: string) =>
    invoke<DesignRevisionRecord[]>("list_project_revisions", { projectId }),
  diffProjectRevisions: (projectId: string, revA: number, revB: number) =>
    invoke<DesignRevisionDiff>("diff_project_revisions", {
      projectId,
      revA,
      revB,
    }),
  rollbackProjectRevision: (projectId: string, targetRevNo: number) =>
    invoke<DesignRevisionRecord>("rollback_project_revision", {
      projectId,
      targetRevNo,
    }),
};
