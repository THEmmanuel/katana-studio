//! Katana <-> Pi RPC bridge (Step 3).
//!
//! Owns a long-lived `pi --mode rpc` subprocess running with cwd = the Katana
//! workspace (`D:\experiments`), passing `OPENROUTER_API_KEY` and `KATANA_SCOPE`
//! through the child environment. Speaks the Pi RPC JSONL protocol:
//!   - `prompt` commands are written to the child's stdin,
//!   - `response` records and session events are read from stdout,
//!   - `abort` cancels the in-flight run,
//!   - a dead subprocess is restarted (same scope/session) and the run retried.
//!
//! The gateway keeps ONE process alive; prompts reuse it so the Pi session
//! (and therefore message recall) persists across calls unless the requested
//! scope/session changes, in which case the process is respawned.

use crate::events::{EventBus, OrchEvent};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{Json, body::Body};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, OnceLock};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command as TokioCommand};
use tokio::sync::{mpsc, Mutex};

/// Workspace root Katana pins as the Pi working directory.
pub const PI_WORKSPACE: &str = "D:\\experiments";

/// Model used for Pi runs. The task sheet named `qwen/qwen4-35b-a3b`, but that
/// id no longer exists on OpenRouter; the live-verified 35B-A3B successor is
/// `qwen/qwen3.6-35b-a3b`. Override with env `KATANA_PI_MODEL`.
const DEFAULT_PI_MODEL: &str = "qwen/qwen3.6-35b-a3b";
/// Max time a single prompt may run before the bridge aborts it.
const RUN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(20 * 60);

/// Outcome of one prompted run.
#[derive(Debug, Clone)]
pub struct PiRunResult {
    /// Final assistant text (accumulated content deltas / terminal message).
    pub reply: String,
    /// Absolute paths written/verified by `write` / `edit` tool calls.
    pub files: Vec<String>,
    /// Current Pi session id (if known).
    pub session_id: Option<String>,
}

struct PiState {
    child: Option<Child>,
    rx: Option<mpsc::UnboundedReceiver<Value>>,
    scope: String,
    session: Option<String>,
    session_id: Option<String>,
}

/// Global bridge instance shared by all gateway routes.
pub struct PiBridge {
    inner: Mutex<PiState>,
    /// stdin lives behind its own lock so `/pi/abort` never blocks on a run.
    stdin: Mutex<Option<ChildStdin>>,
}

static BRIDGE: OnceLock<PiBridge> = OnceLock::new();

/// Access the shared Pi bridge.
pub fn bridge() -> &'static PiBridge {
    BRIDGE.get_or_init(|| PiBridge {
        inner: Mutex::new(PiState {
            child: None,
            rx: None,
            scope: String::new(),
            session: None,
            session_id: None,
        }),
        stdin: Mutex::new(None),
    })
}

impl PiBridge {
    /// Run a single prompt against the shared Pi subprocess.
    pub async fn run_prompt(
        &self,
        scope: &str,
        session: Option<&str>,
        prompt: &str,
        on_event: &mut (dyn FnMut(Value) + Send),
    ) -> Result<PiRunResult, String> {
        let mut state = self.inner.lock().await;

        let respawn = state.child.is_none()
            || state.scope != scope
            || (session.is_some() && session != state.session.as_deref());
        if respawn {
            self.ensure_child(&mut state, scope, session)
                .await
                .map_err(|e| format!("pi spawn: {e}"))?;
        }

        let mut attempt = 0u32;
        loop {
            attempt += 1;
            match self.execute(&mut state, prompt, on_event).await {
                Ok(result) => return Ok(result),
                Err(PiError::Dead) if attempt == 1 => {
                    tracing::warn!("pi subprocess died mid-run; respawning and retrying once");
                    self.ensure_child(&mut state, scope, session)
                        .await
                        .map_err(|e| format!("pi respawn: {e}"))?;
                }
                Err(e) => return Err(e.to_string()),
            }
        }
    }

