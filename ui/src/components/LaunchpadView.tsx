import { useEffect, useState } from "react";
import { getSessionStatus, getProviders, getCrews } from "../bridge";
import type { ProviderRow, SessionStatus } from "../types";
import { CREW_PRESETS } from "../data";

const RECENT_SESSIONS = [
  { name: "rust-orchestrator-scaffold", when: "2h ago", tokens: "12.4k", cost: "$0.03" },
  { name: "sse-proxy-benchmark", when: "yesterday", tokens: "8.1k", cost: "$0.02" },
  { name: "mcp-vault-experiment", when: "3d ago", tokens: "22.7k", cost: "$0.07" },
];

function HealthPill({ label, ok, detail }: { label: string; ok: boolean; detail?: string }) {
  return (
    <div className="flex items-center gap-gutter-sm px-gutter-md py-gutter-xs rounded-full bg-obsidian-bg border border-panel-border">
      <span className={`w-2 h-2 rounded-full animate-pulse-dot ${ok ? "bg-swarm-emerald" : "bg-error"}`} />
      <span className="font-label text-label-md text-on-surface-elevated">{label}</span>
      {detail && <span className="font-mono text-mono-xs text-on-surface-muted">{detail}</span>}
    </div>
  );
}

export default function LaunchpadView({ onBegin }: { onBegin: (crew: string) => void }) {
  const [session, setSession] = useState<SessionStatus | null>(null);
  const [providers, setProviders] = useState<ProviderRow[]>([]);
  const [crew, setCrew] = useState(CREW_PRESETS[0]);
  const [workspace, setWorkspace] = useState("./orchestrator");

  useEffect(() => {
    getSessionStatus().then(setSession);
    getProviders().then(setProviders);
    getCrews().then((crews) => {
      if (crews.length > 0) setCrew(crews[0].name);
    });
  }, []);

  const enabled = (name: string) => providers.find((p) => p.name === name)?.enabled ?? false;
  const strataOk = session?.strata_connected ?? false;

  return (
    <div className="flex-1 flex flex-col items-center justify-center px-gutter-xl py-gutter-xl gap-gutter-lg orch-dot-canvas overflow-y-auto">
      {/* Header */}
      <div className="flex flex-col items-center gap-gutter-sm text-center">
        <div className="flex items-center gap-gutter-sm">
          <svg width="34" height="34" viewBox="0 0 24 24" fill="none" aria-hidden="true">
            <rect x="2" y="2" width="20" height="20" rx="5" fill="#181B24" stroke="#222736" strokeWidth="1.5" />
            <path d="M7.5 12H11.5M12.5 8.5L16.5 6.5M12.5 15.5L16.5 17.5" stroke="#06B6D4" strokeWidth="1.5" strokeLinecap="round" />
            <circle cx="7" cy="12" r="2" fill="#8B5CF6" />
            <circle cx="17" cy="6.5" r="2" fill="#06B6D4" />
            <circle cx="17" cy="17.5" r="2" fill="#10B981" />
          </svg>
          <h1 className="font-display text-display-lg text-on-surface tracking-tight">KATANA Studio</h1>
        </div>
        <p className="font-body text-body-md text-on-surface-variant max-w-xl">
          Select a saved multi-agent crew or start on a blank node canvas to spin up your local
          OpenAI-compatible endpoint.
        </p>
      </div>

      {/* Health pills */}
      <div className="flex flex-wrap items-center justify-center gap-gutter-sm">
        <HealthPill label="Strata" ok={strataOk} detail={strataOk ? session?.strata_model : "offline"} />
        <HealthPill label="OpenRouter" ok={enabled("openrouter")} detail={enabled("openrouter") ? "key set" : "no key"} />
        <HealthPill label="Venice AI" ok={enabled("venice")} detail={enabled("venice") ? "key set" : "no key"} />
        <HealthPill label="Exa Search" ok={enabled("exa")} detail={enabled("exa") ? "MCP" : "off"} />
      </div>

      {/* Workspace target bar */}
      <div className="w-full max-w-3xl flex items-center gap-gutter-sm px-gutter-md py-gutter-sm rounded-md bg-matte-slate border border-panel-border">
        <span className="material-symbols-outlined text-body-md text-on-surface-variant">folder_open</span>
        <span className="font-label text-label-sm text-on-surface-muted uppercase shrink-0">Workspace</span>
        <input
          value={workspace}
          onChange={(e) => setWorkspace(e.target.value)}
          className="flex-1 min-w-0 bg-transparent border-0 focus:ring-0 p-0 font-mono text-mono-sm text-on-surface"
        />
      </div>

      {/* Crew preset grid 2x2 */}
      <div className="w-full max-w-3xl grid grid-cols-2 gap-gutter-md">
        {CREW_PRESETS.map((preset, i) => {
          const selected = preset === crew;
          const acc = [
            { b: "border-architect-cyan", g: "glow-cyan" },
            { b: "border-orchestrator-violet", g: "glow-violet" },
            { b: "border-swarm-emerald", g: "glow-emerald" },
            { b: "border-outline-strong", g: "glow-violet" },
          ][i] || { b: "border-outline-strong", g: "glow-violet" };
          return (
            <button
              key={preset}
              onClick={() => setCrew(preset)}
              className={`text-left p-gutter-md rounded-md bg-matte-slate border transition-colors duration-state-change ${
                selected ? `${acc.b} ${acc.g}` : "border-panel-border hover:border-outline-strong"
              }`}
            >
              <div className="flex items-center gap-gutter-sm mb-gutter-xs">
                <span className={`w-2 h-2 rounded-full ${selected ? "bg-architect-cyan" : "bg-outline-strong"}`} />
                <span className="font-headline text-title-sm text-on-surface">{preset}</span>
              </div>
              <p className="font-body text-body-sm text-on-surface-variant">
                {i === 3
                  ? "Empty canvas — wire your own agents from the sidebar."
                  : "Architect plans, local Strata swarm builds, cloud reviews."}
              </p>
            </button>
          );
        })}
      </div>

      {/* Recent sessions */}
      <div className="w-full max-w-3xl rounded-md bg-matte-slate border border-panel-border">
        <div className="px-gutter-md py-gutter-sm border-b border-panel-border flex items-center justify-between">
          <span className="font-label text-label-sm text-on-surface-muted uppercase tracking-wider">Recent Sessions</span>
        </div>
        <ul className="divide-y divide-panel-border">
          {RECENT_SESSIONS.map((s) => (
            <li key={s.name} className="px-gutter-md py-gutter-sm flex items-center justify-between gap-gutter-md">
              <div className="flex items-center gap-gutter-sm min-w-0">
                <span className="material-symbols-outlined text-body-md text-on-surface-muted">history</span>
                <span className="font-mono text-mono-sm text-on-surface-elevated truncate">{s.name}</span>
              </div>
              <div className="flex items-center gap-gutter-md shrink-0">
                <span className="font-mono text-mono-xs text-on-surface-muted">{s.when}</span>
                <span className="font-mono text-mono-xs text-swarm-emerald">{s.tokens} tok</span>
                <span className="font-mono text-mono-xs text-on-surface-variant">{s.cost}</span>
              </div>
            </li>
          ))}
        </ul>
      </div>

      {/* Begin Session */}
      <button
        onClick={() => onBegin(crew)}
        className="inline-flex items-center gap-gutter-sm px-gutter-xl py-gutter-md rounded-md bg-gradient-to-r from-swarm-emerald to-architect-cyan text-on-swarm-emerald font-label text-label-md glow-session-btn hover:opacity-95 transition-opacity"
      >
        <span className="material-symbols-outlined text-body-md">play_arrow</span>
        Begin Session
      </button>
    </div>
  );
}
