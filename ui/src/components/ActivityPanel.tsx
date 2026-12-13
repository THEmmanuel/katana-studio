import { useEffect, useMemo, useRef, useState } from "react";
import type { FileDiffLive, ToolCallLive } from "../types";

interface ActivityPanelProps {
  thoughts: Record<string, string>;
  toolCalls: ToolCallLive[];
  fileDiffs: FileDiffLive[];
  open: boolean;
  onToggle: () => void;
}

type SideCell = { text: string; kind: "ctx" | "del" | "add" } | null;

/** Pair unified-diff lines into side-by-side rows (deletions left, additions
 *  right, context on both). Hunk headers span both columns. */
function sideBySide(unified: string): SideCell[][] {
  const rows: SideCell[][] = [];
  let left: SideCell[] = [];
  let right: SideCell[] = [];
  const flush = () => {
    const n = Math.max(left.length, right.length);
    for (let i = 0; i < n; i++) rows.push([left[i] ?? null, right[i] ?? null]);
    left = [];
    right = [];
  };
  for (const raw of unified.split("\n")) {
    const line = raw.endsWith("\r") ? raw.slice(0, -1) : raw;
    if (line.startsWith("@@")) {
      flush();
      rows.push([
        { text: line, kind: "ctx" },
        { text: line, kind: "ctx" },
      ]);
    } else if (line.startsWith("---") || line.startsWith("+++")) {
      continue;
    } else if (line.startsWith("-")) {
      left.push({ text: line.slice(1), kind: "del" });
    } else if (line.startsWith("+")) {
      right.push({ text: line.slice(1), kind: "add" });
    } else if (line.startsWith(" ")) {
      left.push({ text: line.slice(1), kind: "ctx" });
      right.push({ text: line.slice(1), kind: "ctx" });
    } else if (line.length > 0) {
      left.push({ text: line, kind: "ctx" });
      right.push({ text: line, kind: "ctx" });
    }
  }
  flush();
  return rows;
}

/** Side-by-side / unified diff viewer for one mutated file. */
function DiffViewer({ diff }: { diff: FileDiffLive }) {
  const [mode, setMode] = useState<"side" | "unified">("side");
  const rows = useMemo(() => sideBySide(diff.unified_diff), [diff.unified_diff]);
  const cellClass = (cell: SideCell) =>
    cell === null
      ? ""
      : cell.kind === "del"
        ? "bg-katana-crimson/15 text-on-surface"
        : cell.kind === "add"
          ? "bg-swarm-emerald/10 text-on-surface"
          : "text-on-surface-muted";
  const tab = (m: "side" | "unified") =>
    `font-mono text-mono-xs px-2 py-0.5 rounded-xs ${
      mode === m ? "bg-primary-container text-on-primary-container" : "text-on-surface-muted"
    }`;
  return (
    <div className="mt-1 rounded-sm border border-panel-border overflow-hidden">
      <div className="flex items-center gap-1 px-2 py-1 bg-surface-elevated border-b border-panel-border">
        <button className={tab("side")} onClick={() => setMode("side")}>
          side-by-side
        </button>
        <button className={tab("unified")} onClick={() => setMode("unified")}>
          unified
        </button>
        <span className="ml-auto font-mono text-mono-xs text-on-surface-muted">
          {diff.is_new_file
            ? "new file"
            : `${diff.before_content.split("\n").length} → ${diff.after_content.split("\n").length} lines`}
        </span>
      </div>
      {mode === "side" ? (
        <div className="max-h-64 overflow-auto font-mono text-mono-xs">
          {rows.map((row, i) => (
            <div key={i} className="flex">
              <div className={`w-1/2 px-2 whitespace-pre-wrap break-all border-r border-panel-border ${cellClass(row[0])}`}>
                {row[0]?.text ?? ""}
              </div>
              <div className={`w-1/2 px-2 whitespace-pre-wrap break-all ${cellClass(row[1])}`}>
                {row[1]?.text ?? ""}
              </div>
            </div>
          ))}
        </div>
      ) : (
        <pre className="max-h-64 overflow-auto px-2 py-1 font-mono text-mono-xs text-on-surface whitespace-pre-wrap break-all">
          {diff.unified_diff}
        </pre>
      )}
    </div>
  );
}

/** Floating activity panel: live reasoning stream, native tool calls, and
 *  Cline-style file diffs. Collapses to a pill button with live counts. */
