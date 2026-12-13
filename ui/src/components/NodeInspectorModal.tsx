import { useEffect, useState } from "react";
import Modal from "./Modal";
import { getPipelineStatus, getMcps, resumePipeline } from "../bridge";
import type { KatanaNodeData, McpServerRow } from "../types";

const KNOWN_SKILLS = ["rust-architect.md", "code-review.md"];

export default function NodeInspectorModal({
  node,
  nodeId,
  paused,
  blueprint,
  onClose,
}: {
  node: KatanaNodeData;
  nodeId: string;
  paused: boolean;
  blueprint: unknown;
  onClose: () => void;
}) {
  const [maxRounds, setMaxRounds] = useState(3);
  const [breakpoint, setBreakpoint] = useState(false);
  const [edited, setEdited] = useState("");
  const [mcps, setMcps] = useState<McpServerRow[]>([]);
  const [attachedMcps, setAttachedMcps] = useState<Record<string, boolean>>({});
  const [attachedSkills, setAttachedSkills] = useState<Record<string, boolean>>({});

  useEffect(() => {
    getPipelineStatus().then((s) => setMaxRounds(s.max_rounds || 3));
    getMcps().then(setMcps);
    if (blueprint) {
      setEdited(typeof blueprint === "string" ? blueprint : JSON.stringify(blueprint, null, 2));
    }
  }, [blueprint]);

  const approve = async () => {
    await resumePipeline(nodeId, edited ? { blueprint: edited } : undefined);
    onClose();
  };

  const inputCls =
    "w-full px-gutter-sm py-gutter-xs rounded-sm bg-obsidian-bg border border-panel-border font-mono text-mono-xs text-on-surface focus:outline-none focus:border-outline-strong";

  return (
    <Modal title={`Node Inspector — ${node.title}`} icon="tune" onClose={onClose} wide>
      <div className="grid grid-cols-2 gap-gutter-lg">
        {/* Left: node settings */}
        <div className="flex flex-col gap-gutter-md">
          <section className="p-gutter-md rounded-DEFAULT bg-obsidian-bg border border-panel-border">
            <h3 className="font-label text-label-sm text-on-surface-muted uppercase tracking-wider mb-gutter-sm">
              Model Assignment
            </h3>
            <div className="flex flex-col gap-gutter-xs">
              <span className="font-body text-body-sm text-on-surface-variant">
                {node.provider || "local"} · <span className="font-mono text-mono-xs text-architect-cyan">{node.kind}</span>
              </span>
              {node.models && node.models.length > 0 && (
                <select defaultValue={node.model} className={inputCls} onClick={(e) => e.stopPropagation()}>
                  {node.models.map((m) => (
                    <option key={m} value={m}>{m}</option>
                  ))}
                </select>
              )}
            </div>
          </section>

          <section className="p-gutter-md rounded-DEFAULT bg-obsidian-bg border border-panel-border">
            <h3 className="font-label text-label-sm text-on-surface-muted uppercase tracking-wider mb-gutter-sm">
              Execution & Loop Rules
            </h3>
            <div className="flex items-center justify-between mb-gutter-sm">
              <span className="font-body text-body-sm text-on-surface-elevated">Max reviewer rounds</span>
              <div className="flex items-center gap-gutter-xs">
                <button onClick={() => setMaxRounds((r) => Math.max(1, r - 1))} className="w-6 h-6 rounded-xs bg-surface-elevated border border-panel-border text-on-surface-variant">−</button>
                <span className="font-mono text-mono-sm text-on-surface w-6 text-center">{maxRounds}</span>
                <button onClick={() => setMaxRounds((r) => Math.min(9, r + 1))} className="w-6 h-6 rounded-xs bg-surface-elevated border border-panel-border text-on-surface-variant">+</button>
              </div>
            </div>
            <label className="flex items-center justify-between cursor-pointer">
              <span className="font-body text-body-sm text-on-surface-elevated">Pause at breakpoint</span>
              <button
                onClick={() => setBreakpoint((b) => !b)}
                className={`w-10 h-5 rounded-full border transition-colors ${breakpoint ? "bg-reviewer-amber border-reviewer-amber" : "bg-obsidian-bg border-panel-border"}`}
              >
                <span className={`block w-4 h-4 rounded-full bg-on-surface transition-transform ${breakpoint ? "translate-x-5" : "translate-x-0.5"}`} />
              </button>
            </label>
          </section>

          <section className="p-gutter-md rounded-DEFAULT bg-obsidian-bg border border-panel-border">
            <h3 className="font-label text-label-sm text-on-surface-muted uppercase tracking-wider mb-gutter-sm">
              Scoped Skills & MCP
            </h3>
            <div className="flex flex-wrap gap-gutter-xs mb-gutter-sm">
              {KNOWN_SKILLS.map((s) => (
                <button
                  key={s}
                  onClick={() => setAttachedSkills((a) => ({ ...a, [s]: !a[s] }))}
                  className={`inline-flex items-center gap-1 px-gutter-sm py-0.5 rounded-xs border font-mono text-mono-xs ${
                    attachedSkills[s] ? "bg-violet-container border-orchestrator-violet text-on-violet-container" : "bg-surface-elevated border-panel-border text-on-surface-variant"
                  }`}
                >
                  <span className="material-symbols-outlined text-body-sm">description</span>
                  {s}
                </button>
              ))}
            </div>
            <div className="flex flex-col gap-gutter-xs">
              {mcps.map((m) => (
                <label key={m.id} className="flex items-center gap-gutter-sm cursor-pointer">
                  <input
                    type="checkbox"
                    checked={!!attachedMcps[m.name]}
                    onChange={() => setAttachedMcps((a) => ({ ...a, [m.name]: !a[m.name] }))}
                    className="accent-architect-cyan"
                  />
                  <span className="font-mono text-mono-xs text-on-surface-elevated">{m.name}</span>
                  <span className="font-body text-body-sm text-on-surface-muted">{m.transport}</span>
                </label>
              ))}
              {mcps.length === 0 && <span className="font-body text-body-sm text-on-surface-muted">No MCP servers registered.</span>}
            </div>
          </section>
        </div>

        {/* Right: blueprint editor */}
        <div className="flex flex-col gap-gutter-md">
          <section className="p-gutter-md rounded-DEFAULT bg-obsidian-bg border border-panel-border flex flex-col flex-1">
            <div className="flex items-center justify-between mb-gutter-sm">
              <h3 className="font-label text-label-sm text-on-surface-muted uppercase tracking-wider">
                Architect Blueprint {paused && <span className="text-reviewer-amber">· PAUSED</span>}
              </h3>
              {paused && (
                <span className="inline-flex items-center gap-1 px-gutter-sm py-0.5 rounded-xs bg-amber-container border border-reviewer-amber font-mono text-mono-xs text-on-amber-container">
                  <span className="material-symbols-outlined text-body-sm">pause</span>
                  awaiting release
                </span>
              )}
            </div>
            <textarea
              value={edited}
              onChange={(e) => setEdited(e.target.value)}
              placeholder={paused ? "Edit the blueprint before releasing to the Dev Swarm…" : "No active blueprint. Run a pipeline to generate one."}
              className="flex-1 min-h-[280px] w-full px-gutter-sm py-gutter-sm rounded-sm bg-obsidian-bg border border-panel-border font-mono text-mono-xs text-on-surface-variant leading-relaxed focus:outline-none focus:border-outline-strong resize-none"
            />
            <div className="pt-gutter-sm mt-gutter-sm border-t border-panel-border flex items-center justify-between">
              <span className="font-mono text-mono-xs text-on-surface-muted">
                {edited.length} chars · node {nodeId}
              </span>
              <button
                onClick={approve}
                disabled={!paused}
                className={`inline-flex items-center gap-gutter-sm px-gutter-md py-gutter-xs rounded-sm font-label text-label-md transition-opacity ${
                  paused
                    ? "bg-gradient-to-r from-swarm-emerald to-architect-cyan text-on-swarm-emerald hover:opacity-95"
                    : "bg-surface-elevated text-on-surface-muted cursor-not-allowed border border-panel-border"
                }`}
              >
                <span className="material-symbols-outlined text-body-md">play_arrow</span>
                Approve &amp; Release to Dev Swarm
              </button>
            </div>
          </section>
        </div>
      </div>
    </Modal>
  );
}
