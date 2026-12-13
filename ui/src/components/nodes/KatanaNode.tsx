import { Handle, Position, type NodeProps } from "@xyflow/react";
import type { KatanaNodeData } from "../../types";
import { ACCENTS } from "../../data";

function StatusBadge({ data }: { data: KatanaNodeData }) {
  if (!data.status) return null;
  const a = ACCENTS[data.accent];
  const cls =
    data.statusState === "done"
      ? "bg-blue-container text-on-blue-container border-info-blue"
      : `${a.container} ${a.onContainer} ${a.border}`;
  const icon =
    data.statusState === "live" ? (
      <span className={`w-1.5 h-1.5 rounded-full ${a.dot} animate-pulse-dot`} />
    ) : data.statusState === "done" ? (
      <span className="material-symbols-outlined text-body-sm">check_circle</span>
    ) : null;
  return (
    <span className={`inline-flex items-center gap-1 px-1.5 py-0.5 rounded-xs border font-mono text-mono-xs whitespace-nowrap ${cls}`}>
      {icon}
      {data.status}
    </span>
  );
}

function ModelSelect({ data, onChange }: { data: KatanaNodeData; onChange: (m: string) => void }) {
  if (!data.models || data.models.length === 0) return null;
  return (
    <select
      value={data.model ?? data.models[0]}
      onChange={(e) => onChange(e.target.value)}
      onClick={(e) => e.stopPropagation()}
      className="katana-select w-full text-left px-gutter-sm py-1 rounded-sm bg-obsidian-bg border border-panel-border font-mono text-mono-xs text-on-surface-elevated hover:text-on-surface focus:outline-none focus:border-outline-strong"
    >
      {data.models.map((m) => (
        <option key={m} value={m}>
          {m}
        </option>
      ))}
    </select>
  );
}