export default function ActivityPanel({
  thoughts,
  toolCalls,
  fileDiffs,
  open,
  onToggle,
}: ActivityPanelProps) {
  const [showThinking, setShowThinking] = useState(true);
  const [showTools, setShowTools] = useState(true);
  const [showDiffs, setShowDiffs] = useState(true);
  const [expandedDiff, setExpandedDiff] = useState<string | null>(null);
  const thinkRef = useRef<HTMLDivElement>(null);

  const pending = toolCalls.filter((c) => c.ok === null).length;
  const failed = toolCalls.filter((c) => c.ok === false).length;

  // Auto-scroll the thinking log as new deltas stream in.
  useEffect(() => {
    const el = thinkRef.current;
    if (el) el.scrollTop = el.scrollHeight;
  }, [thoughts, showThinking]);

  if (!open) {
    return (
      <button
        onClick={onToggle}
        title="Open activity panel (thinking · tools · file diffs)"
        className="pointer-events-auto flex items-center gap-1 px-2 py-1 rounded-sm bg-matte-slate/95 border border-panel-border font-mono text-mono-xs text-on-surface-muted node-shadow"
      >
        <span className="material-symbols-outlined text-body-sm text-orchestrator-violet">bolt</span>
        activity
        {pending > 0 && <span className="text-architect-cyan">· {pending} pending</span>}
        {failed > 0 && <span className="text-error">· {failed} failed</span>}
        {fileDiffs.length > 0 && <span className="text-swarm-emerald">· {fileDiffs.length}Δ</span>}
      </button>
    );
  }

  const sectionBtn =
    "flex items-center gap-1 w-full text-left font-label-md text-on-surface-muted hover:text-on-surface";

  return (
    <div className="pointer-events-auto w-80 max-h-[70vh] flex flex-col rounded-sm bg-matte-slate/95 border border-panel-border node-shadow">
      <div className="flex items-center gap-1 px-2 py-1.5 border-b border-panel-border">
        <span className="material-symbols-outlined text-body-sm text-orchestrator-violet">bolt</span>
        <span className="font-label-md text-on-surface">Activity</span>
        <button
          className="ml-auto material-symbols-outlined text-body-sm text-on-surface-muted hover:text-on-surface"
          onClick={onToggle}
          title="Collapse activity panel"
        >
          expand_more
        </button>
      </div>
      <div className="flex-1 overflow-y-auto px-2 py-1.5 space-y-2">
        {/* ---- Thinking ---- */}
        <div>
          <button className={sectionBtn} onClick={() => setShowThinking((v) => !v)}>
            <span className="material-symbols-outlined text-body-sm">
              {showThinking ? "expand_more" : "chevron_right"}
            </span>
            thinking
            {Object.keys(thoughts).length > 0 ? ` (${Object.keys(thoughts).length})` : ""}
          </button>
          {showThinking && (
            <div
              ref={thinkRef}
              className="mt-1 max-h-40 overflow-y-auto rounded-sm bg-obsidian-bg border border-panel-border px-2 py-1 space-y-1"
            >
              {Object.keys(thoughts).length === 0 && (
                <div className="font-mono text-mono-xs text-on-surface-muted">no reasoning streamed yet</div>
              )}
              {Object.entries(thoughts).map(([node, text]) => (
                <div key={node}>
                  <div className="font-mono text-mono-xs text-architect-cyan">{node}</div>
                  <pre className="font-mono text-mono-xs text-on-surface-variant whitespace-pre-wrap break-words">
                    {text}
                  </pre>
                </div>
              ))}
            </div>
          )}
        </div>
        {/* ---- Tools ---- */}
        <div>
          <button className={sectionBtn} onClick={() => setShowTools((v) => !v)}>
            <span className="material-symbols-outlined text-body-sm">
              {showTools ? "expand_more" : "chevron_right"}
            </span>
            tools{toolCalls.length > 0 ? ` (${toolCalls.length})` : ""}
          </button>
          {showTools && (
            <div className="mt-1 space-y-1">
              {toolCalls.length === 0 && (
                <div className="font-mono text-mono-xs text-on-surface-muted">no tool calls yet</div>
              )}
              {[...toolCalls].reverse().map((c) => (
                <div
                  key={c.call_id}
                  title={JSON.stringify({ node: c.node_id, arguments: c.arguments }, null, 2)}
                  className="flex items-start gap-1 rounded-sm bg-obsidian-bg border border-panel-border px-2 py-1"
                >
                  <span
                    className={`material-symbols-outlined text-body-sm ${
                      c.ok === null
                        ? "text-architect-cyan animate-pulse"
                        : c.ok
                          ? "text-swarm-emerald"
                          : "text-error"
                    }`}
                  >
                    {c.ok === null ? "hourglass_top" : c.ok ? "check_circle" : "error"}
                  </span>
                  <div className="min-w-0">
                    <div className="font-mono text-mono-xs text-on-surface">
                      {c.name} <span className="text-on-surface-muted">· {c.node_id}</span>
                    </div>
                    {c.summary && (
                      <div className="font-mono text-mono-xs text-on-surface-muted truncate max-w-56">
                        {c.summary}
                      </div>
                    )}
                  </div>
                </div>
              ))}
            </div>
          )}
        </div>
        {/* ---- File diffs ---- */}
        <div>
          <button className={sectionBtn} onClick={() => setShowDiffs((v) => !v)}>
            <span className="material-symbols-outlined text-body-sm">
              {showDiffs ? "expand_more" : "chevron_right"}
            </span>
            file changes{fileDiffs.length > 0 ? ` (${fileDiffs.length})` : ""}
          </button>
          {showDiffs && (
            <div className="mt-1 space-y-1">
              {fileDiffs.length === 0 && (
                <div className="font-mono text-mono-xs text-on-surface-muted">no files written yet</div>
              )}
              {fileDiffs.map((d) => (
                <div key={d.path} className="rounded-sm bg-obsidian-bg border border-panel-border">
                  <button
                    className="flex items-center gap-1 w-full px-2 py-1 text-left"
                    onClick={() => setExpandedDiff((p) => (p === d.path ? null : d.path))}
                  >
                    <span className="material-symbols-outlined text-body-sm text-swarm-emerald">
                      {d.is_new_file ? "note_add" : "edit_note"}
                    </span>
                    <span className="font-mono text-mono-xs text-on-surface truncate">{d.path}</span>
                    <span className="ml-auto material-symbols-outlined text-body-sm text-on-surface-muted">
                      {expandedDiff === d.path ? "expand_less" : "expand_more"}
                    </span>
                  </button>
                  {expandedDiff === d.path && (
                    <div className="px-1 pb-1">
                      <DiffViewer diff={d} />
                    </div>
                  )}
                </div>
              ))}
            </div>
          )}
        </div>
      </div>
    </div>
  );
}