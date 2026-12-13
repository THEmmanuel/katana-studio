import { useState } from "react";

export default function PromptBar({ sessionLive, onRun }: { sessionLive: boolean; onRun: (task: string) => Promise<string | null> }) {
  const [value, setValue] = useState("");
  const [log, setLog] = useState<string[]>([]);

  const send = async () => {
    if (!value.trim()) return;
    const task = value.trim();
    setValue("");
    setLog((l) => [...l.slice(-3), `▶ ${task.slice(0, 72)}`]);
    const note = await onRun(task);
    setLog((l) => [...l.slice(-3), note ? `✓ ${note}` : "▶ running crew pipeline..."]);
  };

  return (
    <div className="relative z-30 w-full max-w-3xl mx-auto">
      {log.length > 0 && (
        <div className="mb-gutter-sm px-gutter-sm py-gutter-xs rounded-sm bg-matte-slate/90 border border-panel-border font-mono text-mono-xs text-on-surface-muted">
          {log.map((l, i) => (
            <div key={i}>{l}</div>
          ))}
          <div className="text-swarm-emerald">{sessionLive ? "session live — crew ack received" : "session paused"}</div>
        </div>
      )}
      <div className="rounded-lg bg-matte-slate/95 backdrop-blur-md border border-outline-strong node-shadow px-gutter-md py-gutter-sm flex items-center gap-gutter-sm">
        <span className="material-symbols-outlined text-body-md text-architect-cyan shrink-0">terminal</span>
        <input
          type="text"
          aria-label="Prompt your agent crew"
          placeholder="Message your crew or type /architect, /image, /search..."
          value={value}
          onChange={(e) => setValue(e.target.value)}
          onKeyDown={(e) => e.key === "Enter" && send()}
          className="flex-1 min-w-0 bg-transparent border-0 focus:ring-0 p-0 font-body text-body-md text-on-surface placeholder:text-on-surface-muted"
        />
        <div className="flex items-center gap-gutter-xs shrink-0">
          <span className="inline-flex items-center gap-1 px-gutter-sm py-1 rounded-sm bg-violet-container border border-orchestrator-violet font-mono text-mono-xs text-on-violet-container whitespace-nowrap">
            + rust-architect.md
          </span>
          <span className="inline-flex items-center gap-1 px-gutter-sm py-1 rounded-sm bg-surface-elevated border border-panel-border font-mono text-mono-xs text-on-surface-variant whitespace-nowrap">
            <span className="material-symbols-outlined text-body-sm">folder</span>
            ./orchestrator
          </span>
          <button
            type="button"
            aria-label="Send prompt to crew"
            onClick={send}
            className="inline-flex items-center justify-center w-8 h-8 rounded-sm bg-architect-cyan text-on-architect-cyan hover:opacity-90 transition-opacity duration-state-change shrink-0"
          >
            <span className="material-symbols-outlined text-body-md">arrow_upward</span>
          </button>
        </div>
      </div>
    </div>
  );
}
