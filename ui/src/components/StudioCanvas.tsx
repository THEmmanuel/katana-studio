import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  ReactFlow,
  ReactFlowProvider,
  Background,
  useReactFlow,
  type Connection,
  type Edge,
  type Node,
  type OnNodesChange,
  type OnEdgesChange,
  applyNodeChanges,
  applyEdgeChanges,
} from "@xyflow/react";
import "@xyflow/react/dist/style.css";
import KatanaNode from "./nodes/KatanaNode";
import type { KatanaNodeData, NodeKind, NodeLiveState } from "../types";
import { DEFAULT_EDGES, DEFAULT_NODES, WIRE_HEX } from "../data";
import { getInitialGraph } from "../bridge";

export interface Selection {
  type: "node" | "edge";
  id: string;
  label: string;
  meta: Record<string, unknown>;
}

interface Props {
  nodeStatus: Record<string, NodeLiveState>;
  wirePulses: Record<string, number>;
  pausedBreakpoint: { node_id: string; blueprint: unknown } | null;
  graph: { nodes: unknown[]; edges: unknown[] } | null;
  onSelection: (sel: Selection | null) => void;
  onNodeDoubleClick: (id: string, data: KatanaNodeData) => void;
  onBreakpointClick: (id: string, data: KatanaNodeData) => void;
}

const nodeTypes = { katana: KatanaNode };

interface RawGraph {
  nodes: { id: string; position: { x: number; y: number }; data: KatanaNodeData }[];
  edges: {
    id: string;
    source: string;
    target: string;
    sourceHandle?: string;
    targetHandle?: string;
    wire?: string;
    meta?: Record<string, unknown>;
  }[];
}

function mapGraph(g: RawGraph): { nodes: Node[]; edges: Edge[] } {
  const nodes: Node[] = g.nodes.map((n) => ({
    id: n.id,
    position: n.position,
    type: "katana",
    data: { ...(n.data as Record<string, unknown>) },
  }));
  const edges: Edge[] = g.edges.map((e) => ({
    id: e.id,
    source: e.source,
    target: e.target,
    sourceHandle: e.sourceHandle,
    targetHandle: e.targetHandle,
    type: "default",
    animated: true,
    style: { stroke: WIRE_HEX[e.wire ?? ""] ?? "#8B5CF6", strokeWidth: 1.6 },
    label: (e.meta as Record<string, unknown>)?.breakpoint ? "⏸ BP" : undefined,
    labelStyle: { fill: "#06B6D4", fontSize: 10, fontFamily: "JetBrains Mono" },
    labelBgStyle: { fill: "#11141C", stroke: "#06B6D4" },
    labelBgPadding: [4, 2] as [number, number],
    labelBgBorderRadius: 4,
    data: (e.meta as Record<string, unknown>) ?? {},
  }));
  return { nodes, edges };
}

function makeNodeData(kind: NodeKind, label: string): KatanaNodeData {
  const base: Record<string, KatanaNodeData> = {
    orchestrator: { kind: "orchestrator", title: "ORCHESTRATOR", accent: "violet", toolIcon: "hub", status: "Idle", models: ["Rule-Based Engine"] },
    architect: { kind: "architect", title: "ARCHITECT", accent: "cyan", provider: "OpenRouter", model: "~anthropic/claude-sonnet-latest", models: ["~anthropic/claude-sonnet-latest"], status: "Idle", statusState: "idle" },
    swarm: { kind: "swarm", title: "DEV SWARM", tag: "#new", accent: "emerald", provider: "Strata Local", model: "qwen4-35b-a3b-ud-iq4_xs", models: ["qwen4-35b-a3b-ud-iq4_xs"], status: "Idle", statusState: "idle" },
    reviewer: { kind: "reviewer", title: "REVIEWER", accent: "amber", provider: "OpenRouter", model: "~anthropic/claude-sonnet-latest", models: ["~anthropic/claude-sonnet-latest"], status: "Idle", statusState: "idle" },
    image: { kind: "image", title: "IMAGE STUDIO", accent: "magenta", provider: "Venice AI", model: "nano-banana-3", models: ["nano-banana-3"], status: "Idle", statusState: "idle" },
    exa: { kind: "exa", title: "EXA SEARCH", accent: "cyan", toolIcon: "travel_explore", status: "0 docs injected", provider: "MCP" },
    tool: { kind: "tool", title: label.toUpperCase(), accent: "slate", toolIcon: "build", status: "Idle" },
  };
  return base[kind] ?? base.tool;
}