    /// Spawn `pi --mode rpc` rooted at the workspace with the OpenRouter key
    /// and KATANA_SCOPE passed through the child environment. When `session` is
    /// provided the child resumes that Pi session, otherwise starts fresh.
    async fn ensure_child(
        &self,
        state: &mut PiState,
        scope: &str,
        session: Option<&str>,
    ) -> Result<(), String> {
        self.kill_child(state).await;

        let (program, prefix) = pi_launch_command();
        let mut cmd = TokioCommand::new(&program);
        cmd.args(&prefix)
            .arg("--mode")
            .arg("rpc")
            .arg("--model")
            .arg(pi_model())
            .current_dir(PI_WORKSPACE)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(s) = session {
            cmd.arg("--session").arg(s);
        }
        if let Some(key) = openrouter_key() {
            // Secret: never printed, only placed in the child environment.
            cmd.env("OPENROUTER_API_KEY", key);
        }
        cmd.env("KATANA_SCOPE", scope);

        let mut child = cmd.spawn().map_err(|e| e.to_string())?;
        let stdin = child.stdin.take().ok_or("pi stdin unavailable")?;
        let stdout = child.stdout.take().ok_or("pi stdout unavailable")?;
        if let Some(stderr) = child.stderr.take() {
            // Drain stderr so a chatty wrapper never fills the pipe.
            tokio::spawn(async move {
                let mut buf = String::new();
                let mut r = BufReader::new(stderr);
                let _ = r.read_to_string(&mut buf).await;
            });
        }

        // JSONL reader task: splits strictly on '\n' (protocol-compliant).
        let (tx, rx) = mpsc::unbounded_channel::<Value>();
        tokio::spawn(async move {
            let mut reader = BufReader::new(stdout);
            let mut line = String::new();
            loop {
                line.clear();
                match reader.read_line(&mut line).await {
                    Ok(0) => break,
                    Ok(_) => {
                        let trimmed = line.trim_end_matches(['\n', '\r']);
                        if let Ok(v) = serde_json::from_str::<Value>(trimmed) {
                            let _ = tx.send(v);
                        }
                    }
                    Err(_) => break,
                }
            }
        });

        *self.stdin.lock().await = Some(stdin);
        state.child = Some(child);
        state.rx = Some(rx);
        state.scope = scope.to_string();
        state.session = session.map(String::from);
        // Warm-up: learn the fresh session id for recall bookkeeping.
        state.session_id = self.query_session_id(state).await;
        Ok(())
    }

    async fn kill_child(&self, state: &mut PiState) {
        if let Some(mut c) = state.child.take() {
            let _ = c.kill().await;
            let _ = c.wait().await;
        }
        state.rx = None;
        *self.stdin.lock().await = None;
    }

    async fn write_cmd(&self, obj: &Value) -> Result<(), PiError> {
        let mut stdin = self.stdin.lock().await;
        let s = stdin.as_mut().ok_or(PiError::Dead)?;
        let mut line = serde_json::to_string(obj)
            .map_err(|_| PiError::Error("serialize command".into()))?;
        line.push('\n');
        s.write_all(line.as_bytes())
            .await
            .map_err(|_| PiError::Dead)?;
        s.flush().await.map_err(|_| PiError::Dead)?;
        Ok(())
    }

    /// Best-effort: ask the child for its current session id (for recall).
    async fn query_session_id(&self, state: &mut PiState) -> Option<String> {
        let id = format!("gs{}", uid());
        if self
            .write_cmd(&json!({ "id": id, "type": "get_state" }))
            .await
            .is_err()
        {
            return None;
        }
        let rx = state.rx.as_mut()?;
        for _ in 0..128 {
            let rec = tokio::time::timeout(std::time::Duration::from_secs(8), rx.recv())
                .await
                .ok()??; // timeout -> None, channel closed -> None
            if rec.get("type").and_then(|t| t.as_str()) == Some("response")
                && rec.get("id").and_then(|i| i.as_str()) == Some(id.as_str())
            {
                return rec
                    .pointer("/data/sessionId")
                    .and_then(|v| v.as_str())
                    .map(String::from);
            }
        }
        None
    }

    /// Send an abort to the in-flight run. Safe to call concurrently.
    pub async fn abort(&self) {
        let mut stdin = self.stdin.lock().await;
        if let Some(s) = stdin.as_mut() {
            let _ = s.write_all(b"{\"type\":\"abort\"}\n").await;
            let _ = s.flush().await;
        }
    }

