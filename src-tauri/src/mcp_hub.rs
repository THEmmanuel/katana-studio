use crate::context_engine;
use crate::db::{Db, McpServerRow};
use crate::git_tracker;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::Path;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::Mutex;

#[derive(Clone, Debug)]
pub struct McpTool {
    pub server: String,
    pub name: String,
    pub description: String,
    pub input_schema: Value,
}

struct StdioConn {
    /// Kept alive so the child process isn't killed while the connection lives.
    /// Dropped (and process killed) when the hub drops the connection.
    #[allow(dead_code)]
    child: Child,
    stdin: ChildStdin,
    reader: BufReader<tokio::process::ChildStdout>,
    next_id: i64,
}

enum Conn {
    Stdio(StdioConn),
    Http { url: String },
}

pub struct McpHub {
    conns: Mutex<HashMap<String, Conn>>,
    http: reqwest::Client,
}

/// Names of Katana's built-in virtual MCP tools (server = "katana").
pub const VIRTUAL_TOOL_NAMES: &[&str] = &[
    "katana_read_slice",
    "katana_search_offload",
    "katana_git_status",
    "katana_update_plan",
    "katana_pin_decision",
    "katana_update_context",
    "desktop_launch_app",
    "desktop_type_text",
    "desktop_ui_tree",
    "desktop_click_and_key",
    "desktop_draw_strokes",
    "desktop_screenshot",
];