function Canvas({ nodeStatus, wirePulses, pausedBreakpoint, graph, onSelection, onNodeDoubleClick, onBreakpointClick }: Props) {
  const [nodes, setNodes] = useState<Node[]>(() => mapGraph({ nodes: DEFAULT_NODES, edges: DEFAULT_EDGES }).nodes);
  const [edges, setEdges] = useState<Edge[]>(() => mapGraph({ nodes: DEFAULT_NODES, edges: DEFAULT_EDGES }).edges);
  const { screenToFlowPosition } = useReactFlow();
  const wrapper = useRef<HTMLDivElement>(null);
  const counter = useRef(0);

  // Load the live crew graph from SQLite (falls back to defaults already loaded).
  useEffect(() => {
    getInitialGraph().then((g) => {
      if (g && Array.isArray(g.nodes) && g.nodes.length > 0) {
        const mapped = mapGraph(g as RawGraph);
        setNodes(mapped.nodes);
        setEdges(mapped.edges);
      }
    });
  }, []);

  // Re-render immediately when the daemon broadcasts a CLI-originated graph mutation.
  useEffect(() => {
    if (graph && Array.isArray(graph.nodes) && graph.nodes.length > 0) {
      const mapped = mapGraph(graph as RawGraph);
      setNodes(mapped.nodes);
      setEdges(mapped.edges);
    }
  }, [graph]);

  // Apply live node status from WS.
  useEffect(() => {
    setNodes((ns) =>
      ns.map((n) => {
        const live = nodeStatus[n.id];
        if (!live) return n;
        const statusStr = live.tok_s ? `Streaming ${live.tok_s.toFixed(0)} tok/s` : live.status;
        const state = /stream|working|rerun/i.test(statusStr)
          ? "live"
          : /complet|done|approved/i.test(statusStr)
            ? "done"
            : /ready|blueprint|resum/i.test(statusStr)
              ? "ready"
              : "idle";
        return { ...n, data: { ...n.data, status: statusStr, statusState: state } };
      })
    );
  }, [nodeStatus]);

  // Mark paused breakpoint node.
  useEffect(() => {
    setNodes((ns) =>
      ns.map((n) => ({ ...n, data: { ...n.data, paused: pausedBreakpoint?.node_id === n.id } }))
    );
  }, [pausedBreakpoint]);

  // Briefly brighten pulsed wires.
  useEffect(() => {
    const recent = Object.entries(wirePulses)
      .filter(([, ts]) => Date.now() - ts < 1200)
      .map(([id]) => id);
    if (recent.length === 0) return;
    setEdges((es) =>
      es.map((e) => (recent.includes(e.id) ? { ...e, style: { ...e.style, strokeWidth: 3.2 } } : e))
    );
    const t = setTimeout(
      () => setEdges((es) => es.map((e) => (recent.includes(e.id) ? { ...e, style: { ...e.style, strokeWidth: 1.6 } } : e))),
      800
    );
    return () => clearTimeout(t);
  }, [wirePulses]);

  const onNodesChange: OnNodesChange = useCallback((changes) => setNodes((ns) => applyNodeChanges(changes, ns)), []);
  const onEdgesChange: OnEdgesChange = useCallback((changes) => setEdges((es) => applyEdgeChanges(changes, es)), []);
  const onConnect = useCallback(
    (c: Connection) =>
      setEdges((es) => [
        ...es,
        { ...c, id: `e-${c.source}-${c.target}-${counter.current++}`, type: "default", animated: true, style: { stroke: "#2D3039", strokeWidth: 1.6 } },
      ]),
    []
  );

  const onDragOver = useCallback((e: React.DragEvent) => {
    e.preventDefault();
    e.dataTransfer.dropEffect = "move";
  }, []);

  const onDrop = useCallback(
    (e: React.DragEvent) => {
      e.preventDefault();
      const raw = e.dataTransfer.getData("application/katana-node");
      if (!raw || !wrapper.current) return;
      const card = JSON.parse(raw) as { kind: NodeKind; label: string };
      const position = screenToFlowPosition({ x: e.clientX, y: e.clientY });
      const id = `drop-${card.kind}-${counter.current++}`;
      setNodes((ns) => [...ns, { id, position, type: "katana", data: makeNodeData(card.kind, card.label) as unknown as Record<string, unknown> }]);
    },
    [screenToFlowPosition]
  );

  const onNodeClick = useCallback(
    (_: React.MouseEvent, node: Node) => {
      const d = node.data as unknown as KatanaNodeData;
      onSelection({ type: "node", id: node.id, label: d.title, meta: { model: d.model, provider: d.provider, status: d.status, accent: d.accent } });
    },
    [onSelection]
  );

  const onEdgeClick = useCallback(
    (_: React.MouseEvent, edge: Edge) => {
      onSelection({ type: "edge", id: edge.id, label: `${edge.source} → ${edge.target}`, meta: (edge.data ?? {}) as Record<string, unknown> });
    },
    [onSelection]
  );

  const handleDoubleClick = useCallback(
    (_: React.MouseEvent, node: Node) => {
      const d = node.data as unknown as KatanaNodeData;
      if ((d as { paused?: boolean }).paused) onBreakpointClick(node.id, d);
      else onNodeDoubleClick(node.id, d);
    },
    [onNodeDoubleClick, onBreakpointClick]
  );

  const proOptions = useMemo(() => ({ hideAttribution: true }), []);

  return (
    <div ref={wrapper} className="absolute inset-0" onDrop={onDrop} onDragOver={onDragOver}>
      <ReactFlow
        nodes={nodes}
        edges={edges}
        nodeTypes={nodeTypes}
        onNodesChange={onNodesChange}
        onEdgesChange={onEdgesChange}
        onConnect={onConnect}
        onNodeClick={onNodeClick}
        onEdgeClick={onEdgeClick}
        onNodeDoubleClick={handleDoubleClick}
        onPaneClick={() => onSelection(null)}
        fitView
        fitViewOptions={{ padding: 0.12 }}
        minZoom={0.4}
        maxZoom={1.6}
        proOptions={proOptions}
      >
        <Background color="#161A23" gap={20} size={1.5} />
      </ReactFlow>
    </div>
  );
}

export default function StudioCanvas(props: Props) {
  return (
    <ReactFlowProvider>
      <Canvas {...props} />
    </ReactFlowProvider>
 );
}
