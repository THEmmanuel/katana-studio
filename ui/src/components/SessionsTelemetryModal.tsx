import { useEffect, useRef, useState } from "react";
import Modal from "./Modal";
import { getTelemetry, getSessions, getCrews, importCrew, activateSession, type SessionRow, type TelemetryData } from "../bridge";
import type { CrewRow, SessionDetail } from "../types";

function Kpi({ label, value, accent }: { label: string; value: string; accent: string }) {
  return (
    <div className="p-gutter-md rounded-DEFAULT bg-obsidian-bg border border-panel-border flex flex-col gap-gutter-xs">
      <span className="font-label text-label-sm text-on-surface-muted uppercase tracking-wider">{label}</span>
      <span className={`font-mono text-headline-md tabular-nums ${accent}`}>{value}</span>
    </div>
  );
}

export default function SessionsTelemetryModal({
  onClose,
  onResume,
}: {
  onClose: () => void;
  onResume: (id: string, detail: SessionDetail | null) => void;
}) {
  const [tel, setTel] = useState<TelemetryData | null>(null);
  const [sessions, setSessions] = useState<SessionRow[]>([]);
  const [crews, setCrews] = useState<CrewRow[]>([]);
  const fileRef = useRef<HTMLInputElement>(null);

  useEffect(() => {
    getTelemetry().then(setTel);
    getSessions().then(setSessions);
    getCrews().then(setCrews);
  }, []);

  const exportCrew = (crew: CrewRow) => {
    const blob = new Blob([crew.graph_json], { type: "application/json" });
    const url = URL.createObjectURL(blob);
    const a = document.createElement("a");
    a.href = url;
    a.download = `${crew.name.replace(/\s+/g, "-").toLowerCase()}.crew.json`;
    a.click();
    URL.revokeObjectURL(url);
  };

  const importCrewFile = async (file: File) => {
    try {
      const text = await file.text();
      const graph = JSON.parse(text);
      await importCrew({ name: file.name.replace(/\.json$/i, ""), ...graph });
      getCrews().then(setCrews);
    } catch {
      /* ignore bad file */
    }
  };

  const moneySaved = tel ? `$${((tel.saved_tokens / 1000) * 0.012).toFixed(2)}` : "$0.00";

  return (
    <Modal title="Sessions, Crews & Telemetry" icon="monitoring" onClose={onClose} wide>
      <div className="flex flex-col gap-gutter-lg">
        {/* KPI strip */}
        <div className="grid grid-cols-4 gap-gutter-md">
          <Kpi label="Total Tokens Saved" value={tel ? `${(tel.saved_tokens / 1000).toFixed(1)}k` : "0"} accent="text-swarm-emerald" />
          <Kpi label="Local vs Cloud" value={tel ? `${tel.local_split}% / ${100 - tel.local_split}%` : "82% / 18%"} accent="text-architect-cyan" />
          <Kpi label="Est. Money Saved" value={moneySaved} accent="text-on-surface-elevated" />
          <Kpi label="MCP Calls Routed" value={tel ? String(tel.mcp_calls) : "0"} accent="text-orchestrator-violet" />
        </div>

        {/* Recent sessions */}
        <section>
          <h3 className="font-label text-label-sm text-on-surface-muted uppercase tracking-wider mb-gutter-sm">
            Recent Sessions
          </h3>
          <ul className="flex flex-col gap-gutter-xs">
            {sessions.length === 0 && (
              <li className="font-body text-body-sm text-on-surface-muted">No sessions recorded yet.</li>
            )}
            {sessions.map((s) => (
              <li
                key={s.id}
                className="flex items-center justify-between px-gutter-md py-gutter-sm rounded-sm bg-obsidian-bg border border-panel-border"
              >
                <div className="flex items-center gap-gutter-sm min-w-0">
                  <span className="material-symbols-outlined text-body-md text-on-surface-muted">history</span>
                  <span className="font-mono text-mono-sm text-on-surface-elevated truncate">{s.title || s.id}</span>
                </div>
                <button
                  onClick={async () => {
                    const detail = await activateSession(s.id);
                    onResume(s.id, detail);
                  }}
                  className="px-gutter-md py-0.5 rounded-xs bg-surface-elevated border border-panel-border font-label text-label-sm text-architect-cyan hover:border-architect-cyan"
                >
                  Resume
                </button>
              </li>
            ))}
          </ul>
        </section>

        {/* Saved crews */}
        <section>
          <div className="flex items-center justify-between mb-gutter-sm">
            <h3 className="font-label text-label-sm text-on-surface-muted uppercase tracking-wider">Saved Crews</h3>
            <button
              onClick={() => fileRef.current?.click()}
              className="inline-flex items-center gap-1 px-gutter-sm py-0.5 rounded-xs bg-surface-elevated border border-panel-border font-label text-label-sm text-on-surface-variant hover:text-on-surface"
            >
              <span className="material-symbols-outlined text-body-sm">upload</span>
              Import .json
            </button>
            <input
              ref={fileRef}
              type="file"
              accept=".json"
              className="hidden"
              onChange={(e) => e.target.files?.[0] && importCrewFile(e.target.files[0])}
            />
          </div>
          <div className="grid grid-cols-2 gap-gutter-sm">
            {crews.map((c) => (
              <div key={c.id} className="p-gutter-md rounded-DEFAULT bg-obsidian-bg border border-panel-border">
                <div className="font-headline text-title-sm text-on-surface truncate">{c.name}</div>
                <div className="flex items-center justify-between mt-gutter-xs">
                  <span className="font-mono text-mono-xs text-on-surface-muted">
                    {(() => { try { const g = JSON.parse(c.graph_json); return `${g.nodes?.length ?? 0} nodes`; } catch { return "?"; } })()}
                  </span>
                  <button
                    onClick={() => exportCrew(c)}
                    className="inline-flex items-center gap-1 px-gutter-sm py-0.5 rounded-xs bg-surface-elevated border border-panel-border font-label text-label-sm text-on-surface-variant hover:text-on-surface"
                  >
                    <span className="material-symbols-outlined text-body-sm">download</span>
                    Export
                  </button>
                </div>
              </div>
            ))}
          </div>
        </section>
      </div>
    </Modal>
  );
}
