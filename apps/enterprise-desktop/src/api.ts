import { invoke } from "@tauri-apps/api/core";

export type RoleId = "office" | "engineer" | "designer" | "manager";

export type JobStatus =
  | "queued"
  | "planning"
  | "executing"
  | "waiting_approval"
  | "verifying"
  | "completed"
  | "failed"
  | "rolled_back";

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
}

export interface RolePack {
  role: RoleId;
  nameVi: string;
  descriptionVi: string;
  apps: string[];
  flows: string[];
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
  assignTask: (taskId: string, assignee: string) =>
    invoke<void>("assign_task", { taskId, assignee }),
  knowledgeIndex: (dir: string) => invoke<number>("knowledge_index", { dir }),
  knowledgeSearch: (query: string) => invoke<KnowledgeHit[]>("knowledge_search", { query }),
  getSettings: () => invoke<SetupStateDto>("get_settings"),
  saveSettings: (input: SaveSettingsInput) =>
    invoke<SetupStateDto>("save_settings", { input }),
};