export default function KatanaNode({ id, data, selected }: NodeProps) {
  const d = data as unknown as KatanaNodeData;
  const a = ACCENTS[d.accent];
  const paused = Boolean((d as { paused?: boolean }).paused);
  const isPrimary = d.kind === "orchestrator" || d.kind === "architect" || d.kind === "reviewer" || d.kind === "image";
  const cardCls = `relative rounded-md bg-matte-slate flex flex-col gap-gutter-sm ${
    isPrimary ? "p-gutter-md" : "p-gutter-sm"
  } ${selected ? "border-2" : "border"} ${a.border} ${a.glow} katana-card`;

  return (
    <div className={cardCls} style={{ width: d.kind === "orchestrator" || d.kind === "architect" ? 210 : 190 }}>
      {paused && (
        <span className="absolute -top-2 left-1/2 -translate-x-1/2 z-10 inline-flex items-center gap-1 px-gutter-sm py-0.5 rounded-full bg-amber-container border border-reviewer-amber font-mono text-mono-xs text-on-amber-container node-shadow animate-pulse-dot">
          <span className="material-symbols-outlined text-body-sm">pause</span>
          PAUSED · double-click to review
        </span>
      )}
      {/* input handles */}
      {(d.kind === "exa" || d.kind === "swarm" || d.kind === "image" || d.kind === "tool") && (
        <Handle
          id={`${id}-in`}
          type="target"
          position={Position.Left}
          className={`katana-handle katana-handle-${d.accent}`}
          style={{ top: "50%" }}
        />
      )}
      {d.kind === "architect" && (
        <>
          <Handle id="arch-in-top" type="target" position={Position.Top} className="katana-handle katana-handle-cyan" style={{ left: "50%" }} />
          <Handle id="arch-in-left" type="target" position={Position.Left} className="katana-handle katana-handle-cyan" style={{ top: "50%" }} />
        </>
      )}
      {d.kind === "reviewer" && (
        <>
          <Handle id="rev-in-top" type="target" position={Position.Left} className="katana-handle katana-handle-amber" style={{ top: "30%" }} />
          <Handle id="rev-in-mid" type="target" position={Position.Left} className="katana-handle katana-handle-amber" style={{ top: "50%" }} />
          <Handle id="rev-in-bot" type="target" position={Position.Left} className="katana-handle katana-handle-amber" style={{ top: "70%" }} />
        </>
      )}

      {/* header */}
      <header className="flex items-center justify-between gap-gutter-xs">
        <div className="flex items-center gap-1.5 min-w-0">
          {d.kind === "exa" || d.kind === "tool" ? (
            <span className={`material-symbols-outlined text-body-md ${a.text}`}>{d.toolIcon ?? "build"}</span>
          ) : (
            <span className={`w-2 h-2 rounded-full shrink-0 ${a.dot}`} />
          )}
          <h3 className={`font-label ${d.kind === "image" ? "text-label-sm" : "text-label-md"} text-on-surface uppercase truncate`}>
            {d.title}
          </h3>
          {d.tag && <span className="font-mono text-mono-xs text-on-surface-muted whitespace-nowrap">{d.tag}</span>}
        </div>
        {d.kind === "orchestrator" && <span className={`material-symbols-outlined text-body-md ${a.text}`}>hub</span>}
        {d.provider && (
          <span className="font-mono text-mono-xs px-1.5 py-0.5 rounded-xs bg-surface-elevated border border-panel-border text-on-surface-variant whitespace-nowrap">
            {d.provider}
          </span>
        )}
        {d.kind === "exa" && <span className="font-mono text-mono-xs text-on-surface-muted">Tool</span>}
      </header>

      {/* body per kind */}
      {d.kind === "orchestrator" && (
        <>
          <div className="inline-flex items-center justify-between px-gutter-sm py-1 rounded-full bg-violet-container border border-orchestrator-violet">
            <span className="font-label text-label-sm text-on-violet-container">Rule-Based Engine</span>
            <span className="w-2 h-2 rounded-full bg-orchestrator-violet" />
          </div>
          <ModelSelect data={d} onChange={() => undefined} />
          <footer className="pt-gutter-xs border-t border-panel-border flex items-center gap-1.5">
            <span className="w-1.5 h-1.5 rounded-full bg-orchestrator-violet animate-pulse-dot shrink-0" />
            <span className="font-mono text-mono-xs text-on-violet-container truncate">{d.status}</span>
          </footer>
        </>
      )}

      {d.kind === "exa" && (
        <div className="flex items-center">
          <span className="inline-flex items-center px-gutter-sm py-0.5 rounded-sm bg-cyan-container text-on-cyan-container border border-architect-cyan font-mono text-mono-xs">
            {d.status}
          </span>
        </div>
      )}

      {d.kind === "architect" && (
        <>
          <ModelSelect data={d} onChange={() => undefined} />
          {d.spec && (
            <div className="rounded-sm bg-obsidian-bg border border-panel-border p-gutter-sm font-mono text-mono-xs text-on-surface-variant leading-relaxed">
              {d.spec.map((line) => (
                <div key={line} className="truncate">
                  {line}
                </div>
              ))}
            </div>
          )}
          <footer className="flex items-center justify-between">
            <StatusBadge data={d} />
          </footer>
        </>
      )}

      {d.kind === "swarm" && (
        <>
          {d.provider && <span className="font-mono text-mono-xs text-on-surface-variant">{d.provider}</span>}
          <ModelSelect data={d} onChange={() => undefined} />
          <footer className="pt-1 border-t border-panel-border flex items-center">
            <StatusBadge data={d} />
          </footer>
        </>
      )}

      {d.kind === "reviewer" && (
        <>
          <ModelSelect data={d} onChange={() => undefined} />
          <footer className="pt-gutter-xs border-t border-panel-border">
            <StatusBadge data={d} />
          </footer>
        </>
      )}

      {d.kind === "image" && (
        <>
          <ModelSelect data={d} onChange={() => undefined} />
          {d.spec && (
            <div className="flex items-center gap-gutter-sm rounded-sm bg-obsidian-bg border border-panel-border p-gutter-xs">
              <span className="w-8 h-8 rounded-xs bg-gradient-to-br from-studio-magenta via-orchestrator-violet to-architect-cyan shrink-0" />
              <div className="flex flex-col gap-0.5 min-w-0">
                <span className="font-label text-label-sm text-on-surface truncate">{d.spec[0]}</span>
                <span className="font-mono text-mono-xs text-on-surface-variant">Asset Preview</span>
              </div>
            </div>
          )}
          <footer className="pt-1 border-t border-panel-border flex items-center">
            <StatusBadge data={d} />
          </footer>
        </>
      )}

      {d.kind === "tool" && (
        <footer className="pt-1 border-t border-panel-border flex items-center">
          <span className="font-mono text-mono-xs text-on-surface-muted">drop to wire</span>
        </footer>
      )}

      {/* output handles */}
      {d.kind === "orchestrator" && (
        <>
          <Handle id="orch-out-top" type="source" position={Position.Right} className="katana-handle katana-handle-violet" style={{ top: "25%" }} />
          <Handle id="orch-out-mid" type="source" position={Position.Right} className="katana-handle katana-handle-violet" style={{ top: "50%" }} />
          <Handle id="orch-out-bot" type="source" position={Position.Right} className="katana-handle katana-handle-violet" style={{ top: "75%" }} />
        </>
      )}
      {d.kind === "exa" && (
        <Handle id="exa-out" type="source" position={Position.Right} className="katana-handle katana-handle-cyan" style={{ top: "50%" }} />
      )}
      {d.kind === "architect" && (
        <>
          <Handle id="arch-out-1" type="source" position={Position.Right} className="katana-handle katana-handle-cyan" style={{ top: "25%" }} />
          <Handle id="arch-out-2" type="source" position={Position.Right} className="katana-handle katana-handle-cyan" style={{ top: "50%" }} />
          <Handle id="arch-out-3" type="source" position={Position.Right} className="katana-handle katana-handle-cyan" style={{ top: "75%" }} />
        </>
      )}
      {(d.kind === "swarm" || d.kind === "tool") && (
        <Handle id={`${id}-out`} type="source" position={Position.Right} className={`katana-handle katana-handle-${d.accent}`} style={{ top: "50%" }} />
      )}
      {d.kind === "reviewer" && (
        <Handle id="rev-out" type="source" position={Position.Right} className="katana-handle katana-handle-amber" style={{ top: "50%" }} />
      )}
    </div>
  );
}
