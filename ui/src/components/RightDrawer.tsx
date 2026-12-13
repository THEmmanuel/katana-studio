import { useEffect, useState } from "react";
import type { BoardTaskLive, ProposedFile } from "../types";
import { forceReleaseLock, getContextDoc, getLocks, getSkills, getWorkspaceState, refreshContextDoc, saveContextDoc } from "../bridge";
import type { ActiveLockRow, ContextDocData, SkillRow, WorkspaceStateData } from "../bridge";
import type { Selection } from "./StudioCanvas";

const FALLBACK_TASKS: BoardTaskLive[] = [
  { id: 1, session_id: "", node_id: null, label: "Define OpenAI-compatible schema", assignee: "Qwen3-Coder", state: "done" },
  { id: 2, session_id: "", node_id: null, label: "Configure CLI clap commands", assignee: "Qwen3-Coder", state: "done" },
  { id: 3, session_id: "", node_id: null, label: "Build Axum SSE streaming proxy", assignee: "DeepSeek-V3.2", state: "in-progress" },
  { id: 4, session_id: "", node_id: null, label: "Run cargo check & reviewer pass", assignee: "Queued", state: "queued" },
];

function taskVisual(state: string) {
  if (state === "done")
    return { icon: "check_box", iconCls: "text-swarm-emerald", cardCls: "bg-obsidian-bg border-panel-border", textCls: "text-on-surface-variant line-through", subCls: "text-on-surface-muted" };
  if (state === "in-progress")
    return { icon: "autorenew", iconCls: "text-swarm-emerald", cardCls: "bg-surface-elevated border-swarm-emerald", textCls: "text-on-surface", subCls: "text-swarm-emerald" };
  return { icon: "check_box_outline_blank", iconCls: "text-on-surface-muted", cardCls: "bg-obsidian-bg border-panel-border", textCls: "text-on-surface-elevated", subCls: "text-on-surface-muted" };
}

interface Props {
  selection: Selection | null;
  boardTasks: BoardTaskLive[];
  proposedFiles: ProposedFile[];
  onApplyFiles: () => void;
  open: boolean;
  onToggle: () => void;
  /** Bumped on every `locksUpdated` WS event for live Active Locks refresh. */
  locksTick?: number;
}