impl McpHub {
    /// Katana's native context tools, registered alongside external MCP servers
    /// so EVERY model (local Qwen or cloud Gemini/Claude) across every client
    /// (VS Code / Cline / CLI / Studio) gets low-token workspace access.
    pub fn virtual_tools() -> Vec<McpTool> {
        vec![
            McpTool {
                server: "katana".into(),
                name: "katana_read_slice".into(),
                description: "Read a targeted line range from a workspace file or .katana/offload/* without bloating context.".into(),
                input_schema: json!({
                    "type": "object",
                    "properties": {
                        "path": { "type": "string", "description": "workspace-relative path" },
                        "start_line": { "type": "integer" },
                        "end_line": { "type": "integer" }
                    },
                    "required": ["path", "start_line", "end_line"]
                }),
            },
            McpTool {
                server: "katana".into(),
                name: "katana_search_offload".into(),
                description: "Search across offloaded context files and .katana/REPO_MAP.md.".into(),
                input_schema: json!({
                    "type": "object",
                    "properties": { "query": { "type": "string" } },
                    "required": ["query"]
                }),
            },
            McpTool {
                server: "katana".into(),
                name: "katana_git_status".into(),
                description: "Current git diff stat + modified/tracked workspace files.".into(),
                input_schema: json!({ "type": "object", "properties": {} }),
            },
            McpTool {
                server: "katana".into(),
                name: "katana_update_plan".into(),
                description: "Update .katana/PLAN.md (markdown) and sync the UI Project Board.".into(),
                input_schema: json!({
                    "type": "object",
                    "properties": { "markdown": { "type": "string" } },
                    "required": ["markdown"]
                }),
            },
            McpTool {
                server: "katana".into(),
                name: "katana_pin_decision".into(),
                description: "Pin a durable architectural decision into .katana/CONTEXT.md (PINNED DECISIONS) so no future session re-debates it. One short line.".into(),
                input_schema: json!({
                    "type": "object",
                    "properties": { "decision": { "type": "string", "description": "The decision to pin (one line)." } },
                    "required": ["decision"]
                }),
            },
            McpTool {
                server: "katana".into(),
                name: "katana_update_context".into(),
                description: "Update the universal cross-session context (.katana/CONTEXT.md): active goal, session handoff next step, and/or open blockers. Keeps every session/model in sync without bloating chat history.".into(),
                input_schema: json!({
                    "type": "object",
                    "properties": {
                        "goal": { "type": "string", "description": "Optional current goal." },
                        "handoff_note": { "type": "string", "description": "Optional recommended next step for the next session." },
                        "blockers": { "type": "string", "description": "Optional open blockers." }
                    }
                }),
            },
            McpTool {
                server: "katana".into(),
                name: "desktop_launch_app".into(),
                description: "Launch a native Windows app (notepad.exe, mspaint.exe) or open a URL in the default browser; waits for the window handle and focuses it.".into(),
                input_schema: json!({
                    "type": "object",
                    "properties": {
                        "app_name": { "type": "string" },
                        "args": { "type": "string", "description": "Optional command-line arguments." }
                    },
                    "required": ["app_name"]
                }),
            },
            McpTool {
                server: "katana".into(),
                name: "desktop_type_text".into(),
                description: "Type or paste text into the focused window/control (clipboard-paste fallback for fast multi-paragraph writing).".into(),
                input_schema: json!({
                    "type": "object",
                    "properties": {
                        "text": { "type": "string" },
                        "clear_first": { "type": "boolean", "description": "Select-all (Ctrl+A) before typing." }
                    },
                    "required": ["text"]
                }),
            },
            McpTool {
                server: "katana".into(),
                name: "desktop_ui_tree".into(),
                description: "Query Windows UI Automation for a window's clickable buttons, inputs, and menus with exact bounding boxes.".into(),
                input_schema: json!({
                    "type": "object",
                    "properties": { "window_title": { "type": "string" } },
                    "required": ["window_title"]
                }),
            },
            McpTool {
                server: "katana".into(),
                name: "desktop_click_and_key".into(),
                description: "Execute a calibrated mouse click (or double click) and/or keyboard hotkey (Ctrl+S, Tab, Enter). Final-action buttons (Submit/Pay/Send/Delete) hit a breakpoint gate unless auto_approve_desktop is ON.".into(),
                input_schema: json!({
                    "type": "object",
                    "properties": {
                        "x": { "type": "integer" },
                        "y": { "type": "integer" },
                        "button": { "type": "string", "description": "left | right | middle" },
                        "double_click": { "type": "boolean" },
                        "hotkey": { "type": "string", "description": "e.g. ctrl+s, shift+tab, enter" },
                        "confirm": { "type": "boolean", "description": "Explicitly approve a gated final-action control." }
                    },
                    "required": ["x", "y"]
                }),
            },
            McpTool {
                server: "katana".into(),
                name: "desktop_draw_strokes".into(),
                description: "Draw polyline/Bezier strokes on a canvas bounding box with RGB palette selection (MS Paint sketching): mouse-down -> move -> mouse-up.".into(),
                input_schema: json!({
                    "type": "object",
                    "properties": {
                        "strokes_json": { "type": "string", "description": "{\"canvas\":[x,y,w,h],\"strokes\":[{\"points\":[[nx,ny],..],\"smooth\":true}],\"palette\":[[r,g,b]..],\"selected\":i}" }
                    },
                    "required": ["strokes_json"]
                }),
            },
            McpTool {
                server: "katana".into(),
                name: "desktop_screenshot".into(),
                description: "Capture the active window / a rect region / full screen to .katana/offload/screen_<ts>.png and hand the pointer to vision-capable models (raw bytes never enter text context).".into(),
                input_schema: json!({
                    "type": "object",
                    "properties": { "region": { "type": "string", "description": "screen | rect:x,y,w,h | (empty = active window)" } }
                }),
            },
        ]
    }

    /// Whether a tool name is one of Katana's built-in virtual tools.
    pub fn is_virtual(name: &str) -> bool {
        VIRTUAL_TOOL_NAMES.contains(&name)
    }

