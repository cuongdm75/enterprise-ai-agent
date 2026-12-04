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

export interface JobCardDto {
  job: Job;
  taskCount: number;
  assignedTaskCount: number;
  pendingApprovalSummary: string | null;
}

export interface JobDetailDto {
  job: Job;
  steps: Step[];
  approvals: Approval[];
  tasks: TaskRecord[];
  snapshots: SnapshotRecord[];
  citations: string[];
  previews: PreviewImageDto[];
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
}

export interface SetupStateDto {
  completed: boolean;
  roles: RoleId[];
  knowledgeDirs: string[];
  providerMode: "ollama_cloud" | "ollama_local" | "scripted";
  baseUrl: string;
  model: string;
  pollSecs: number;
  hasApiKey: boolean;
}

export interface CompleteSetupInput {
  roles: RoleId[];
  provider: "ollama_cloud" | "ollama_local" | "scripted";
  baseUrl: string;
  model: string;
  apiKey?: string;
  knowledgeDir?: string;
}

export interface SaveSettingsInput {
  provider: "ollama_cloud" | "ollama_local" | "scripted";
  baseUrl: string;
  model: string;
  pollSecs: number;
  apiKey?: string;
  roles?: RoleId[];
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

export const api = {
  getSetupState: () => invoke<SetupStateDto>("get_setup_state"),
  listRoles: () => invoke<RolePack[]>("list_roles"),
  completeSetup: (input: CompleteSetupInput) =>
    invoke<AppStatusDto[]>("complete_setup", { input }),
  llmPing: () => invoke<ProviderPingResult>("llm_ping"),
  listApps: () => invoke<AppStatusDto[]>("list_apps"),
  installApp: (app: string, manifestPath?: string) =>
    invoke<AppStatusDto>("install_app", { app, manifestPath }),
  listJobs: () => invoke<JobCardDto[]>("list_jobs"),
  getJobDetail: (jobId: string) => invoke<JobDetailDto>("get_job_detail", { jobId }),
  startFlow1: (inputPath: string) => invoke<string>("start_flow1", { inputPath }),
  checkMail: () => invoke<string[]>("check_mail"),
  chatSend: (text: string) => invoke<string>("chat_send", { text }),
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
  saveFlow: (graph: FlowGraph) => invoke<unknown>("save_flow", { graph }),
  deleteFlow: (id: string) => invoke<void>("delete_flow", { id }),
  exportFlow: (id: string, format: "json" | "yaml") =>
    invoke<string>("export_flow", { id, format }),
  importFlow: (raw: string, format?: "json" | "yaml") =>
    invoke<FlowGraph>("import_flow", { raw, format }),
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
  startDemoBusinessMcp: () => invoke<BusinessMcpDto>("start_demo_business_mcp"),
  getSettings: () => invoke<SetupStateDto>("get_settings"),
  saveSettings: (input: SaveSettingsInput) =>
    invoke<SetupStateDto>("save_settings", { input }),
};
