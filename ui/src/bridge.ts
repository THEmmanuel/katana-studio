import { invoke } from "@tauri-apps/api/core";
import type {
  AppStatus,
  SessionStatus,
  ProviderRow,
  RosterModel,
  McpServerRow,
  CrewRow,
  BoardTaskLive,
  PipelineStatus,
  OrchEvent,
  BoardResponse,
  SessionDetail,
  MonitorSettings,
} from "./types";
import { MOCK_APP, MOCK_SESSION } from "./data";

const API = "http://127.0.0.1:8787";

// ---- Low-level REST helpers (work in browser dev AND Tauri webview) ----

async function apiGet<T>(path: string, fallback: T): Promise<T> {
  try {
    const r = await fetch(API + path);
    if (!r.ok) return fallback;
    return (await r.json()) as T;
  } catch {
    return fallback;
  }
}

async function apiSend<T>(path: string, body: unknown, method = "POST", fallback: T): Promise<T> {
  try {
    const r = await fetch(API + path, {
      method,
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(body),
    });
    if (!r.ok) return fallback;
    return (await r.json()) as T;
  } catch {
    return fallback;
  }
}

async function apiDelete<T>(path: string, fallback: T): Promise<T> {
  try {
    const r = await fetch(API + path, { method: "DELETE" });
    if (!r.ok) return fallback;
    return (await r.json()) as T;
  } catch {
    return fallback;
  }
}

// ---- WebSocket live event stream ----

export function connectWS(onEvent: (e: OrchEvent) => void): () => void {
  let ws: WebSocket | null = null;
  let closed = false;
  let retry: number | undefined;

  const open = () => {
    if (closed) return;
    try {
      ws = new WebSocket("ws://127.0.0.1:8787/api/ws");
      ws.onmessage = (ev) => {
        try {
          onEvent(JSON.parse(ev.data) as OrchEvent);
        } catch {
          /* ignore malformed */
        }
      };
      ws.onclose = () => {
        if (!closed) retry = window.setTimeout(open, 2500);
      };
      ws.onerror = () => ws?.close();
    } catch {
      retry = window.setTimeout(open, 2500);
    }
  };
  open();

  return () => {
    closed = true;
    if (retry) window.clearTimeout(retry);
    ws?.close();
  };
}

// ---- Session / app (Tauri invoke with REST + mock fallback) ----

export async function getAppStatus(): Promise<AppStatus> {
  try {
    return await invoke<AppStatus>("get_app_status");
  } catch {
    return MOCK_APP;
  }
}

export async function getSessionStatus(): Promise<SessionStatus> {
  const rest = await apiGet<SessionStatus | null>("/v1/session/status", null);
  if (rest) return rest;
  try {
    return await invoke<SessionStatus>("get_session_status");
  } catch {
    return MOCK_SESSION;
  }
}

export async function toggleSession(): Promise<SessionStatus> {
  try {
    return await invoke<SessionStatus>("toggle_session");
  } catch {
    return { ...MOCK_SESSION, session_live: !MOCK_SESSION.session_live };
  }
}

export async function copyEndpoint(): Promise<string> {
  try {
    return await invoke<string>("copy_endpoint");
  } catch {
    return MOCK_SESSION.endpoint;
  }
}

export async function getInitialGraph(): Promise<{ nodes: unknown[]; edges: unknown[] } | null> {
  try {
    return await invoke<{ nodes: unknown[]; edges: unknown[] }>("get_initial_graph");
  } catch {
    return null;
  }
}

// ---- Providers / Roster / MCP / Crews / Board / Pipeline ----

export const getProviders = () =>
  apiGet<{ providers: ProviderRow[] }>("/api/providers", { providers: [] }).then((r) => r.providers);

export const saveProvider = (p: { name: string; base_url: string; api_key: string; enabled: boolean }) =>
  apiSend<{ ok: boolean }>("/api/providers", p, "POST", { ok: false });

export const deleteProvider = (id: number) =>
  apiDelete<{ ok: boolean }>(`/api/providers/${id}`, { ok: false });

export const discoverModels = (name: string) =>
  apiGet<{ models: string[] }>(`/api/discover/${name}`, { models: [] }).then((r) => r.models);

export const getRoster = () =>
  apiGet<{ roster: RosterModel[] }>("/api/roster", { roster: [] }).then((r) => r.roster);

