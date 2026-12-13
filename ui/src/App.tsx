import { useEffect, useState } from "react";
import TopBar from "./components/TopBar";
import Sidebar from "./components/Sidebar";
import StudioCanvas, { type Selection } from "./components/StudioCanvas";
import RightDrawer from "./components/RightDrawer";
import PromptBar from "./components/PromptBar";
import LaunchpadView from "./components/LaunchpadView";
import ActivityPanel from "./components/ActivityPanel";
import ProviderVaultModal from "./components/ProviderVaultModal";
import NodeInspectorModal from "./components/NodeInspectorModal";
import SessionsTelemetryModal from "./components/SessionsTelemetryModal";
import MonitorSettingsModal from "./components/MonitorSettingsModal";
import {
  connectWS,
  getAppStatus,
  getSessionStatus,
  toggleSession,
  getBoard,
  getTelemetry,
  runPipeline,
  applyFiles,
  controlPrompt,
} from "./bridge";
import { MOCK_SESSION } from "./data";
import type {
  AppStatus,
  SessionStatus,
  Telemetry,
  NodeLiveState,
  BoardTaskLive,
  KatanaNodeData,
  ProposedFile,
  SessionDetail,
  ToolCallLive,
  FileDiffLive,
} from "./types";

function formatK(n: number): string {
  return n >= 1000 ? `${(n / 1000).toFixed(1)}k tok` : `${n} tok`;
}

