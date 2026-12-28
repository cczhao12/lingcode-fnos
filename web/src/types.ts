export type PermissionMode = "off" | "auto" | "smart" | "strict";

export interface ModelProfile {
  id: string;
  name: string;
  provider_preset: string;
  base_url: string;
  model: string;
  context_window: number;
  max_tokens: number;
  has_api_key?: boolean;
}

export interface Config {
  provider_preset: string;
  base_url: string;
  model: string;
  workspace_root: string;
  chown_target: string;
  memory_gib: number;
  cpu_cores: number;
  approval_timeout_sec: number;
  context_window: number;
  max_tokens: number;
  idle_timeout_min: number;
  /** Multi-model registry (mirrors the active model in scalar fields above). */
  models?: ModelProfile[];
  active_model_id?: string;
}

export interface CgroupStatus {
  ok: boolean;
  message: string;
  checked_at: number;
}

export interface ConfigPayload {
  config: Config;
  models?: ModelProfile[];
  active_model_id?: string;
  active_model?: ModelProfile | null;
  has_api_key: boolean;
  permission_mode: PermissionMode;
  cgroup: CgroupStatus;
  runtime_exists: boolean;
  extension_exists: boolean;
  dev_mode: boolean;
  base_path: string;
}

export interface SessionMeta {
  id: string;
  title: string;
  cwd: string;
  created_at: number;
  updated_at: number;
  session_file?: string | null;
  running?: boolean;
  busy?: boolean;
  has_process?: boolean;
}

export interface Rule {
  id: string;
  name: string;
  description?: string;
  enabled: boolean;
  action: "ask" | "deny" | "allow";
  severity: "low" | "medium" | "high";
  tools: string[];
  field: "command" | "path" | "content" | "any";
  pattern: string;
  builtin?: boolean;
}

export interface WhitelistEntry {
  id: string;
  rule_id: string;
  kind: "exact" | "regex";
  pattern: string;
  note?: string;
  created_at?: number;
}

export interface RulesFile {
  version: number;
  rules: Rule[];
  whitelist: WhitelistEntry[];
}

export interface ApprovalRuleRef {
  id: string;
  name: string;
}

export interface PendingApprovalMsg {
  type: "approval_request";
  id: string;
  request_id: string;
  session_id: string;
  tool: string;
  target: string;
  rules: ApprovalRuleRef[];
  title: string;
  options: string[];
  created_at: number;
  deadline: number;
  timeout_ms: number;
}

export interface ApprovalItem extends PendingApprovalMsg {
  status: "pending" | "allowed" | "rejected" | "timeout" | "cancelled";
  resolution?: string;
}

export interface ContentBlock {
  type: string;
  text?: string;
  thinking?: string;
  id?: string;
  name?: string;
  arguments?: any;
  [k: string]: any;
}

export interface AgentMessage {
  role: string;
  content: string | ContentBlock[];
  timestamp?: number;
  stopReason?: string;
  errorMessage?: string;
  toolCallId?: string;
  toolName?: string;
  isError?: boolean;
  durationMs?: number;
  _streaming?: boolean;
  _localKey?: number;
}

export interface ToolCard {
  toolCallId: string;
  toolName: string;
  args: any;
  argsText: string;
  partial: string;
  output: string;
  status: "running" | "done" | "error";
  isError: boolean;
  startedAt: number;
  endedAt?: number;
  durationMs?: number;
}