export const saveRoster = (body: Record<string, unknown>) =>
  apiSend<{ ok: boolean }>("/api/roster", body, "POST", { ok: false });

export const getMcps = () =>
  apiGet<{ mcps: McpServerRow[] }>("/api/mcps", { mcps: [] }).then((r) => r.mcps);

export interface McpTemplateRow {
  name: string;
  desc: string;
  command: string;
  args: string;
  roles: string;
}

export const getMcpTemplates = () =>
  apiGet<{ templates: McpTemplateRow[] }>("/api/mcp-templates", { templates: [] }).then(
    (r) => r.templates
  );

export const importSkill = (body: { source?: string; content?: string }) =>
  apiSend<{ ok: boolean; path?: string; name?: string; error?: string }>(
    "/api/skills/import",
    body,
    "POST",
    { ok: false }
  );

export const saveMcp = (body: Record<string, unknown>) =>
  apiSend<{ ok: boolean }>("/api/mcps", body, "POST", { ok: false });

export const deleteMcp = (id: number) =>
  apiDelete<{ ok: boolean }>(`/api/mcps/${id}`, { ok: false });

export const getMcpTools = (id: number) =>
  apiGet<{ tools: { name: string; description: string; server: string }[] }>(
    `/api/mcps/${id}/tools`,
    { tools: [] }
  ).then((r) => r.tools);

export const getCrews = () =>
  apiGet<{ crews: CrewRow[] }>("/api/crews", { crews: [] }).then((r) => r.crews);

export const saveCrew = (name: string, graph: unknown) =>
  apiSend<{ ok: boolean }>("/api/crews", { name, graph }, "POST", { ok: false });

export const importCrew = (body: Record<string, unknown>) =>
  apiSend<{ ok: boolean; name?: string }>("/api/crews/import", body, "POST", { ok: false });

export const getBoard = () =>
  apiGet<BoardResponse>("/api/board", {
    session_id: "katana-main",
    tasks: [],
    proposed_files: [],
  });

export const applyFiles = (session_id: string) =>
  apiSend<{ written: number; failed: number }>("/api/board/apply-files", { session_id }, "POST", {
    written: 0,
    failed: 0,
  });

export const getSessionDetail = (id: string) =>
  apiGet<SessionDetail | null>(`/api/sessions/${id}`, null);

export const activateSession = (id: string) =>
  apiSend<SessionDetail | null>(`/api/sessions/${id}/activate`, {}, "POST", null);

export const pipelineConfig = (body: Record<string, unknown>) =>
  apiSend<{ ok: boolean }>("/api/pipeline/config", body, "POST", { ok: false });

export const runPipeline = (task: string, crew?: string) =>
  apiSend<{ started: boolean }>("/api/pipeline/run", { task, crew }, "POST", { started: false });

export interface ControlResult {
  handled: boolean;
  intent: string;
  message: string;
  crew?: string;
  graph?: { nodes: unknown[]; edges: unknown[] };
}

export const controlPrompt = (text: string) =>
  apiSend<ControlResult>("/api/control", { text }, "POST", {
    handled: false,
    intent: "none",
    message: "",
  });

export const resumePipeline = (node_id: string, blueprint?: unknown) =>
  apiSend<{ resumed: boolean }>(`/api/pipeline/resume/${node_id}`, { blueprint }, "POST", {
    resumed: false,
  });

export const rerunNode = (node_id: string) =>
  apiSend<{ rerun: boolean }>(`/api/pipeline/rerun/${node_id}`, {}, "POST", { rerun: false });

export const getPipelineStatus = () =>
  apiGet<PipelineStatus>("/api/pipeline/status", { running: false, paused_at: null, max_rounds: 3 });

const MONITOR_FALLBACK: MonitorSettings = {
  port: 8787,
  local_model: "qwen4-35b-a3b-ud-iq4_xs",
  cloud_model: "google/gemini-2.5-flash",
  launch_strata: false,
  endpoint: "http://127.0.0.1:8787/v1",
};

export const getMonitorSettings = () =>
  apiGet<{ settings: MonitorSettings }>("/api/monitor", { settings: MONITOR_FALLBACK }).then(
    (r) => r.settings ?? MONITOR_FALLBACK
  );