    /// Execute a built-in virtual tool against the workspace.
    pub async fn call_virtual(
        &self,
        ws: &Path,
        db: &Db,
        session_id: &str,
        name: &str,
        args: Value,
    ) -> Result<String, String> {
        match name {
            "katana_read_slice" => {
                let path = args.get("path").and_then(|p| p.as_str()).unwrap_or("");
                let start = args.get("start_line").and_then(|s| s.as_i64()).unwrap_or(1);
                let end = args.get("end_line").and_then(|s| s.as_i64()).unwrap_or(start + 40);
                context_engine::read_slice(ws, path, start, end).map(|t| {
                    format!("{t}\n(pointer index: .katana/CONTEXT.md §OFFLOADED POINTERS)")
                })
            }
            "katana_search_offload" => {
                let q = args.get("query").and_then(|s| s.as_str()).unwrap_or("");
                context_engine::search_offload(ws, q).map(|t| {
                    format!("{t}\n(pointer index: .katana/CONTEXT.md §OFFLOADED POINTERS)")
                })
            }
            "katana_git_status" => {
                let st = git_tracker::refresh_state(ws);
                Ok(format!(
                    "git: {}\nmodified:\n{}\ndiff_stat:\n{}\ntracked files: {}",
                    if st.is_git { "repo" } else { "not a repo (mtime+hash)" },
                    st.porcelain.lines().take(30).collect::<Vec<_>>().join("\n"),
                    st.diff_stat.lines().take(15).collect::<Vec<_>>().join("\n"),
                    st.files.len()
                ))
            }
            "katana_update_plan" => {
                let md = args.get("markdown").and_then(|s| s.as_str()).unwrap_or("");
                context_engine::update_plan(ws, md)?;
                // Sync the UI Project Board when the plan carries a ticket JSON array.
                if let Some(start) = md.find("```json") {
                    if let Some(rel) = md[start..].find("```") {
                        let block = md[start + 7..start + rel].trim();
                        if let Ok(v) = serde_json::from_str::<Value>(block) {
                            if let Some(arr) = v.as_array() {
                                let board: Vec<Value> = arr
                                    .iter()
                                    .map(|t| json!({
                                        "label": t.get("title").and_then(|x| x.as_str()).unwrap_or("task"),
                                        "assignee": t.get("worker_node_id").and_then(|x| x.as_str()).unwrap_or(""),
                                        "state": "queued",
                                        "node_id": t.get("worker_node_id").and_then(|x| x.as_str()).unwrap_or("")
                                    }))
                                    .collect();
                                db.replace_board(session_id, &board);
                            }
                        }
                    }
                }
                Ok(format!("PLAN.md updated ({} chars)", md.len()))
            }
            "katana_pin_decision" => {
                let decision = args.get("decision").and_then(|s| s.as_str()).unwrap_or("");
                context_engine::pin_decision(ws, decision)?;
                Ok(format!("decision pinned to .katana/CONTEXT.md: {decision}"))
            }
            "katana_update_context" => {
                let goal = args.get("goal").and_then(|s| s.as_str());
                let handoff = args.get("handoff_note").and_then(|s| s.as_str());
                let blockers = args.get("blockers").and_then(|s| s.as_str());
                context_engine::update_context(ws, goal, handoff, blockers)?;
                Ok("universal context (.katana/CONTEXT.md) updated".to_string())
            }
            // Step 10: native Windows Desktop & Browser Operator tools.
            name if name.starts_with("desktop_") => {
                crate::desktop_operator::call_virtual(name, &args, ws, db, session_id)
            }
            _ => Err(format!("unknown virtual tool: {name}")),
        }
    }

