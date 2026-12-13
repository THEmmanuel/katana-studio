import { useEffect, useState } from "react";
import type { SessionStatus, Telemetry } from "../types";
import { CREW_PRESETS } from "../data";
import { abortOperator, copyEndpoint, getWorkspaceState } from "../bridge";
import type { WorkspaceStateData } from "../bridge";

interface Props {
  session: SessionStatus;
  telemetry: Telemetry | null;
  view: "launchpad" | "studio";
  onSetView: (v: "launchpad" | "studio") => void;
  onToggleSession: () => void;
  onOpenVault: () => void;
  onOpenSessions: () => void;
  onOpenMonitor: () => void;
}

function KatanaLogo() {
  return (
    <svg width="22" height="22" viewBox="0 0 24 24" fill="none" aria-hidden="true" className="shrink-0">
      <rect x="2" y="2" width="20" height="20" rx="5" fill="#181B24" stroke="#222736" strokeWidth="1.5" />
      <path d="M7.5 12H11.5M12.5 8.5L16.5 6.5M12.5 15.5L16.5 17.5" stroke="#06B6D4" strokeWidth="1.5" strokeLinecap="round" />
      <circle cx="7" cy="12" r="2" fill="#8B5CF6" />
      <circle cx="17" cy="6.5" r="2" fill="#06B6D4" />
      <circle cx="17" cy="17.5" r="2" fill="#10B981" />
    </svg>
  );
}

