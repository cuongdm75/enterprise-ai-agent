import { invoke } from "@tauri-apps/api/core";

export type RoleId = "office" | "engineer" | "designer" | "manager";

export type JobStatus =
  | "queued"
  | "planning"
  | "executing"
  | "paused"
  | "waiting_approval"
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

export interface SetupStateDto {
  completed: boolean;
  roles: RoleId[];
  knowledgeDirs: string[];
  providerMode: "ollama_cloud" | "ollama_local" | "scripted";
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
  provider: "ollama_cloud" | "ollama_local" | "scripted";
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
  provider: "ollama_cloud" | "ollama_local" | "scripted";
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

export interface StartSwarmInput {
  prompt: string;
  inputPath?: string;
  maxReworkRounds?: number;
  skillHints?: string[];
  autoApplySkillImprovements?: boolean;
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
  chatSend: (text: string, conversationId?: string, inputPath?: string) =>
    invoke<string>("chat_send", { text, conversationId, inputPath }),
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
  knowledgeIndex: (dir: string) => invoke<number>("knowledge_index", { dir }),
  knowledgeSearch: (query: string) => invoke<KnowledgeHit[]>("knowledge_search", { query }),
  knowledgeIndexTagged: (dir: string, tag: string) =>
    invoke<number>("knowledge_index_tagged", { dir, tag }),
  knowledgeSearchTagged: (query: string, tag?: string) =>
    invoke<KnowledgeHit[]>("knowledge_search_tagged", { query, tag }),
  listFlows: () => invoke<FlowGraph[]>("list_flows"),
  getFlow: (id: string) => invoke<FlowGraph | null>("get_flow", { id }),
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
  startSwarm: (input: StartSwarmInput) => invoke<SwarmRun>("start_swarm", { input }),
  listSwarmRuns: () => invoke<SwarmRun[]>("list_swarm_runs"),
  getSwarmDetail: (swarmId: string) =>
    invoke<SwarmDetailDto>("get_swarm_detail", { swarmId }),
  getSwarmByJob: (jobId: string) => invoke<SwarmRun | null>("get_swarm_by_job", { jobId }),
  cancelSwarm: (swarmId: string) => invoke<SwarmRun>("cancel_swarm", { swarmId }),
  listJobArtifacts: (jobId: string) => invoke<ArtifactDto[]>("list_job_artifacts", { jobId }),
  readArtifactPreview: (filePath: string) =>
    invoke<ArtifactPreviewDto>("read_artifact_preview", { filePath }),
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
};