export default function App() {
  const [view, setView] = useState<"launchpad" | "studio">("studio");
  const [session, setSession] = useState<SessionStatus>(MOCK_SESSION);
  const [app, setApp] = useState<AppStatus | null>(null);
  const [telemetry, setTelemetry] = useState<Telemetry | null>(null);
  const [nodeStatus, setNodeStatus] = useState<Record<string, NodeLiveState>>({});
  const [wirePulses, setWirePulses] = useState<Record<string, number>>({});
  const [pausedBreakpoint, setPausedBreakpoint] = useState<{ node_id: string; blueprint: unknown } | null>(null);
  const [boardTasks, setBoardTasks] = useState<BoardTaskLive[]>([]);
  const [proposedFiles, setProposedFiles] = useState<ProposedFile[]>([]);
  const [boardSessionId, setBoardSessionId] = useState("katana-main");
  const [modal, setModal] = useState<null | "vault" | "sessions" | "inspector" | "monitor">(null);
  const [inspectorNode, setInspectorNode] = useState<{ id: string; data: KatanaNodeData } | null>(null);
  const [selection, setSelection] = useState<Selection | null>(null);
  const [drawerOpen, setDrawerOpen] = useState(true);
  const [failoverMsg, setFailoverMsg] = useState<string | null>(null);
  const [mcpMsg, setMcpMsg] = useState<string | null>(null);
  const [syncMsg, setSyncMsg] = useState<string | null>(null);
  const [liveGraph, setLiveGraph] = useState<{ nodes: unknown[]; edges: unknown[] } | null>(null);
  const [externalActive, setExternalActive] = useState<{
    source: string;
    model: string;
    prompt: string;
  } | null>(null);

  // Step 12: live Active Locks panel refresh trigger (locksUpdated events).
  const [locksTick, setLocksTick] = useState(0);

  // Step 13: live activity — reasoning stream, native tool calls, file diffs.
  const [thoughts, setThoughts] = useState<Record<string, string>>({});
  const [toolCalls, setToolCalls] = useState<ToolCallLive[]>([]);
  const [fileDiffs, setFileDiffs] = useState<FileDiffLive[]>([]);
  const [activityOpen, setActivityOpen] = useState(false);

  const showSync = (message: string) => {
    setSyncMsg(message);
    window.setTimeout(() => setSyncMsg(null), 5000);
  };

  // ---- WebSocket live events ----
  useEffect(() => {
    const disconnect = connectWS((e) => {
      switch (e.type) {
        case "nodeStatus":
          setNodeStatus((s) => ({ ...s, [e.node_id]: { ...s[e.node_id], status: e.status, detail: e.detail } }));
          break;
        case "tokenDelta":
          setNodeStatus((s) => ({
            ...s,
            [e.node_id]: {
              ...s[e.node_id],
              status: `Streaming ${e.tok_s.toFixed(0)} tok/s`,
              tok_s: e.tok_s,
              total_tokens: e.total_tokens,
            },
          }));
          break;
        case "contentDelta":
          // Per-token visible text; keep the tail bounded so the node card
          // stays readable while a long reply streams.
          setNodeStatus((s) => ({
            ...s,
            [e.node_id]: {
              ...s[e.node_id],
              status: s[e.node_id]?.status || "Streaming",
              delta: ((s[e.node_id]?.delta || "") + e.delta).slice(-400),
            },
          }));
          break;
        case "thought":
          setThoughts((t) => ({ ...t, [e.node_id]: (t[e.node_id] || "") + e.delta }));
          break;
        case "toolCall":
          setToolCalls((list) => [
            ...list,
            { call_id: e.call_id, node_id: e.node_id, name: e.name, arguments: e.arguments, ok: null },
          ]);
          break;
        case "toolResult":
          setToolCalls((list) =>
            list.map((c) => (c.call_id === e.call_id ? { ...c, ok: e.ok, summary: e.summary } : c))
          );
          break;
        case "fileDiff":
          setFileDiffs((list) => [
            ...list.filter((d) => d.path !== e.path),
            {
              node_id: e.node_id,
              path: e.path,
              is_new_file: e.is_new_file,
              before_content: e.before_content,
              after_content: e.after_content,
              unified_diff: e.unified_diff,
            },
          ]);
          break;
        case "pipelineStarted":
          setThoughts({});
          setToolCalls([]);
          setFileDiffs([]);
          break;
        case "wirePulse":
          setWirePulses((w) => ({ ...w, [e.edge_id]: Date.now() }));
          break;
        case "failoverTriggered":
          setFailoverMsg(`${e.from} → ${e.to} · ${e.reason}`);
          setTimeout(() => setFailoverMsg(null), 6000);
          break;
        case "mcpTool":
          setMcpMsg(`${e.tool} — ${e.detail}`);
          setTimeout(() => setMcpMsg(null), 4000);
          break;
        case "breakpointPaused":
          setPausedBreakpoint({ node_id: e.node_id, blueprint: e.blueprint });
          break;
        case "boardUpdated":
          setBoardTasks(e.tasks);
          break;
        case "telemetryUpdated":
          setTelemetry({
            local_split: e.local_split,
            saved_tokens: e.saved_tokens,
            cost_usd: e.cost_usd,
            mcp_calls: e.mcp_calls,
          });
          setSession((s) => ({
            ...s,
            local_split: e.local_split,
            saved_tokens: formatK(e.saved_tokens),
            session_cost: `$${e.cost_usd.toFixed(2)}`,
          }));
          break;
        case "pipelineFinished":
          setPausedBreakpoint(null);
          getSessionStatus().then(setSession);
          break;
        case "crewGraphUpdated":
          setLiveGraph(e.graph);
          showSync(e.summary || `Synced from CLI: ${e.crew} graph updated`);
          break;
        case "providersUpdated":
          showSync(e.summary || "Synced from CLI: providers updated");
          break;
        case "configUpdated":
          showSync(e.summary || `Synced from CLI: ${e.key} updated`);
          break;
        case "sessionStateChanged":
          showSync(e.summary || `Synced from CLI: active crew is ${e.crew}`);
          getSessionStatus().then(setSession);
          break;
        case "externalRequestStarted":
          setExternalActive({ source: e.source, model: e.model, prompt: e.prompt });
          break;
        case "externalRequestFinished":
          setExternalActive(null);
          break;
        case "locksUpdated":
          setLocksTick((t) => t + 1);
          break;
      }
    });
    return disconnect;
  }, []);

  // ---- Initial loads ----
  useEffect(() => {
    getSessionStatus().then(setSession);
    getAppStatus().then(setApp);
    getBoard().then((b) => {
      setBoardTasks(b.tasks);
      setProposedFiles(b.proposed_files || []);
      setBoardSessionId(b.session_id || "katana-main");
    });
    getTelemetry().then((t) =>
      setTelemetry({
        local_split: t.local_split,
        saved_tokens: t.saved_tokens,
        cost_usd: t.cost_usd,
        mcp_calls: t.mcp_calls,
      })
    );
  }, []);

  const handleToggleSession = async () => setSession(await toggleSession());
  const handleBegin = (_crew: string) => setView("studio");

  const openInspector = (id: string, data: KatanaNodeData) => {
    setInspectorNode({ id, data });
    setModal("inspector");
  };

  const handleRunPrompt = async (task: string): Promise<string | null> => {
    const control = await controlPrompt(task);
    if (control.handled) {
      showSync(`Synced from CLI: ${control.message}`);
      return control.message;
    }
    await runPipeline(task);
    return null;
  };

  const refreshBoard = async () => {
    const b = await getBoard();
    setBoardTasks(b.tasks);
    setProposedFiles(b.proposed_files || []);
    setBoardSessionId(b.session_id || "katana-main");
  };

  const handleApplyFiles = async () => {
    await applyFiles(boardSessionId);
    await refreshBoard();
  };

  return (
    <div className="h-full flex flex-col bg-obsidian-bg text-on-surface select-none">
      <TopBar
        session={session}
        telemetry={telemetry}
        view={view}
        onSetView={setView}
        onToggleSession={handleToggleSession}
        onOpenVault={() => setModal("vault")}
        onOpenSessions={() => setModal("sessions")}
        onOpenMonitor={() => setModal("monitor")}
      />

      {failoverMsg && (
        <div className="absolute top-14 left-1/2 -translate-x-1/2 z-40 px-gutter-md py-gutter-xs rounded-sm bg-amber-container border border-reviewer-amber font-mono text-mono-xs text-on-amber-container node-shadow">
          <span className="material-symbols-outlined text-body-sm align-middle mr-1">swap_horiz</span>
          Failover: {failoverMsg}
        </div>
      )}
      {mcpMsg && (
        <div className="absolute top-24 left-1/2 -translate-x-1/2 z-40 px-gutter-md py-gutter-xs rounded-sm bg-violet-container border border-orchestrator-violet font-mono text-mono-xs text-on-violet-container node-shadow">
          <span className="material-symbols-outlined text-body-sm align-middle mr-1">build</span>
          MCP tool: {mcpMsg}
        </div>
      )}
      {syncMsg && (
        <div className="absolute top-36 left-1/2 -translate-x-1/2 z-40 px-gutter-md py-gutter-xs rounded-sm bg-emerald-container border border-swarm-emerald font-mono text-mono-xs text-on-emerald-container node-shadow">
          <span className="material-symbols-outlined text-body-sm align-middle mr-1">sync</span>
          {syncMsg}
        </div>
      )}
      {externalActive && (
        <div className="absolute bottom-6 left-6 z-40 max-w-md px-gutter-md py-gutter-xs rounded-sm bg-cyan-container border border-architect-cyan font-mono text-mono-xs text-on-cyan-container node-shadow">
          <div className="flex items-center gap-1">
            <span className="material-symbols-outlined text-body-sm">hub</span>
            <span>
              External {externalActive.source} request active · {externalActive.model}
            </span>
          </div>
          <div className="truncate text-on-surface-muted">{externalActive.prompt}</div>
        </div>
      )}

      {view === "launchpad" ? (
        <LaunchpadView onBegin={handleBegin} />
      ) : (
        <div className="flex-1 flex min-h-0">
          <Sidebar engine={app ? `${app.engine} · ${app.proxy}` : "strata-core v0.9.4"} onOpenVault={() => setModal("vault")} />
          <main className="flex-1 min-w-0 orch-dot-canvas relative flex flex-col justify-between p-gutter-md overflow-hidden">
            <div className="absolute inset-0 z-0">
              <StudioCanvas
                nodeStatus={nodeStatus}
                wirePulses={wirePulses}
                pausedBreakpoint={pausedBreakpoint}
                graph={liveGraph}
                onSelection={(sel) => {
                  setSelection(sel);
                  if (sel) setDrawerOpen(true);
                }}
                onNodeDoubleClick={openInspector}
                onBreakpointClick={openInspector}
              />
            </div>
            <div className="absolute top-2 right-2 z-30 flex justify-end pointer-events-none">
              <ActivityPanel
                thoughts={thoughts}
                toolCalls={toolCalls}
                fileDiffs={fileDiffs}
                open={activityOpen}
                onToggle={() => setActivityOpen((o) => !o)}
              />
            </div>
            <div className="flex-1 pointer-events-none" />
            <div className="relative z-30 pointer-events-auto">
              <PromptBar sessionLive={session.session_live} onRun={handleRunPrompt} />
            </div>
          </main>
          <RightDrawer
            selection={selection}
            boardTasks={boardTasks}
            proposedFiles={proposedFiles}
            onApplyFiles={handleApplyFiles}
            open={drawerOpen}
            onToggle={() => setDrawerOpen((o) => !o)}
            locksTick={locksTick}
          />
        </div>
      )}

      {modal === "vault" && <ProviderVaultModal onClose={() => setModal(null)} />}
      {modal === "monitor" && <MonitorSettingsModal onClose={() => setModal(null)} />}
      {modal === "sessions" && (
        <SessionsTelemetryModal
          onClose={() => setModal(null)}
          onResume={(_id, detail: SessionDetail | null) => {
            if (detail) {
              setBoardTasks(detail.board_tasks || []);
              setBoardSessionId(detail.id);
            }
            setModal(null);
            setView("studio");
          }}
        />
      )}
      {modal === "inspector" && inspectorNode && (
        <NodeInspectorModal
          node={inspectorNode.data}
          nodeId={inspectorNode.id}
          paused={!!pausedBreakpoint && pausedBreakpoint.node_id === inspectorNode.id}
          blueprint={pausedBreakpoint?.blueprint}
          onClose={() => setModal(null)}
        />
      )}
    </div>
  );
}