export default function TopBar({ session, view, onSetView, onToggleSession, onOpenVault, onOpenSessions, onOpenMonitor }: Props) {
  const [crewOpen, setCrewOpen] = useState(false);
  const [crew, setCrew] = useState(session.crew);
  const [copied, setCopied] = useState(false);
  // Context & Files quick view (.katana/ scratchpad state).
  const [ctxOpen, setCtxOpen] = useState(false);
  const [ctx, setCtx] = useState<WorkspaceStateData | null>(null);

  const openContext = async () => {
    setCtxOpen((o) => !o);
    if (!ctxOpen) {
      const s = await getWorkspaceState();
      setCtx(s);
    }
  };

  // A CLI `crew use` / control switch broadcasts a refreshed session; keep the header
  // in lockstep with the daemon instead of only the initial mount value.
  useEffect(() => {
    setCrew(session.crew);
  }, [session.crew]);

  // Step 10: Escape = global emergency kill-switch for the Desktop Operator.
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") void abortOperator();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, []);

  const handleCopy = async () => {
    const ep = await copyEndpoint();
    try {
      await navigator.clipboard.writeText(ep);
    } catch {
      /* clipboard unavailable */
    }
    setCopied(true);
    setTimeout(() => setCopied(false), 1400);
  };

  return (
    <header className="h-topbar-height shrink-0 bg-matte-slate border-b border-panel-border px-gutter-lg flex items-center justify-between gap-gutter-md z-30">
      <div className="flex items-center gap-gutter-md min-w-0">
        <div className="flex items-center gap-gutter-sm shrink-0">
          <KatanaLogo />
          <span className="font-headline text-title-sm text-on-surface tracking-wider uppercase whitespace-nowrap">
            KATANA STUDIO
          </span>
        </div>

        <div className="h-4 w-px bg-panel-border shrink-0" />

        {/* View toggle */}
        <div className="flex items-center p-0.5 rounded-sm bg-obsidian-bg border border-panel-border shrink-0">
          {(["launchpad", "studio"] as const).map((v) => (
            <button
              key={v}
              onClick={() => onSetView(v)}
              className={`px-gutter-sm py-0.5 rounded-xs font-label text-label-sm capitalize transition-colors duration-state-change ${
                view === v ? "bg-surface-elevated text-on-surface" : "text-on-surface-variant hover:text-on-surface"
              }`}
            >
              {v}
            </button>
          ))}
        </div>

        {/* Step 10: Desktop Operator emergency kill-switch (Esc) */}
        <button
          type="button"
          title="Emergency stop: abort all Desktop Operator actions (Esc)"
          onClick={() => {
            void abortOperator();
          }}
          className="inline-flex items-center gap-1 px-gutter-sm py-0.5 rounded-xs border border-reviewer-amber bg-surface-elevated text-reviewer-amber hover:bg-reviewer-amber hover:text-obsidian-bg font-label text-label-sm transition-colors duration-state-change shrink-0"
        >
          <span className="material-symbols-outlined text-body-sm">pan_tool</span>
          <span>STOP</span>
        </button>

        <div className="relative min-w-0">
          <button
            type="button"
            onClick={() => setCrewOpen((o) => !o)}
            className="inline-flex items-center gap-gutter-sm px-gutter-sm py-gutter-xs rounded-sm bg-surface-elevated border border-panel-border hover:border-outline-strong transition-colors duration-state-change min-w-0"
          >
            <span className="w-1.5 h-1.5 rounded-full bg-architect-cyan shrink-0" />
            <span className="font-body text-body-sm text-on-surface-elevated truncate">Crew: {crew}</span>
            <span className="material-symbols-outlined text-body-md text-on-surface-variant shrink-0">expand_more</span>
          </button>
          {crewOpen && (
            <div className="absolute top-full mt-1 left-0 w-80 rounded-md bg-matte-slate border border-panel-border node-shadow z-50 py-1">
              {CREW_PRESETS.map((preset) => (
                <button
                  key={preset}
                  type="button"
                  onClick={() => {
                    setCrew(preset);
                    setCrewOpen(false);
                  }}
                  className={`w-full text-left px-gutter-md py-gutter-sm font-body text-body-sm transition-colors duration-state-change hover:bg-surface-elevated ${
                    preset === crew ? "text-architect-cyan" : "text-on-surface-elevated"
                  }`}
                >
                  <span className="inline-flex items-center gap-gutter-sm">
                    <span className={`w-1.5 h-1.5 rounded-full ${preset === crew ? "bg-architect-cyan" : "bg-outline-strong"}`} />
                    {preset}
                  </span>
                </button>
              ))}
            </div>
          )}
        </div>
      </div>

      <div className="hidden lg:flex items-center gap-gutter-sm px-gutter-md py-gutter-xs rounded-full bg-obsidian-bg border border-panel-border shrink-0">
        <span className={`w-2 h-2 rounded-full animate-pulse-dot shrink-0 ${session.strata_connected ? "bg-swarm-emerald" : "bg-error"}`} />
        <span className="font-label text-label-md text-on-surface-elevated whitespace-nowrap">
          Strata: {session.strata_connected ? "Connected" : "Offline"}
        </span>
        <div className="h-3.5 w-px bg-panel-border" />
        <button
          type="button"
          onClick={handleCopy}
          className="inline-flex items-center gap-gutter-xs px-gutter-sm py-0.5 rounded-full bg-surface-elevated hover:bg-matte-slate border border-panel-border text-on-surface-variant hover:text-on-surface transition-colors duration-state-change"
          title="Copy local API endpoint"
        >
          <span className="font-mono text-mono-sm text-architect-cyan">{session.endpoint}</span>
          <span className="material-symbols-outlined text-body-sm text-on-surface-variant">
            {copied ? "check" : "content_copy"}
          </span>
        </button>
      </div>

      <div className="flex items-center gap-gutter-md shrink-0">
        <div className="hidden xl:flex items-center gap-gutter-md">
          <div className="flex items-center gap-gutter-xs">
            <span className="font-label text-label-sm text-on-surface-muted uppercase">Local Split:</span>
            <span className="font-mono text-mono-sm text-swarm-emerald tabular-nums">{session.local_split}%</span>
          </div>
          <div className="h-3.5 w-px bg-panel-border" />
          <div className="flex items-center gap-gutter-xs">
            <span className="font-label text-label-sm text-on-surface-muted uppercase">Saved:</span>
            <span className="font-mono text-mono-sm text-on-surface-elevated tabular-nums">{session.saved_tokens}</span>
          </div>
          <div className="h-3.5 w-px bg-panel-border" />
          <div className="flex items-center gap-gutter-xs">
            <span className="font-label text-label-sm text-on-surface-muted uppercase">Session:</span>
            <span className="font-mono text-mono-sm text-on-surface-elevated tabular-nums">{session.session_cost}</span>
          </div>
        </div>

        <div className="relative">
          <button
            type="button"
            onClick={openContext}
            className="inline-flex items-center gap-1 px-gutter-sm py-gutter-xs rounded-sm bg-surface-elevated border border-panel-border hover:border-outline-strong text-on-surface-variant hover:text-on-surface font-label text-label-sm transition-colors duration-state-change"
            title="Context & Files (.katana/)"
          >
            <span className="material-symbols-outlined text-body-md">schema</span>
          </button>
          {ctxOpen && (
            <div className="absolute top-full mt-1 right-0 w-72 rounded-md bg-matte-slate border border-panel-border node-shadow z-50 p-gutter-md flex flex-col gap-gutter-xs">
              <div className="font-label text-label-sm text-on-surface-muted uppercase tracking-wider">Context & Files</div>
              {ctx ? (
                <>
                  <div className="font-mono text-mono-xs text-on-surface-elevated">workspace: {ctx.workspace}</div>
                  <div className="font-mono text-mono-xs text-on-surface-variant">
                    git: {ctx.is_git ? "repo" : "mtime+hash"} · tracked: {ctx.tracked_files} ·
                    offload: {ctx.offload.files} files ({Math.round(ctx.offload.bytes / 1024)} KB)
                  </div>
                  {ctx.porcelain.length > 0 && (
                    <div className="font-mono text-mono-xs text-on-surface-variant max-h-32 overflow-y-auto">
                      {ctx.porcelain.slice(0, 8).map((l, i) => (
                        <div key={i}>{l}</div>
                      ))}
                    </div>
                  )}
                  {ctx.node_writes.length > 0 && (
                    <div className="font-mono text-mono-xs text-swarm-emerald truncate">
                      last write: {ctx.node_writes[ctx.node_writes.length - 1]}
                    </div>
                  )}
                </>
              ) : (
                <div className="font-mono text-mono-xs text-on-surface-muted">loading…</div>
              )}
            </div>
          )}
        </div>
        <button
          type="button"
          onClick={onOpenVault}
          className="inline-flex items-center gap-1 px-gutter-sm py-gutter-xs rounded-sm bg-surface-elevated border border-panel-border hover:border-outline-strong text-on-surface-variant hover:text-on-surface font-label text-label-sm transition-colors duration-state-change"
          title="Provider & MCP Vault"
        >
          <span className="material-symbols-outlined text-body-md">vault</span>
        </button>
        <button
          type="button"
          onClick={onOpenSessions}
          className="inline-flex items-center gap-1 px-gutter-sm py-gutter-xs rounded-sm bg-surface-elevated border border-panel-border hover:border-outline-strong text-on-surface-variant hover:text-on-surface font-label text-label-sm transition-colors duration-state-change"
          title="Sessions & Telemetry"
        >
          <span className="material-symbols-outlined text-body-md">monitoring</span>
        </button>
        <button
          type="button"
          onClick={onOpenMonitor}
          className="inline-flex items-center gap-1 px-gutter-sm py-gutter-xs rounded-sm bg-surface-elevated border border-panel-border hover:border-outline-strong text-on-surface-variant hover:text-on-surface font-label text-label-sm transition-colors duration-state-change"
          title="Monitor Settings"
        >
          <span className="material-symbols-outlined text-body-md">monitor_heart</span>
        </button>

        <button
          type="button"
          onClick={onToggleSession}
          className={`inline-flex items-center gap-gutter-sm px-gutter-md py-gutter-xs rounded-sm font-label text-label-md whitespace-nowrap transition-opacity duration-state-change ${
            session.session_live
              ? "bg-gradient-to-r from-swarm-emerald to-architect-cyan text-on-swarm-emerald glow-session-btn hover:opacity-95"
              : "bg-surface-elevated border border-panel-border text-on-surface hover:border-outline-strong"
          }`}
        >
          {session.session_live ? (
            <>
              <span className="w-1.5 h-1.5 rounded-full bg-on-swarm-emerald" />
              <span>Session Live</span>
              <span className="material-symbols-outlined text-body-md">pause</span>
            </>
          ) : (
            <>
              <span className="material-symbols-outlined text-body-md">play_arrow</span>
              <span>Begin Session</span>
            </>
          )}
        </button>
      </div>
    </header>
  );
}
