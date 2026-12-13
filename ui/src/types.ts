export type Accent = "violet" | "cyan" | "emerald" | "amber" | "magenta" | "blue" | "slate";

export type NodeKind =
  | "orchestrator"
  | "architect"
  | "swarm"
  | "reviewer"
  | "image"
  | "exa"
  | "tool";

export interface KatanaNodeData {
  kind: NodeKind;
  title: string;
  tag?: string;
  provider?: string;
  model?: string;
  models?: string[];
  status?: string;
  statusState?: "live" | "done" | "ready" | "idle";
  spec?: string[];
  toolIcon?: string;
  accent: Accent;
  [key: string]: unknown;
}

export interface KatanaEdgeMeta {
  wire?: string;
  payload?: string;
  compression?: string;
  cacheHit?: string;
  ttft?: string;
  breakpoint?: boolean;
  [key: string]: unknown;
}

export interface SessionStatus {
  endpoint: string;
  strata_connected: boolean;
  strata_model: string;
  local_split: number;
  saved_tokens: string;
  session_cost: string;
  session_live: boolean;
  active_roles: number;
  crew: string;
}

export interface AppStatus {
  name: string;
  version: string;
  engine: string;
  proxy: string;
  platform: string;
}

export interface BoardTask {
  id: string;
  label: string;
  assignee: string;
  state: "done" | "in-progress" | "queued";
}

// ---- Backend entity types (snake_case JSON from the Rust API) ----

export interface ProviderRow {
  id: number;
  name: string;
  base_url: string;
  api_key: string;
  enabled: boolean;
}

export interface RosterModel {
  id: number;
  provider_id: number;
  model_slug: string;
  role_tag: string;
  enabled: boolean;
}

export interface McpServerRow {
  id: number;
  name: string;
  transport: string;
  command_or_url: string;
  args_json: string;
  allowed_roles_json: string;
  enabled: boolean;
}

export interface CrewRow {
  id: number;
  name: string;
  graph_json: string;
  created_at: string;
}

export interface BoardTaskLive {
  id: number;
  session_id: string;
  node_id: string | null;
  label: string;
  assignee: string;
  state: string;
}

export interface Telemetry {
  local_split: number;
  saved_tokens: number;
  cost_usd: number;
  mcp_calls: number;
}

export interface PipelineStatus {
  running: boolean;
  paused_at: string | null;
  max_rounds: number;
}

export interface MonitorSettings {
  port: number;
  local_model: string;
  cloud_model: string;
  launch_strata: boolean;
  endpoint: string;
}

export interface ProposedFile {
  id: number;
  path: string;
  node_id: string | null;
}

export interface BoardResponse {
  session_id: string;
  tasks: BoardTaskLive[];
  proposed_files: ProposedFile[];
}

export interface SessionMessage {
  role: string;
  content: string;
  created_at: string;
}

export interface SessionDetail {
  id: string;
  messages: SessionMessage[];
  board_tasks: BoardTaskLive[];
  crew_id: number | null;
}

export interface NodeLiveState {
  status: string;
  detail?: string;
  tok_s?: number;
  total_tokens?: number;
  delta?: string;
}

export interface ToolCallLive {
  /** Correlates a `toolCall` event with its `toolResult`. */
  call_id: string;
  node_id: string;
  name: string;
  arguments: unknown;
  /** null = still pending; true/false = result received. */
  ok: boolean | null;
  summary?: string;
}

export interface FileDiffLive {
  node_id: string;
  path: string;
  is_new_file: boolean;
  before_content: string;
  after_content: string;
  unified_diff: string;
}

// ---- WebSocket event union (type tag camelCase, fields snake_case) ----

export type OrchEvent =
  | {
      type: "nodeStatus";
      node_id: string;
      status: string;
      detail?: string;
      provider?: string;
      model?: string;
    }
  | { type: "wirePulse"; edge_id: string; from: string; to: string }
  | { type: "contextOffloaded"; tool: string; file: string; chars: number; tokens_saved: number }
  | { type: "skillsUpdated"; summary?: string }
  | { type: "contextUpdated"; summary?: string }
  | { type: "locksUpdated"; summary?: string }
  | { type: "cacheHit"; saved_tokens: number; model?: string }
  | { type: "tokenDelta"; node_id: string; delta: string; tok_s: number; total_tokens: number }
  | { type: "failoverTriggered"; from: string; to: string; reason: string }
  | { type: "mcpTool"; node_id: string; server: string; tool: string; ok: boolean; detail: string }
  | { type: "breakpointPaused"; node_id: string; blueprint: unknown }
  | { type: "boardUpdated"; session_id: string; tasks: BoardTaskLive[] }
  | { type: "telemetryUpdated"; local_split: number; saved_tokens: number; cost_usd: number; mcp_calls: number }
  | { type: "pipelineStarted"; crew: string; nodes: number }
  | { type: "pipelineFinished"; crew: string; ok: boolean; detail?: string }
  | {
      type: "crewGraphUpdated";
      crew: string;
      graph: { nodes: unknown[]; edges: unknown[] };
      summary?: string;
    }
  | { type: "providersUpdated"; summary?: string }
  | { type: "configUpdated"; key: string; value: unknown; summary?: string }
  | { type: "sessionStateChanged"; session_id: string; crew: string; summary?: string }
  | { type: "externalRequestStarted"; source: string; model: string; prompt: string }
  | { type: "externalRequestFinished"; source: string; ok: boolean; tokens: number }
  | { type: "routeCompleted"; role: string; provider: string; model: string; tokens: number; latency_ms: number; cost_usd: number; task?: string }
  | { type: "thought"; node_id: string; delta: string }
  | { type: "contentDelta"; node_id: string; delta: string }
  | { type: "toolCall"; node_id: string; call_id: string; name: string; arguments: unknown }
  | { type: "toolResult"; node_id: string; call_id: string; name: string; ok: boolean; summary: string }
  | {
      type: "fileDiff";
      node_id: string;
      path: string;
      is_new_file: boolean;
      before_content: string;
      after_content: string;
      unified_diff: string;
    }
  | { type: "log"; level: string; message: string };