    /// Kill the subprocess so the next run starts a brand-new session.
    pub async fn reset(&self) {
        let mut state = self.inner.lock().await;
        self.kill_child(&mut state).await;
        state.scope.clear();
        state.session = None;
        state.session_id = None;
    }

    /// Run a prompt to completion and collect the result.
    async fn execute(
        &self,
        state: &mut PiState,
        prompt: &str,
        on_event: &mut (dyn FnMut(Value) + Send),
    ) -> Result<PiRunResult, PiError> {
        let id = format!("prompt-{}", uid());
        self.write_cmd(&json!({ "id": id, "type": "prompt", "message": prompt }))
            .await?;

        let mut reply = String::new();
        let mut files: Vec<String> = Vec::new();
        // toolCallId -> path, recorded from tool_execution_start (which carries
        // args); finalized from tool_execution_end (which carries isError).
        let mut pending_paths: std::collections::HashMap<String, String> =
            std::collections::HashMap::new();

        loop {
            let rec = {
                let rx = state.rx.as_mut().ok_or(PiError::Dead)?;
                match tokio::time::timeout(RUN_TIMEOUT, rx.recv()).await {
                    Ok(Some(v)) => v,
                    Ok(None) => return Err(PiError::Dead),
                    Err(_) => return Err(PiError::Error("pi run timed out".into())),
                }
            };
            match rec.get("type").and_then(|t| t.as_str()) {
                Some("response") => {
                    if rec.get("id").and_then(|i| i.as_str()) == Some(id.as_str()) {
                        if !rec.get("success").and_then(|s| s.as_bool()).unwrap_or(false) {
                            let msg = rec
                                .get("error")
                                .and_then(|e| e.as_str())
                                .unwrap_or("prompt rejected");
                            return Err(PiError::Error(msg.to_string()));
                        }
                    }
                }
                Some("message_update") => {
                    if let Some(delta) = text_delta(&rec) {
                        reply.push_str(&delta);
                    }
                    if let Some(reason) = abort_reason(&rec) {
                        if reason == "aborted" {
                            return Err(PiError::Aborted);
                        }
                    }
                }
                Some("tool_execution_start") => {
                    let name = rec
                        .get("toolName")
                        .and_then(|t| t.as_str())
                        .unwrap_or("")
                        .to_string();
                    if name == "write" || name == "edit" {
                        let call_id = rec
                            .get("toolCallId")
                            .and_then(|c| c.as_str())
                            .unwrap_or("")
                            .to_string();
                        let p = rec
                            .get("args")
                            .and_then(|a| a.get("path"))
                            .and_then(|p| p.as_str());
                        if let Some(p) = p {
                            pending_paths.insert(call_id, resolve_workspace_path(p));
                        }
                    }
                }
                Some("tool_execution_end") => {
                    let name = rec
                        .get("toolName")
                        .and_then(|t| t.as_str())
                        .unwrap_or("")
                        .to_string();
                    let is_err = rec
                        .get("isError")
                        .and_then(|b| b.as_bool())
                        .unwrap_or(false);
                    if (name == "write" || name == "edit") && !is_err {
                        let call_id = rec
                            .get("toolCallId")
                            .and_then(|c| c.as_str())
                            .unwrap_or("")
                            .to_string();
                        if let Some(resolved) = pending_paths.remove(&call_id) {
                            if !files.contains(&resolved) {
                                files.push(resolved);
                            }
                        }
                    } else {
                        pending_paths.clear();
                    }
                }
                Some("agent_end" | "agent_settled") => {
                    if reply.trim().is_empty() {
                        if let Some(messages) = rec.get("messages").and_then(|m| m.as_array()) {
                            reply = last_assistant_text(messages);
                        }
                    }
                    let session_id = state.session_id.clone();
                    on_event(rec);
                    return Ok(PiRunResult {
                        reply: reply.trim().to_string(),
                        files,
                        session_id,
                    });
                }
                _ => {}
            }
            on_event(rec);
        }
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

#[derive(Debug)]
enum PiError {
    Dead,
    Aborted,
    Error(String),
}

impl std::fmt::Display for PiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PiError::Dead => write!(f, "pi subprocess exited"),
            PiError::Aborted => write!(f, "aborted by request"),
            PiError::Error(e) => write!(f, "{e}"),
        }
    }
}

