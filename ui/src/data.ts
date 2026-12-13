import type { Accent, AppStatus, KatanaEdgeMeta, KatanaNodeData, SessionStatus } from "./types";

export const ACCENTS: Record<Accent, { dot: string; border: string; text: string; glow: string; container: string; onContainer: string }> = {
  violet: {
    dot: "bg-orchestrator-violet",
    border: "border-orchestrator-violet",
    text: "text-orchestrator-violet",
    glow: "glow-violet",
    container: "bg-violet-container",
    onContainer: "text-on-violet-container",
  },
  cyan: {
    dot: "bg-architect-cyan",
    border: "border-architect-cyan",
    text: "text-architect-cyan",
    glow: "glow-cyan",
    container: "bg-cyan-container",
    onContainer: "text-on-cyan-container",
  },
  emerald: {
    dot: "bg-swarm-emerald",
    border: "border-swarm-emerald",
    text: "text-swarm-emerald",
    glow: "glow-emerald",
    container: "bg-emerald-container",
    onContainer: "text-on-emerald-container",
  },
  amber: {
    dot: "bg-reviewer-amber",
    border: "border-reviewer-amber",
    text: "text-reviewer-amber",
    glow: "glow-amber",
    container: "bg-amber-container",
    onContainer: "text-on-amber-container",
  },
  magenta: {
    dot: "bg-studio-magenta",
    border: "border-studio-magenta",
    text: "text-studio-magenta",
    glow: "glow-magenta",
    container: "bg-magenta-container",
    onContainer: "text-on-magenta-container",
  },
  blue: {
    dot: "bg-info-blue",
    border: "border-info-blue",
    text: "text-info-blue",
    glow: "glow-cyan",
    container: "bg-blue-container",
    onContainer: "text-on-blue-container",
  },
  slate: {
    dot: "bg-outline-strong",
    border: "border-panel-border",
    text: "text-on-surface-variant",
    glow: "node-shadow",
    container: "bg-surface-elevated",
    onContainer: "text-on-surface-elevated",
  },
};

export const WIRE_HEX: Record<string, string> = {
  violet: "#8B5CF6",
  cyan: "#06B6D4",
  emerald: "#10B981",
  amber: "#F59E0B",
  magenta: "#EC4899",
  blue: "#3B82F6",
};