export const saveMonitorSettings = (body: {
  port: number;
  local_model: string;
  cloud_model: string;
  launch_strata: boolean;
}) =>
  apiSend<{ ok: boolean; settings: MonitorSettings }>("/api/monitor", body, "POST", {
    ok: false,
    settings: MONITOR_FALLBACK,
  });

/// Step 13: the gateway kill switch — stops the server outright (same switch
/// the terminal monitor's `x` key fires). Works whether the gateway is owned
/// by the Studio app or by a headless `katana start` process on this port.
export const killServer = () =>
  apiSend<{ ok: boolean; in_process: boolean; message: string }>(
    "/api/server/shutdown",
    {},
    "POST",
    { ok: false, in_process: false, message: "gateway unreachable — is the server running?" },
  );

export interface TelemetryData {
  local_split: number;
  saved_tokens: number;
  cost_usd: number;
  mcp_calls: number;
  total_tokens: number;
  prompt_tokens: number;
  completion_tokens: number;
}

export const getTelemetry = () =>
  apiGet<TelemetryData>("/api/telemetry", {
    local_split: 82,
    saved_tokens: 0,
    cost_usd: 0,
    mcp_calls: 0,
    total_tokens: 0,
    prompt_tokens: 0,
    completion_tokens: 0,
  });

export interface WorkspaceFileRow {
  path: string;
  sha256_8: string;
  size: number;
  mtime: number;
}

export interface WorkspaceStateData {
  workspace: string;
  is_git: boolean;
  porcelain: string[];
  diff_stat: string[];
  log5: string[];
  tracked_files: number;
  files: WorkspaceFileRow[];
  node_writes: string[];
  plan_md: string;
  offload: { files: number; bytes: number };
}

export const getWorkspaceState = () =>
  apiGet<WorkspaceStateData>("/api/workspace/state", {
    workspace: "",
    is_git: false,
    porcelain: [],
    diff_stat: [],
    log5: [],
    tracked_files: 0,
    files: [],
    node_writes: [],
    plan_md: "",
    offload: { files: 0, bytes: 0 },
  });

export interface SkillRow {
  name: string;
  triggers: string[];
}

export const getSkills = () =>
  apiGet<{ skills: SkillRow[] }>("/api/skills", { skills: [] }).then((r) => r.skills);

// ---- Universal cross-session context (.katana/CONTEXT.md) ----

export interface ContextDocData {
  text: string;
  chars: number;
  tokens: number;
  cap_tokens: number;
  path: string;
}

export const getContextDoc = () =>
  apiGet<ContextDocData>("/api/workspace/context", {
    text: "",
    chars: 0,
    tokens: 0,
    cap_tokens: 800,
    path: "",
  });

export const saveContextDoc = (content: string) =>
  apiSend<{ ok: boolean }>("/api/workspace/context", { content }, "POST", { ok: false });

export const refreshContextDoc = () =>
  apiSend<{ ok: boolean; tokens?: number; chars?: number }>(
    "/api/workspace/context/refresh",
    {},
    "POST",
    { ok: false }
  );

// ---- Desktop & Browser Operator (Step 10) ----

export const abortOperator = () =>
  apiSend<{ ok: boolean; aborted: boolean }>("/api/operator/abort", {}, "POST", {
    ok: false,
    aborted: false,
  });

export const setOperatorConfig = (body: { auto_approve_desktop?: boolean }) =>
  apiSend<{ ok: boolean; auto_approve_desktop?: boolean }>(
    "/api/operator/config",
    body,
    "POST",
    { ok: false }
  );

// ---- Resource locks (Step 11) ----

export interface ActiveLockRow {
  id: string;
  resource_key: string;
  holder_id: string;
  holder_model: string;
  ticket_id: string;
  remaining_ttl_ms: number;
}

export const getLocks = () =>
  apiGet<{ locks: ActiveLockRow[] }>("/api/locks", { locks: [] }).then(
    (r) => r.locks
  );

export const forceReleaseLock = (id: string) =>
  apiDelete<{ ok: boolean; released: boolean }>(
    `/api/locks/${encodeURIComponent(id)}`,
    { ok: false, released: false }
  );

export interface SessionRow {
  id: string;
  title: string;
  updated_at: string;
}

export const getSessions = () =>
  apiGet<{ sessions: SessionRow[] }>("/api/sessions", { sessions: [] }).then((r) => r.sessions);