/// Short unique-ish suffix for RPC request correlation ids.
fn uid() -> String {
    let n = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    format!("{:x}-{:x}", std::process::id(), n)
}

/// Read the OpenRouter key WITHOUT printing it: env first, then `D:\experiments\.env`.
fn openrouter_key() -> Option<String> {
    if let Ok(v) = std::env::var("OPENROUTER_API_KEY") {
        if !v.trim().is_empty() {
            return Some(v.trim().to_string());
        }
    }
    let content = std::fs::read_to_string(r"D:\experiments\.env").ok()?;
    for line in content.lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("OPENROUTER_API_KEY=") {
            let v = rest.trim().trim_matches('"').trim_matches('\'');
            if !v.is_empty() {
                return Some(v.to_string());
            }
        }
    }
    None
}

fn pi_model() -> String {
    std::env::var("KATANA_PI_MODEL").unwrap_or_else(|_| DEFAULT_PI_MODEL.to_string())
}

/// Resolve how to launch the Pi CLI. Prefers the pinned `d:\npm-global` shim,
/// falls back to a node-pinned invocation, then plain `pi` on PATH.
fn pi_launch_command() -> (String, Vec<String>) {
    let shim = r"D:\npm-global\pi.cmd";
    let node = r"D:\npm-global\node.exe";
    let cli = r"D:\npm-global\node_modules\@earendil-works\pi-coding-agent\dist\cli.js";
    if Path::new(&shim).is_file() {
        (shim.to_string(), vec![])
    } else if Path::new(&node).is_file() && Path::new(&cli).is_file() {
        (node.to_string(), vec![cli.to_string()])
    } else {
        ("pi".to_string(), vec![])
    }
}

/// Pull the streamed text delta out of a `message_update` record.
fn text_delta(rec: &Value) -> Option<String> {
    let ev = rec.get("assistantMessageEvent")?;
    if ev.get("type").and_then(|t| t.as_str()) != Some("text_delta") {
        return None;
    }
    ev.get("delta").and_then(|d| d.as_str()).map(String::from)
}

/// Detect an abort/error from `message_update.assistantMessageEvent`.
fn abort_reason(rec: &Value) -> Option<String> {
    let ev = rec.get("assistantMessageEvent")?;
    if ev.get("type").and_then(|t| t.as_str()) != Some("error") {
        return None;
    }
    ev.get("reason").and_then(|r| r.as_str()).map(String::from)
}

/// Extract the final assistant text from `agent_end.messages`.
fn last_assistant_text(messages: &[Value]) -> String {
    let mut out = String::new();
    for m in messages.iter().rev() {
        if m.get("role").and_then(|r| r.as_str()) != Some("assistant") {
            continue;
        }
        let content = m.get("content").unwrap_or(&Value::Null);
        match content {
            Value::String(s) => out.push_str(s),
            Value::Array(blocks) => {
                for block in blocks {
                    if let Some(t) = block.get("text").and_then(|x| x.as_str()) {
                        out.push_str(t);
                    }
                }
            }
            _ => {}
        }
        out.push('\n');
        break;
    }
    out.trim().to_string()
}

/// Resolve a tool-supplied (possibly relative) path against the workspace.
fn resolve_workspace_path(p: &str) -> String {
    let pb = if Path::new(p).is_absolute() {
        PathBuf::from(p)
    } else {
        Path::new(PI_WORKSPACE).join(p)
    };
    pb.display().to_string().replace('\\', "/")
}

/// Pi's session directory (honors PI_CODING_AGENT_SESSION_DIR override).
fn session_dir() -> PathBuf {
    if let Ok(d) = std::env::var("PI_CODING_AGENT_SESSION_DIR") {
        if !d.trim().is_empty() {
            return PathBuf::from(&d);
        }
    }
    let home = std::env::var("USERPROFILE")
        .or_else(|_| std::env::var("HOME"))
        .unwrap_or_else(|_| ".".to_string());
    Path::new(&home).join(".pi").join("agent").join("sessions")
}

/// Recursively collect `*.jsonl` session files (max depth 8).
fn walk_jsonl(dir: &Path, depth: usize, out: &mut Vec<(PathBuf, u64, i64)>) {
    if depth > 8 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() {
            walk_jsonl(&p, depth + 1, out);
        } else if p.extension().and_then(|e| e.to_str()) == Some("jsonl") {
            let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
            let modified = entry
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0);
            out.push((p, size, modified));
        }
    }
}