export const DEFAULT_NODES: { id: string; position: { x: number; y: number }; data: KatanaNodeData }[] = [
  {
    id: "orchestrator",
    position: { x: 20, y: 210 },
    data: {
      kind: "orchestrator",
      title: "ORCHESTRATOR",
      accent: "violet",
      toolIcon: "hub",
      status: "Routing -> Architect + Exa",
      models: ["Rule-Based Engine", "or Claude Sonnet 4.6", "or gpt-5-sol"],
      model: "or Claude Sonnet 4.6",
    },
  },
  {
    id: "exa",
    position: { x: 330, y: 60 },
    data: {
      kind: "exa",
      title: "EXA SEARCH",
      accent: "cyan",
      toolIcon: "travel_explore",
      status: "4 docs injected",
      provider: "MCP",
    },
  },
  {
    id: "architect",
    position: { x: 330, y: 250 },
    data: {
      kind: "architect",
      title: "ARCHITECT",
      accent: "cyan",
      provider: "OpenRouter",
      model: "~anthropic/claude-opus-latest",
      models: [
        "~anthropic/claude-opus-latest",
        "~anthropic/claude-sonnet-latest",
        "deepseek/deepseek-chat",
        "qwen/qwen3-coder-plus",
      ],
      spec: ["1. Setup Axum router...", "2. Wire SQLite...", "3. SSE passthrough..."],
      status: "Blueprint Ready",
      statusState: "ready",
    },
  },
  {
    id: "swarm-a",
    position: { x: 660, y: 70 },
    data: {
      kind: "swarm",
      title: "DEV SWARM",
      tag: "#1 Core API",
      accent: "emerald",
      provider: "Strata Local",
      model: "qwen4-35b-a3b-ud-iq4_xs",
      models: ["qwen4-35b-a3b-ud-iq4_xs", "deepseek-v3.2-moe", "qwen3-coder"],
      status: "Streaming 68 tok/s",
      statusState: "live",
    },
  },
  {
    id: "swarm-b",
    position: { x: 660, y: 225 },
    data: {
      kind: "swarm",
      title: "DEV SWARM",
      tag: "#2 Session Store",
      accent: "emerald",
      provider: "Strata Local",
      model: "deepseek-v3.2-moe",
      models: ["deepseek-v3.2-moe", "qwen4-35b-a3b-ud-iq4_xs"],
      status: "Streaming 54 tok/s",
      statusState: "live",
    },
  },
  {
    id: "swarm-c",
    position: { x: 660, y: 380 },
    data: {
      kind: "swarm",
      title: "DEV SWARM",
      tag: "#3 CLI Parser",
      accent: "blue",
      provider: "OpenRouter",
      model: "qwen/qwen3-coder",
      models: ["qwen/qwen3-coder", "deepseek/deepseek-chat"],
      status: "Completed",
      statusState: "done",
    },
  },
  {
    id: "reviewer",
    position: { x: 990, y: 110 },
    data: {
      kind: "reviewer",
      title: "REVIEWER",
      accent: "amber",
      provider: "OpenRouter",
      model: "~anthropic/claude-sonnet-latest",
      models: ["~anthropic/claude-sonnet-latest", "openai/gpt-5-sol"],
      status: "Inspecting Diffs (Round 1/3)",
      statusState: "live",
    },
  },
  {
    id: "image-studio",
    position: { x: 990, y: 330 },
    data: {
      kind: "image",
      title: "IMAGE STUDIO",
      accent: "magenta",
      provider: "Venice AI",
      model: "nano-banana-3",
      models: ["nano-banana-3", "black-forest-labs/flux-2-pro", "venice/fluently-xl-image"],
      status: "1024x1024 Ready",
      statusState: "ready",
      spec: ["neural_prism.png"],
    },
  },
];