export default function RightDrawer({ selection, boardTasks, proposedFiles, onApplyFiles, open, onToggle, locksTick = 0 }: Props) {
  const [tab, setTab] = useState<"board" | "wire" | "context">("board");
  const tasks = boardTasks.length > 0 ? boardTasks : FALLBACK_TASKS;
  const done = tasks.filter((t) => t.state === "done").length;
  const [ctx, setCtx] = useState<WorkspaceStateData | null>(null);
  const [skills, setSkills] = useState<SkillRow[]>([]);
  // Universal cross-session context viewer/editor (.katana/CONTEXT.md).
  const [ctxDoc, setCtxDoc] = useState<ContextDocData | null>(null);
  const [ctxDraft, setCtxDraft] = useState<string>("");
  const [ctxMsg, setCtxMsg] = useState<string>("");
  // Step 11: live resource leases (who is editing which file right now).
  const [locks, setLocks] = useState<ActiveLockRow[]>([]);

  // Context & Files tab: live .katana/ state + skills/MCP connectors + locks.
  // locksTick bumps on `locksUpdated` WS events so the panel updates live.
  useEffect(() => {
    if (tab === "context") {
      getWorkspaceState().then(setCtx);
      getSkills().then(setSkills);
      getLocks().then(setLocks);
      getContextDoc().then((d) => {
        setCtxDoc(d);
        setCtxDraft(d.text);
      });
    }
  }, [tab, locksTick]);

  if (!open) {
    return (
      <aside className="w-10 shrink-0 bg-matte-slate border-l border-panel-border flex flex-col items-center py-gutter-md">
        <button type="button" onClick={onToggle} className="material-symbols-outlined text-body-md text-on-surface-variant hover:text-on-surface" title="Expand inspector">
          chevron_left
        </button>
      </aside>
    );
  }

  const wire = selection?.type === "edge" ? selection : null;
  const node = selection?.type === "node" ? selection : null;

  return (
    <aside className="w-drawer-right shrink-0 bg-matte-slate border-l border-panel-border flex flex-col justify-between p-gutter-md gap-gutter-md overflow-y-auto">
      <div className="flex flex-col gap-gutter-md">
        <div className="flex items-center justify-between">
          <div role="tablist" className="grid grid-cols-3 p-gutter-xs rounded-DEFAULT bg-obsidian-bg border border-panel-border flex-1">
            <button
              role="tab"
              aria-selected={tab === "board"}
              onClick={() => setTab("board")}
              className={`px-gutter-sm py-1.5 rounded-sm font-label text-label-md text-center transition-colors duration-state-change ${
                tab === "board" ? "bg-surface-elevated text-on-surface" : "text-on-surface-variant hover:text-on-surface"
              }`}
            >
              Board
            </button>
            <button
              role="tab"
              aria-selected={tab === "wire"}
              onClick={() => setTab("wire")}
              className={`px-gutter-sm py-1.5 rounded-sm font-label text-label-md text-center transition-colors duration-state-change ${
                tab === "wire" ? "bg-surface-elevated text-on-surface" : "text-on-surface-variant hover:text-on-surface"
              }`}
            >
              Wire
            </button>
            <button
              role="tab"
              aria-selected={tab === "context"}
              onClick={() => setTab("context")}
              className={`px-gutter-sm py-1.5 rounded-sm font-label text-label-md text-center transition-colors duration-state-change ${
                tab === "context" ? "bg-surface-elevated text-on-surface" : "text-on-surface-variant hover:text-on-surface"
              }`}
            >
              Context & Files
            </button>
          </div>
          <button type="button" onClick={onToggle} className="ml-gutter-sm material-symbols-outlined text-body-md text-on-surface-variant hover:text-on-surface" title="Collapse drawer">
            chevron_right
          </button>
        </div>

        {tab === "board" ? (
          <div className="flex flex-col gap-gutter-md">
            <h2 className="font-label text-label-sm text-on-surface-muted uppercase tracking-wider">
              Architect Master Checklist ({done}/{tasks.length} Done)
            </h2>
            <ul className="flex flex-col gap-gutter-sm">
              {tasks.map((t) => {
                const v = taskVisual(t.state);
                return (
                  <li key={t.id} className={`p-gutter-sm rounded-DEFAULT border flex items-start gap-gutter-sm ${v.cardCls}`}>
                    <span className={`material-symbols-outlined text-body-md shrink-0 mt-0.5 ${v.iconCls}`}>{v.icon}</span>
                    <div className="flex flex-col gap-0.5 min-w-0">
                      <span className={`font-body text-body-sm ${v.textCls}`}>{t.label}</span>
                      <span className={`font-mono text-mono-xs ${v.subCls}`}>{t.assignee || t.state}</span>
                    </div>
                  </li>
                );
              })}
            </ul>

            {proposedFiles.length > 0 && (
              <div className="p-gutter-md rounded-DEFAULT bg-obsidian-bg border border-reviewer-amber flex flex-col gap-gutter-sm">
                <div className="flex items-center justify-between">
                  <h3 className="font-label text-label-sm text-reviewer-amber uppercase tracking-wider">
                    Proposed Files ({proposedFiles.length})
                  </h3>
                  <button
                    onClick={onApplyFiles}
                    className="inline-flex items-center gap-1 px-gutter-sm py-0.5 rounded-xs bg-gradient-to-r from-swarm-emerald to-architect-cyan text-on-swarm-emerald font-label text-label-sm hover:opacity-95"
                  >
                    <span className="material-symbols-outlined text-body-sm">download</span>
                    Apply
                  </button>
                </div>
                <ul className="flex flex-col gap-gutter-xs">
                  {proposedFiles.map((f) => (
                    <li key={f.id} className="flex items-center gap-gutter-sm">
                      <span className="material-symbols-outlined text-body-sm text-on-surface-muted">description</span>
                      <span className="font-mono text-mono-xs text-on-surface-elevated truncate">{f.path}</span>
                    </li>
                  ))}
                </ul>
                <p className="font-body text-body-sm text-on-surface-muted">
                  Auto-approve is off — review and apply to write these into the workspace.
                </p>
              </div>
            )}
          </div>
        ) : tab === "context" ? (
          <div className="flex flex-col gap-gutter-md">
            <h2 className="font-label text-label-sm text-on-surface-muted uppercase tracking-wider">
              Context & Files (.katana/)
            </h2>
            {ctx && (
              <>
                <div className="flex flex-wrap items-center gap-gutter-xs">
                  <span className="inline-flex items-center gap-1 px-gutter-sm py-0.5 rounded-xs bg-cyan-container border border-architect-cyan font-mono text-mono-xs text-on-cyan-container">
                    git: {ctx.is_git ? "repo" : "mtime+hash"}
                  </span>
                  <span className="inline-flex items-center gap-1 px-gutter-sm py-0.5 rounded-xs bg-surface-elevated border border-panel-border font-mono text-mono-xs text-on-surface-elevated tabular-nums">
                    tracked: {ctx.tracked_files}
                  </span>
                  <span className="inline-flex items-center gap-1 px-gutter-sm py-0.5 rounded-xs bg-surface-elevated border border-panel-border font-mono text-mono-xs text-on-surface-elevated tabular-nums">
                    offload: {ctx.offload.files} files · {Math.round(ctx.offload.bytes / 1024)} KB
                  </span>
                </div>
                {ctx.porcelain.length > 0 && (
                  <div className="p-gutter-sm rounded-DEFAULT bg-obsidian-bg border border-panel-border font-mono text-mono-xs text-on-surface-variant max-h-40 overflow-y-auto">
                    {ctx.porcelain.slice(0, 12).map((l, i) => (
                      <div key={i}>{l}</div>
                    ))}
                  </div>
                )}
                {ctx.node_writes.length > 0 && (
                  <div className="flex flex-col gap-gutter-xs">
                    <h3 className="font-label text-label-sm text-on-surface-muted uppercase tracking-wider">Node writes</h3>
                    {ctx.node_writes.slice(-5).map((w, i) => (
                      <div key={i} className="font-mono text-mono-xs text-on-surface-variant truncate">{w}</div>
                    ))}
                  </div>
                )}
                {ctx.plan_md && (
                  <div className="flex flex-col gap-gutter-xs">
                    <h3 className="font-label text-label-sm text-on-surface-muted uppercase tracking-wider">PLAN.md preview</h3>
                    <pre className="whitespace-pre-wrap font-mono text-mono-xs text-on-surface-variant max-h-40 overflow-y-auto">
                      {ctx.plan_md.slice(0, 600)}
                    </pre>
                  </div>
                )}
                {ctxDoc && (
                  <div className="flex flex-col gap-gutter-xs">
                    <div className="flex items-center justify-between gap-gutter-xs">
                      <h3 className="font-label text-label-sm text-on-surface-muted uppercase tracking-wider">
                        CONTEXT.md (universal)
                      </h3>
                      <span className="inline-flex items-center px-gutter-sm py-0.5 rounded-xs bg-cyan-container border border-architect-cyan font-mono text-mono-xs text-on-cyan-container tabular-nums">
                        {ctxDoc.tokens} / {ctxDoc.cap_tokens} tok
                      </span>
                    </div>
                    <textarea
                      value={ctxDraft}
                      onChange={(e) => setCtxDraft(e.target.value)}
                      spellCheck={false}
                      aria-label="Edit .katana/CONTEXT.md"
                      className="w-full h-48 resize-y rounded-xs bg-obsidian-bg border border-panel-border p-gutter-sm font-mono text-mono-xs text-on-surface-variant focus:border-architect-cyan focus:outline-none"
                    />
                    <div className="flex flex-wrap items-center gap-gutter-xs">
                      <button
                        type="button"
                        onClick={async () => {
                          const r = await saveContextDoc(ctxDraft);
                          setCtxMsg(r.ok ? "saved" : "save failed (over cap?)");
                        }}
                        className="px-gutter-sm py-0.5 rounded-xs bg-surface-elevated border border-panel-border font-mono text-mono-xs text-on-surface-elevated hover:text-architect-cyan"
                      >
                        Save edits
                      </button>
                      <button
                        type="button"
                        onClick={async () => {
                          const r = await refreshContextDoc();
                          if (r.ok) {
                            const d = await getContextDoc();
                            setCtxDoc(d);
                            setCtxDraft(d.text);
                            setCtxMsg(`compacted & refreshed (${d.tokens} tok)`);
                          } else {
                            setCtxMsg("refresh failed");
                          }
                        }}
                        className="px-gutter-sm py-0.5 rounded-xs bg-surface-elevated border border-swarm-emerald font-mono text-mono-xs text-swarm-emerald hover:text-on-surface"
                      >
                        Compact &amp; Refresh Context
                      </button>
                      {ctxMsg && (
                        <span className="font-mono text-mono-xs text-on-surface-muted">{ctxMsg}</span>
                      )}
                    </div>
                  </div>
                )}
              </>
            )}
            <div className="flex flex-col gap-gutter-xs">
              <h3 className="font-label text-label-sm text-on-surface-muted uppercase tracking-wider">
                Active Locks / In-Flight Work
              </h3>
              {locks.length === 0 ? (
                <p className="font-body text-body-sm text-on-surface-muted">
                  No resource leases held — workers, IDE clients, and the Desktop Operator have the field.
                </p>
              ) : (
                locks.map((l) => (
                  <div
                    key={l.id}
                    className="flex items-center justify-between gap-gutter-xs px-gutter-sm py-gutter-xs rounded-sm bg-obsidian-bg border border-panel-border"
                  >
                    <div className="min-w-0">
                      <div className="font-mono text-mono-xs text-on-surface truncate">
                        {l.resource_key}
                      </div>
                      <div className="font-mono text-mono-xs text-on-surface-muted truncate">
                        {l.holder_id} · {l.holder_model} · {Math.max(0, Math.round(l.remaining_ttl_ms / 1000))}s ttl
                      </div>
                    </div>
                    <button
                      type="button"
                      title="Force release this lease"
                      onClick={async () => {
                        await forceReleaseLock(l.id);
                        setLocks(await getLocks());
                      }}
                      className="px-gutter-sm py-0.5 rounded-xs border border-reviewer-amber bg-surface-elevated font-mono text-mono-xs text-reviewer-amber hover:bg-reviewer-amber hover:text-obsidian-bg shrink-0"
                    >
                      Force Release
                    </button>
                  </div>
                ))
              )}
            </div>
            {skills.length > 0 && (
              <div className="flex flex-col gap-gutter-xs">
                <h3 className="font-label text-label-sm text-on-surface-muted uppercase tracking-wider">Active Skills / MCP</h3>
                <div className="flex flex-wrap items-center gap-gutter-xs">
                  {skills.map((s) => (
                    <span key={s.name} className="inline-flex items-center gap-1 px-gutter-sm py-0.5 rounded-xs bg-surface-elevated border border-panel-border font-mono text-mono-xs text-on-surface-elevated">
                      {s.name}
                    </span>
                  ))}
                </div>
              </div>
            )}
          </div>
        ) : (
          <div className="flex flex-col gap-gutter-sm">
            <h2 className="font-label text-label-sm text-on-surface-muted uppercase tracking-wider">
              {wire ? "Active Wire Payload" : node ? "Selected Node Telemetry" : "Active Wire Payload"}
            </h2>
            <div className="p-gutter-sm rounded-DEFAULT bg-obsidian-bg border border-panel-border font-mono text-mono-xs text-on-surface-variant leading-relaxed">
              <div className="text-architect-cyan mb-1">// {wire ? wire.label : node ? node.label : "Architect → Dev Swarm B"}</div>
              {wire && <div>{String(wire.meta.payload ?? "{ }")}</div>}
              {node && (
                <>
                  <div>{`model: ${String(node.meta.model ?? "—")}`}</div>
                  <div>{`provider: ${String(node.meta.provider ?? "local")}`}</div>
                  <div>{`status: ${String(node.meta.status ?? "idle")}`}</div>
                </>
              )}
              {!wire && !node && (
                <>
                  <div>{'{ "model": "DeepSeek-V3.2-MoE",'}</div>
                  <div>{'  "stream": true,'}</div>
                  <div>{'  "compressed_tokens": 1800 }'}</div>
                </>
              )}
            </div>
            {!selection && (
              <p className="font-body text-body-sm text-on-surface-muted">Click a wire or node on the canvas to inspect its live payload.</p>
            )}
          </div>
        )}
      </div>

      <section className="rounded-md bg-obsidian-bg border border-panel-border p-gutter-md flex flex-col gap-gutter-sm">
        <div className="flex items-center justify-between gap-gutter-xs">
          <h2 className="font-label text-label-sm text-on-surface-muted uppercase tracking-wider">
            {selection ? "Selected Telemetry" : "Selected Wire Telemetry"}
          </h2>
          <span className="w-2 h-2 rounded-full" style={{ background: WIRE_COLOR(String(selection?.meta.wire ?? selection?.meta.accent ?? "cyan")) }} />
        </div>
        <p className="font-mono text-mono-xs text-on-surface-elevated leading-relaxed text-balance">
          {wire ? String(wire.meta.compression ?? "History compressed 14.2k → 1.8k tok via Strata") : "History compressed 14.2k → 1.8k tok via Strata"}
        </p>
        <div className="flex flex-wrap items-center gap-gutter-xs pt-gutter-xs border-t border-panel-border">
          <span className="inline-flex items-center gap-1 px-gutter-sm py-0.5 rounded-xs bg-cyan-container border border-architect-cyan font-mono text-mono-xs text-on-cyan-container">
            {wire ? String(wire.meta.cacheHit ?? "Anthropic Cache Hit: 85%") : "Anthropic Cache Hit: 85%"}
          </span>
          <span className="inline-flex items-center gap-1 px-gutter-sm py-0.5 rounded-xs bg-surface-elevated border border-panel-border font-mono text-mono-xs text-on-surface-elevated tabular-nums">
            {wire ? String(wire.meta.ttft ?? "420ms TTFT") : "420ms TTFT"}
          </span>
        </div>
      </section>
    </aside>
  );
}

function WIRE_COLOR(name: string): string {
  const map: Record<string, string> = {
    violet: "#8B5CF6",
    cyan: "#06B6D4",
    emerald: "#10B981",
    amber: "#F59E0B",
    magenta: "#EC4899",
    blue: "#3B82F6",
    slate: "#2D3039",
  };
  return map[name] ?? "#06B6D4";
}
