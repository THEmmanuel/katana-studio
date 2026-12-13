use serde::Serialize;
use serde_json::Value;
use tokio::sync::broadcast;

/// Live orchestration events broadcast over /api/ws (and mirrored to the UI).
/// `type` tag is camelCase; payload fields are snake_case (deterministic for the TS client).
#[derive(Clone, Debug, Serialize)]
#[serde(tag = "type")]
pub enum OrchEvent {
    #[serde(rename = "nodeStatus")]
    NodeStatus {
        node_id: String,
        status: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
        /// Resolved provider name (e.g. "strata", "openrouter") when the node is
        /// model-driven — explicit per-step attribution for IDE/monitor consumers.
        #[serde(skip_serializing_if = "Option::is_none")]
        provider: Option<String>,
        /// Resolved model slug (e.g. "qwen4-35b-a3b-ud-iq4_xs").
        #[serde(skip_serializing_if = "Option::is_none")]
        model: Option<String>,
    },
    #[serde(rename = "wirePulse")]
    WirePulse { edge_id: String, from: String, to: String },
    #[serde(rename = "tokenDelta")]
    TokenDelta {
        node_id: String,
        delta: String,
        tok_s: f64,
        total_tokens: i64,
    },
    #[serde(rename = "failoverTriggered")]
    FailoverTriggered { from: String, to: String, reason: String },
    #[serde(rename = "mcpTool")]
    McpTool {
        node_id: String,
        server: String,
        tool: String,
        ok: bool,
        detail: String,
    },
    #[serde(rename = "breakpointPaused")]
    BreakpointPaused { node_id: String, blueprint: Value },
    #[serde(rename = "boardUpdated")]
    BoardUpdated { session_id: String, tasks: Vec<Value> },
    #[serde(rename = "telemetryUpdated")]
    TelemetryUpdated {
        local_split: u32,
        saved_tokens: i64,
        cost_usd: f64,
        mcp_calls: i64,
    },
    #[serde(rename = "pipelineStarted")]
    PipelineStarted { crew: String, nodes: usize },
    #[serde(rename = "pipelineFinished")]
    PipelineFinished {
        crew: String,
        ok: bool,
        /// Step 13: honest completion note (files written, conflicts held,
        /// nothing changed…) so `ok=true` is never mistaken for "all done".
        #[serde(skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
    },
    /// The persisted crew graph changed (CLI control, REST edit, or import).
    #[serde(rename = "crewGraphUpdated")]
    CrewGraphUpdated {
        crew: String,
        graph: Value,
        #[serde(skip_serializing_if = "Option::is_none")]
        summary: Option<String>,
    },
    /// Providers or roster assignments changed.
    #[serde(rename = "providersUpdated")]
    ProvidersUpdated {
        #[serde(skip_serializing_if = "Option::is_none")]
        summary: Option<String>,
    },
    /// The skill library changed (import / add / update).
    #[serde(rename = "skillsUpdated")]
    SkillsUpdated {
        #[serde(skip_serializing_if = "Option::is_none")]
        summary: Option<String>,
    },
    /// `.katana/CONTEXT.md` (universal cross-session context) was refreshed.
    #[serde(rename = "contextUpdated")]
    ContextUpdated {
        #[serde(skip_serializing_if = "Option::is_none")]
        summary: Option<String>,
    },
    /// Resource lease table changed (acquire/release/conflict/merge).
    #[serde(rename = "locksUpdated")]
    LocksUpdated {
        #[serde(skip_serializing_if = "Option::is_none")]
        summary: Option<String>,
    },
    /// Step 12: SimHash semantic response cache hit (zero tokens spent).
    #[serde(rename = "cacheHit")]
    CacheHit {
        saved_tokens: i64,
        #[serde(skip_serializing_if = "Option::is_none")]
        model: Option<String>,
    },
    /// A settings key changed (workspace, approvals, max_rounds, ...).
    #[serde(rename = "configUpdated")]
    ConfigUpdated {
        key: String,
        value: Value,
        #[serde(skip_serializing_if = "Option::is_none")]
        summary: Option<String>,
    },
    /// The active session/crew binding changed.
    #[serde(rename = "sessionStateChanged")]
    SessionStateChanged {
        session_id: String,
        crew: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        summary: Option<String>,
    },
    /// An external IDE/CLI/API client began a `/v1/chat/completions` request.
    #[serde(rename = "externalRequestStarted")]
    ExternalRequestStarted {
        source: String,
        model: String,
        prompt: String,
    },
    /// The external request finished (success or failure).
    #[serde(rename = "externalRequestFinished")]
    ExternalRequestFinished {
        source: String,
        ok: bool,
        tokens: i64,
    },
    #[serde(rename = "log")]
    Log { level: String, message: String },
    /// A bulky tool output / search context was written losslessly to
    /// `.katana/offload/` and replaced in-prompt with a compact pointer stub.
    #[serde(rename = "contextOffloaded")]
    ContextOffloaded {
        tool: String,
        file: String,
        chars: i64,
        tokens_saved: i64,
    },
    /// A routed /v1 request completed end-to-end (used by the CLI monitor dashboard
    /// and the E2E test-suite to observe live routing decisions).
    #[serde(rename = "routeCompleted")]
    RouteCompleted {
        role: String,
        provider: String,
        model: String,
        tokens: i64,
        latency_ms: i64,
        cost_usd: f64,
        /// Task/ticket title this hop executed (blueprint, ticket title, review round…).
        #[serde(skip_serializing_if = "Option::is_none")]
        task: Option<String>,
    },
    /// Zero-buffering reasoning telemetry: one delta per upstream
    /// `reasoning_content` / `<think>` chunk. Rendered into the collapsible
    /// "Thinking…" section (never persisted to chat history).
    #[serde(rename = "thought")]
    Thought { node_id: String, delta: String },
    /// Per-token visible assistant text (distinct from the throttled
    /// `tokenDelta` gauge event; the UI appends these, never overwrites).
    #[serde(rename = "contentDelta")]
    ContentDelta { node_id: String, delta: String },
    /// A tool invocation started (native harness tool or forwarded MCP tool).
    #[serde(rename = "toolCall")]
    ToolCall {
        node_id: String,
        call_id: String,
        name: String,
        arguments: Value,
    },
    /// A tool invocation completed with its real outcome (never a hardcoded ok).
    #[serde(rename = "toolResult")]
    ToolResult {
        node_id: String,
        call_id: String,
        name: String,
        ok: bool,
        summary: String,
    },
    /// Complete before/after payload for a workspace file mutation, powering
    /// Cline-style side-by-side diff review without markdown scraping.
    #[serde(rename = "fileDiff")]
    FileDiff {
        node_id: String,
        path: String,
        is_new_file: bool,
        before_content: String,
        after_content: String,
        unified_diff: String,
    },
}

/// Thin wrapper over a tokio broadcast channel for orchestration events.
#[derive(Clone)]
pub struct EventBus {
    tx: broadcast::Sender<OrchEvent>,
}

impl EventBus {
    pub fn new(capacity: usize) -> Self {
        let (tx, _) = broadcast::channel(capacity);
        Self { tx }
    }

    pub fn emit(&self, event: OrchEvent) {
        // Ignore send errors (no subscribers).
        let _ = self.tx.send(event);
    }

    pub fn subscribe(&self) -> broadcast::Receiver<OrchEvent> {
        self.tx.subscribe()
    }
}