export const DEFAULT_EDGES: {
  id: string;
  source: string;
  target: string;
  sourceHandle?: string;
  targetHandle?: string;
  wire: string;
  meta: KatanaEdgeMeta;
}[] = [
  {
    id: "e-orch-exa",
    source: "orchestrator",
    target: "exa",
    sourceHandle: "orch-out-top",
    targetHandle: "exa-in",
    wire: "violet",
    meta: {
      payload: '{ "tool": "web_search", "query": "axum sse proxy patterns 2026", "numResults": 4 }',
      compression: "Highlights only — 12.4k -> 2.1k tok",
      cacheHit: "Exa cache: 92%",
      ttft: "310ms",
    },
  },
  {
    id: "e-exa-arch",
    source: "exa",
    target: "architect",
    sourceHandle: "exa-out",
    targetHandle: "arch-in-top",
    wire: "cyan",
    meta: {
      payload: '{ "context": "4 docs + citations", "injected_as": "system" }',
      compression: "Docs trimmed to highlights",
      cacheHit: "n/a",
      ttft: "—",
    },
  },
  {
    id: "e-orch-arch",
    source: "orchestrator",
    target: "architect",
    sourceHandle: "orch-out-mid",
    targetHandle: "arch-in-left",
    wire: "violet",
    meta: {
      payload: '{ "role": "architect", "skill": "rust-architect.md", "turn_budget": 1 }',
      compression: "Skill prefix cached (12h TTL)",
      cacheHit: "Anthropic Cache Hit: 85%",
      ttft: "420ms",
    },
  },
  {
    id: "e-arch-swarm-a",
    source: "architect",
    target: "swarm-a",
    sourceHandle: "arch-out-1",
    targetHandle: "swarm-a-in",
    wire: "cyan",
    meta: {
      payload: '{ "model": "qwen4-35b-a3b", "stream": true, "compressed_tokens": 1650 }',
      compression: "History compressed 14.2k -> 1.8k tok via Strata",
      cacheHit: "Local KV-cache warm",
      ttft: "180ms",
    },
  },
  {
    id: "e-arch-swarm-b",
    source: "architect",
    target: "swarm-b",
    sourceHandle: "arch-out-2",
    targetHandle: "swarm-b-in",
    wire: "emerald",
    meta: {
      payload: '{ "model": "DeepSeek-V3.2-MoE", "stream": true, "compressed_tokens": 1800 }',
      compression: "History compressed 14.2k -> 1.8k tok via Strata",
      cacheHit: "Anthropic Cache Hit: 85%",
      ttft: "420ms",
      breakpoint: true,
    },
  },
  {
    id: "e-arch-swarm-c",
    source: "architect",
    target: "swarm-c",
    sourceHandle: "arch-out-3",
    targetHandle: "swarm-c-in",
    wire: "blue",
    meta: {
      payload: '{ "model": "qwen/qwen3-coder", "stream": true, "compressed_tokens": 1240 }',
      compression: "Spec-only dispatch (no history)",
      cacheHit: "OpenRouter sticky: on",
      ttft: "640ms",
    },
  },
  {
    id: "e-swarm-a-rev",
    source: "swarm-a",
    target: "reviewer",
    sourceHandle: "swarm-a-out",
    targetHandle: "rev-in-top",
    wire: "amber",
    meta: {
      payload: '{ "type": "diff_bundle", "files": 7, "review_round": 1 }',
      compression: "Diffs only, no prose",
      cacheHit: "n/a",
      ttft: "—",
    },
  },
  {
    id: "e-swarm-b-rev",
    source: "swarm-b",
    target: "reviewer",
    sourceHandle: "swarm-b-out",
    targetHandle: "rev-in-bot",
    wire: "amber",
    meta: {
      payload: '{ "type": "diff_bundle", "files": 4, "review_round": 1 }',
      compression: "Diffs only, no prose",
      cacheHit: "n/a",
      ttft: "—",
    },
  },
  {
    id: "e-swarm-c-rev",
    source: "swarm-c",
    target: "reviewer",
    sourceHandle: "swarm-c-out",
    targetHandle: "rev-in-mid",
    wire: "blue",
    meta: {
      payload: '{ "type": "diff_bundle", "files": 3, "review_round": 1 }',
      compression: "Diffs only, no prose",
      cacheHit: "n/a",
      ttft: "—",
    },
  },
  {
    id: "e-orch-img",
    source: "orchestrator",
    target: "image-studio",
    sourceHandle: "orch-out-bot",
    targetHandle: "img-in",
    wire: "magenta",
    meta: {
      payload: '{ "task": "image", "prompt": "neural prism key art", "size": "1024x1024" }',
      compression: "Prompt-enhance via Venice",
      cacheHit: "n/a",
      ttft: "2.1s",
    },
  },
];

export const MOCK_SESSION: SessionStatus = {
  endpoint: "http://localhost:8787/v1",
  strata_connected: true,
  strata_model: "qwen4-35b-a3b-ud-iq4_xs",
  local_split: 82,
  saved_tokens: "48.2k tok",
  session_cost: "$0.14",
  session_live: true,
  active_roles: 8,
  crew: "Hybrid Architect + Local Strata Swarm",
};

export const MOCK_APP: AppStatus = {
  name: "KATANA Studio",
  version: "0.1.0",
  engine: "strata-core v0.9.4",
  proxy: "orch v0.1.0",
  platform: "windows",
};

export const CREW_PRESETS = [
  "Hybrid Architect + Local Strata Swarm",
  "Opus Architect + Venice Private",
  "Full Local (Strata only) — Zero Cloud",
  "Blank Canvas",
];