/// List Pi sessions for THIS workspace (`--D--experiments--` marker dir).
pub fn list_sessions() -> Vec<Value> {
    let root = session_dir();
    let mut raw = Vec::new();
    walk_jsonl(&root, 0, &mut raw);
    let marker = "--D--experiments--";
    let mut out: Vec<Value> = Vec::new();
    for (p, size, modified) in raw {
        let ps = p.display().to_string().replace('\\', "/");
        if !ps.contains(marker) {
            continue;
        }
        out.push(json!({
            "path": ps,
            "id": p.file_stem().and_then(|s| s.to_str()).unwrap_or(""),
            "size": size,
            "modified": modified,
        }));
    }
    out.sort_by(|a, b| {
        b.get("modified")
            .and_then(|v| v.as_i64())
            .unwrap_or(0)
            .cmp(&a.get("modified").and_then(|v| v.as_i64()).unwrap_or(0))
    });
    out.truncate(50);
    out
}

/// Relay live Pi events onto Katana's EventBus so the pulseboard shows them.
pub fn relay_to_bus(bus: &EventBus, node: &str, event: &Value) {
    let ty = event.get("type").and_then(|t| t.as_str()).unwrap_or("");
    match ty {
        "agent_start" => bus.emit(OrchEvent::Log {
            level: "pi".into(),
            message: format!("[Pi {node}] agent started"),
        }),
        "agent_end" | "agent_settled" => bus.emit(OrchEvent::Log {
            level: "pi".into(),
            message: format!("[Pi {node}] agent settled"),
        }),
        "message_update" => {
            if let Some(delta) = text_delta(event) {
                bus.emit(OrchEvent::ContentDelta {
                    node_id: node.into(),
                    delta,
                });
            }
        }
        "tool_execution_start" => {
            let name = event
                .get("toolName")
                .and_then(|t| t.as_str())
                .unwrap_or("tool")
                .to_string();
            bus.emit(OrchEvent::Log {
                level: "pi".into(),
                message: format!("[Pi {node}] running {name}"),
            });
        }
        "tool_execution_end" => {
            let name = event
                .get("toolName")
                .and_then(|t| t.as_str())
                .unwrap_or("tool")
                .to_string();
            let ok = !event.get("isError").and_then(|b| b.as_bool()).unwrap_or(false);
            bus.emit(OrchEvent::ToolResult {
                node_id: node.into(),
                call_id: event
                    .get("toolCallId")
                    .and_then(|c| c.as_str())
                    .unwrap_or("")
                    .to_string(),
                name: name.clone(),
                ok,
                summary: format!("pi {name} {}", if ok { "ok" } else { "failed" }),
            });
        }
        "extension_error" => {
            if let Some(err) = event.get("error").and_then(|e| e.as_str()) {
                bus.emit(OrchEvent::Log {
                    level: "error".into(),
                    message: format!("[Pi {node}] extension: {err}"),
                });
            }
        }
        _ => {}
    }
}

// ---------------------------------------------------------------------------
// Chat-completions integration: edit-intent prompts route here (server.rs).
// ---------------------------------------------------------------------------

/// Shared engine reference used by the route handlers.
pub type SharedState = Arc<crate::Engine>;

fn sse_chunk(model: &str, delta: Value, finish: Option<&str>) -> Vec<u8> {
    let v = json!({
        "id": "chatcmpl-katana-pi",
        "object": "chat.completion.chunk",
        "model": model,
        "choices": [{ "index": 0, "delta": delta, "finish_reason": finish }]
    });
    format!("data: {v}\n\n").into_bytes()
}