    pub fn new() -> Self {
        Self {
            conns: Mutex::new(HashMap::new()),
            http: reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(60))
                .build()
                .unwrap_or_else(|_| reqwest::Client::new()),
        }
    }

    /// Ensure a server is connected, spawning stdio processes lazily.
    async fn ensure(&self, row: &McpServerRow) -> bool {
        {
            let conns = self.conns.lock().await;
            if conns.contains_key(&row.name) {
                return true;
            }
        }
        match row.transport.as_str() {
            "stdio" => {
                let args: Vec<String> = serde_json::from_str(&row.args_json).unwrap_or_default();
                let mut cmd = Command::new(&row.command_or_url);
                cmd.args(&args)
                    .stdin(std::process::Stdio::piped())
                    .stdout(std::process::Stdio::piped())
                    .stderr(std::process::Stdio::null())
                    .kill_on_drop(true);
                match cmd.spawn() {
                    Ok(mut child) => {
                        if let (Some(stdin), Some(stdout)) =
                            (child.stdin.take(), child.stdout.take())
                        {
                            let mut conn = StdioConn {
                                child,
                                stdin,
                                reader: BufReader::new(stdout),
                                next_id: 1,
                            };
                            let _ = conn
                                .request(
                                    "initialize",
                                    json!({
                                        "protocolVersion": "2024-11-05",
                                        "capabilities": {},
                                        "clientInfo": { "name": "katana", "version": "0.1.0" }
                                    }),
                                )
                                .await;
                            conn.notify("notifications/initialized", json!({})).await;
                            let mut conns = self.conns.lock().await;
                            conns.insert(row.name.clone(), Conn::Stdio(conn));
                            return true;
                        }
                        false
                    }
                    Err(_) => false,
                }
            }
            "sse" => {
                let mut conns = self.conns.lock().await;
                conns.insert(
                    row.name.clone(),
                    Conn::Http {
                        url: row.command_or_url.clone(),
                    },
                );
                true
            }
            _ => false,
        }
    }

    async fn request_on(&self, row: &McpServerRow, method: &str, params: Value) -> Result<Value, String> {
        // HTTP transport: read url under a short lock, then POST without holding it.
        let is_http = {
            let conns = self.conns.lock().await;
            matches!(conns.get(&row.name), Some(Conn::Http { .. }))
        };
        if is_http {
            let url = {
                let conns = self.conns.lock().await;
                match conns.get(&row.name) {
                    Some(Conn::Http { url }) => url.clone(),
                    _ => String::new(),
                }
            };
            return self.http_post(&url, method, params).await;
        }
        // Stdio transport: perform the request under the lock.
        let mut conns = self.conns.lock().await;
        match conns.get_mut(&row.name) {
            Some(Conn::Stdio(c)) => c.request(method, params).await,
            _ => Err("not connected".into()),
        }
    }

    async fn http_post(&self, url: &str, method: &str, params: Value) -> Result<Value, String> {
        let body = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params });
        let resp = self
            .http
            .post(url)
            .json(&body)
            .send()
            .await
            .map_err(|e| e.to_string())?;
        resp.json::<Value>().await.map_err(|e| e.to_string())
    }

    /// Discover tools from a server (tools/list).
    pub async fn list_tools(&self, row: &McpServerRow) -> Vec<McpTool> {
        if !self.ensure(row).await {
            return Vec::new();
        }
        let Ok(v) = self.request_on(row, "tools/list", json!({})).await else {
            return Vec::new();
        };
        let mut out = Vec::new();
        if let Some(tools) = v.pointer("/result/tools").and_then(|t| t.as_array()) {
            for t in tools {
                out.push(McpTool {
                    server: row.name.clone(),
                    name: t.get("name").and_then(|n| n.as_str()).unwrap_or("").to_string(),
                    description: t
                        .get("description")
                        .and_then(|d| d.as_str())
                        .unwrap_or("")
                        .to_string(),
                    input_schema: t.get("inputSchema").cloned().unwrap_or(json!({})),
                });
            }
        }
        out
    }

    /// Execute a tool call on a server (tools/call).
    pub async fn call_tool(
        &self,
        row: &McpServerRow,
        tool_name: &str,
        arguments: Value,
    ) -> Result<Value, String> {
        if !self.ensure(row).await {
            return Err("server unavailable".into());
        }
        self.request_on(row, "tools/call", json!({ "name": tool_name, "arguments": arguments }))
            .await
    }

    /// List tools across all enabled servers, filtered by role relevance.
    /// Katana's built-in virtual context tools are always registered first.
    pub async fn tools_for_role(&self, db: &Db, role: &str) -> Vec<McpTool> {
        let mut out = Self::virtual_tools();
        for row in db.list_mcp() {
            if !row.enabled {
                continue;
            }
            let allowed: Vec<String> =
                serde_json::from_str(&row.allowed_roles_json).unwrap_or_default();
            if !allowed.is_empty() && !allowed.iter().any(|r| r == role) {
                continue;
            }
            out.extend(self.list_tools(&row).await);
        }
        out
    }

    /// Whether any enabled MCP server actually provides `tool_name`. Used by the
    /// dispatcher to distinguish Katana-internal tools from external IDE tools that
    /// must be forwarded back to the caller untouched.
    pub async fn serves_tool(&self, db: &Db, tool_name: &str) -> bool {
        if Self::is_virtual(tool_name) {
            return true;
        }
        for row in db.list_mcp() {
            if !row.enabled {
                continue;
            }
            if self
                .list_tools(&row)
                .await
                .iter()
                .any(|t| t.name == tool_name)
            {
                return true;
            }
        }
        false
    }

    /// Execute a batch of model tool_calls, returning tool result messages.
    /// Katana virtual tools (`katana_*`) are dispatched internally against the
    /// workspace; everything else goes to external MCP servers.
    pub async fn execute_tool_calls(
        &self,
        db: &Db,
        tool_calls: &[Value],
        ws: &Path,
        session_id: &str,
    ) -> Vec<Value> {
        let servers = db.list_mcp();
        let mut results = Vec::new();
        for tc in tool_calls {
            let name = tc
                .pointer("/function/name")
                .and_then(|n| n.as_str())
                .unwrap_or("");
            let args: Value = tc
                .pointer("/function/arguments")
                .and_then(|a| serde_json::from_str(a.as_str().unwrap_or("{}")).ok())
                .unwrap_or(json!({}));
            let call_id = tc.get("id").and_then(|i| i.as_str()).unwrap_or("");

            if Self::is_virtual(name) {
                let out = self
                    .call_virtual(ws, db, session_id, name, args)
                    .await;
                results.push(json!({
                    "role": "tool",
                    "tool_call_id": call_id,
                    "content": match out { Ok(t) => t, Err(e) => format!("tool error: {e}") }
                }));
                continue;
            }

            let mut executed = false;
            for row in &servers {
                if !row.enabled {
                    continue;
                }
                let tools = self.list_tools(row).await;
                if tools.iter().any(|t| t.name == name) {
                    match self.call_tool(row, name, args.clone()).await {
                        Ok(v) => {
                            let content = v
                                .pointer("/result/content")
                                .cloned()
                                .unwrap_or(Value::Null);
                            results.push(json!({
                                "role": "tool",
                                "tool_call_id": call_id,
                                "content": content.to_string()
                            }));
                        }
                        Err(e) => {
                            results.push(json!({
                                "role": "tool",
                                "tool_call_id": call_id,
                                "content": format!("tool error: {}", e)
                            }));
                        }
                    }
                    executed = true;
                    break;
                }
            }
            if !executed {
                results.push(json!({
                    "role": "tool",
                    "tool_call_id": call_id,
                    "content": format!("no MCP server provides tool '{}'", name)
                }));
            }
        }
        results
    }
}