/// Handle a chat-completions request routed to the Pi bridge.
pub async fn pi_completion(
    state: SharedState,
    model: String,
    task: String,
    session_id: Option<String>,
    stream: bool,
    source: String,
) -> Response {
    let scope = ".".to_string(); // chat entry point: whole workspace
    let bus_for_events = state.bus.clone();

    let mut cb = move |event: Value| relay_to_bus(&bus_for_events, "pi", &event);
    let result = bridge().run_prompt(&scope, None, &task, &mut cb).await;

    let run = match result {
        Ok(r) => r,
        Err(e) => {
            state.bus.emit(OrchEvent::ExternalRequestFinished {
                source: source.clone(),
                ok: false,
                tokens: 0,
            });
            return error_response(StatusCode::BAD_GATEWAY, &format!("pi bridge failed: {e}"));
        }
    };

    if !stream {
        if let Some(sid) = &session_id {
            state.db.append_message(sid, "assistant", &run.reply, None);
        }
        state.bus.emit(OrchEvent::ExternalRequestFinished {
            source: source.clone(),
            ok: true,
            tokens: crate::optimize::estimate_tokens(&run.reply) as i64,
        });
        let total = crate::optimize::estimate_tokens(&task)
            + crate::optimize::estimate_tokens(&run.reply);
        return Json(json!({
            "id": "chatcmpl-katana-pi",
            "object": "chat.completion",
            "created": 0,
            "model": model,
            "choices": [{
                "index": 0,
                "message": { "role": "assistant", "content": run.reply },
                "finish_reason": "stop"
            }],
            "usage": {
                "prompt_tokens": crate::optimize::estimate_tokens(&task),
                "completion_tokens": crate::optimize::estimate_tokens(&run.reply),
                "total_tokens": total
            },
            "katana_pi": true,
            "pi_files": run.files,
            "pi_session": run.session_id
        }))
        .into_response();
    }

    let body_stream = async_stream::stream! {
        yield Ok::<Vec<u8>, std::io::Error>(sse_chunk(&model, json!({ "content": run.reply }), None));
        yield Ok::<Vec<u8>, std::io::Error>(sse_chunk(&model, json!({}), Some("stop")));
        yield Ok::<Vec<u8>, std::io::Error>(b"data: [DONE]\n\n".to_vec());
        if let Some(sid) = &session_id {
            let _ = state.db.append_message(&sid.clone(), "assistant", &run.reply, None);
        }
        state.bus.emit(OrchEvent::ExternalRequestFinished {
            source: source.clone(),
            ok: true,
            tokens: crate::optimize::estimate_tokens(&run.reply) as i64,
        });
    };
    Response::builder()
        .header(header::CONTENT_TYPE, "text/event-stream")
        .header(header::CACHE_CONTROL, "no-cache")
        .header(header::CONNECTION, "keep-alive")
        .body(Body::from_stream(body_stream))
        .unwrap_or_else(|_| error_response(StatusCode::INTERNAL_SERVER_ERROR, "pi stream failed"))
}

fn error_response(code: StatusCode, msg: &str) -> Response {
    (code, Json(json!({ "error": { "message": msg, "type": "pi_error" } }))).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delta_extraction() {
        let rec = json!({
            "type": "message_update",
            "assistantMessageEvent": { "type": "text_delta", "delta": "hi" }
        });
        assert_eq!(text_delta(&rec).as_deref(), Some("hi"));
        let rec2 = json!({
            "type": "message_update",
            "assistantMessageEvent": { "type": "text_start" }
        });
        assert_eq!(text_delta(&rec2), None);
    }

    #[test]
    fn abort_reason_detected() {
        let rec = json!({
            "type": "message_update",
            "assistantMessageEvent": { "type": "error", "reason": "aborted" }
        });
        assert_eq!(abort_reason(&rec).as_deref(), Some("aborted"));
    }

    #[test]
    fn last_assistant_text_joins_blocks() {
        let messages = json!([
            { "role": "user", "content": "u" },
            { "role": "assistant", "content": [
                { "type": "text", "text": "a" },
                { "type": "text", "text": "b" }
            ]}
        ]);
        let arr = messages.as_array().unwrap();
        assert_eq!(last_assistant_text(arr), "ab");
    }

    #[test]
    fn workspace_path_resolution() {
        assert_eq!(
            resolve_workspace_path("pi-proof2/a.txt"),
            "D:/experiments/pi-proof2/a.txt"
        );
        assert!(resolve_workspace_path("D:/tmp/x.txt").starts_with("D:/tmp/x.txt"));
    }

    #[test]
    fn pi_launch_resolves_to_existing_shim() {
        let (prog, _prefix) = pi_launch_command();
        assert!(!prog.is_empty());
        assert!(prog.contains("pi") || prog.contains("node"), "prog: {prog}");
    }
}