impl StdioConn {
    async fn request(&mut self, method: &str, params: Value) -> Result<Value, String> {
        let id = self.next_id;
        self.next_id += 1;
        let req = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        let mut line = serde_json::to_string(&req).map_err(|e| e.to_string())?;
        line.push('\n');
        self.stdin.write_all(line.as_bytes()).await.map_err(|e| e.to_string())?;
        self.stdin.flush().await.map_err(|e| e.to_string())?;

        let mut buf = String::new();
        for _ in 0..64 {
            buf.clear();
            let n = self.reader.read_line(&mut buf).await.map_err(|e| e.to_string())?;
            if n == 0 {
                return Err("server closed stdout".into());
            }
            let trimmed = buf.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Ok(v) = serde_json::from_str::<Value>(trimmed) {
                if v.get("id").and_then(|i| i.as_i64()) == Some(id) {
                    if let Some(err) = v.get("error") {
                        return Err(err.to_string());
                    }
                    return Ok(v);
                }
            }
        }
        Err("no matching response".into())
    }

    async fn notify(&mut self, method: &str, params: Value) {
        let note = json!({ "jsonrpc": "2.0", "method": method, "params": params });
        if let Ok(mut line) = serde_json::to_string(&note) {
            line.push('\n');
            let _ = self.stdin.write_all(line.as_bytes()).await;
            let _ = self.stdin.flush().await;
        }
    }
}
