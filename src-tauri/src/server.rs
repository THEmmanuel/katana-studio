use crate::context_engine;
use crate::db::{ProviderRow, UsageRow};
use crate::events::OrchEvent;
use crate::git_tracker;
use crate::optimize;
use crate::pipeline;
use crate::providers::Providers;
use crate::tools;
use crate::{compute_session_status, control, Engine};
use axum::body::Body;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use futures::StreamExt;
use tower_http::cors::{AllowOrigin, Any, CorsLayer};
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Instant;

/// Default cap for MCP tool-call rounds when `max_tool_rounds` is unset.
const DEFAULT_TOOL_ROUNDS: usize = 8;

/// Step 13: setting-driven tool-loop budget so agents can see tasks through.
fn max_tool_rounds(db: &crate::db::Db) -> usize {
    db.get_setting("max_tool_rounds")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(DEFAULT_TOOL_ROUNDS)
        .clamp(1, 20)
}

/// CORS lockdown: only loopback + Tauri webview origins may drive this API.
/// The gateway serves the Studio UI / CLI monitor on localhost; a remote web
/// page must not be able to trigger pipeline runs, file writes, or the kill
/// switch. Any origin that is not an explicit loopback host or a known Tauri
/// webview origin gets no CORS headers (the browser blocks the response).
fn is_allowed_origin(origin: &HeaderValue, _parts: &axum::http::request::Parts) -> bool {
    let Ok(s) = origin.to_str() else {
        return false;
    };
    // Tauri v2 webview origins (custom protocol + Windows loopback).
    if s == "tauri://localhost" || s == "http://tauri.localhost" || s == "https://tauri.localhost"
    {
        return true;
    }
    let Some(rest) = s
        .strip_prefix("http://")
        .or_else(|| s.strip_prefix("https://"))
    else {
        return false;
    };
    // authority = [userinfo@]host[:port], possibly bracket-qualified IPv6.
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = if authority.starts_with('[') {
        authority.split(']').next().unwrap_or("").trim_start_matches('[')
    } else {
        authority
            .rsplit('@')
            .next()
            .unwrap_or("")
            .split(':')
            .next()
            .unwrap_or("")
    };
    matches!(host, "localhost" | "127.0.0.1" | "::1")
}

pub fn router(engine: Arc<Engine>) -> Router {
    Router::new()
        // OpenAI-compatible proxy
        .route("/v1/chat/completions", post(chat_completions))
        .route("/v1/models", get(list_models))
        .route("/v1/health", get(health))
        .route("/v1/session/status", get(session_status))
        .route("/v1/providers", get(list_providers))
        .route("/v1/crews", get(list_crews))
        // Live event stream
        .route("/api/ws", get(ws_handler))
        // Provider & MCP vault
        .route("/api/providers", get(api_providers_get).post(api_providers_post))
        .route("/api/providers/{id}", delete(api_provider_delete))
        .route("/api/discover/{name}", get(api_discover))
        .route("/api/roster", get(api_roster_get).post(api_roster_post))
        .route("/api/mcps", get(api_mcps_get).post(api_mcps_post))
        .route("/api/mcps/{id}", delete(api_mcp_delete))
        .route("/api/mcps/{id}/tools", get(api_mcp_tools))
        // Crews
        .route("/api/crews", get(api_crews_get).post(api_crews_post))
        .route("/api/crews/import", post(api_crew_import))
        // Natural-language studio control
        .route("/api/control", post(api_control))
        // Headless monitor configuration (editable from Studio)
        .route("/api/monitor", get(api_monitor_get).post(api_monitor_post))
        // Pipeline
        .route("/api/pipeline/run", post(api_pipeline_run))
        .route("/api/pipeline/resume/{node_id}", post(api_pipeline_resume))
        .route("/api/pipeline/rerun/{node_id}", post(api_pipeline_rerun))
        .route("/api/pipeline/status", get(api_pipeline_status))
        .route("/api/pipeline/config", post(api_pipeline_config))
        .route("/api/board", get(api_board_get))
        .route("/api/board/apply-files", post(api_board_apply_files))
        .route("/api/telemetry", get(api_telemetry))
        // Step 7: workspace state / checkpoint / skills
        .route("/api/workspace/state", get(api_workspace_state))
        .route("/api/workspace/checkpoint", post(api_workspace_checkpoint))
        .route("/api/skills", get(api_skills_get).post(api_skills_post))
        // Step 8: one-click skill import + recommended MCP templates
        .route("/api/skills/import", post(api_skills_import))
        .route("/api/mcp-templates", get(api_mcp_templates))
        // Step 9: universal cross-session context (.katana/CONTEXT.md)
        .route("/api/workspace/context", get(api_workspace_context_get).post(api_workspace_context_post))
        .route("/api/workspace/context/refresh", post(api_workspace_context_refresh))
        // Step 10: Desktop & Browser Operator kill-switch + config
        .route("/api/operator/abort", post(api_operator_abort))
        .route("/api/operator/config", post(api_operator_config))
        // Step 13: gateway kill switch (monitor KILL SERVER button / `x` key)
        .route("/api/server/shutdown", post(api_server_shutdown))
        // Step 11: resource leases (locks)
        .route("/api/locks", get(api_locks_list))
        .route("/api/locks/{id}", delete(api_lock_release))
        // Step 3: Pi RPC bridge (file-editing delegated to the Pi coding agent)
        .route("/pi/prompt", post(api_pi_prompt))
        .route("/pi/abort", post(api_pi_abort))
        .route("/pi/sessions", get(api_pi_sessions))
        // Step 12: one-command project setup
        .route("/api/project/init", post(api_project_init))
        .route("/api/sessions", get(api_sessions))
        .route("/api/sessions/{id}", get(api_session_detail))
        .route("/api/sessions/{id}/activate", post(api_session_activate))
        .layer(
            CorsLayer::new()
                .allow_origin(AllowOrigin::predicate(is_allowed_origin))
                .allow_methods(Any)
                .allow_headers(Any),
        )
        .with_state(engine)
}

async fn api_workspace_state(State(state): State<Arc<Engine>>) -> Response {
    let ws = context_engine::resolve_workspace(&state.db);
    let _ = context_engine::ensure_scratchpad(&ws);
    git_tracker::build_repo_map(&ws);
    git_tracker::refresh_and_write_state(&ws);
    Json(git_tracker::state_json(&ws)).into_response()
}

/// Step 13: the "kill server" switch behind the monitor's KILL SERVER button
/// (terminal `x` key, Studio -> Monitor Settings, or plain HTTP/curl). It
/// stops the gateway that serves this endpoint: the Tauri-managed server (if
/// this process owns one) and/or the headless CLI monitor's serve loop
/// (wired to `Engine::shutdown_notify`).
async fn api_server_shutdown(State(state): State<Arc<Engine>>) -> Response {
    // 1) Tauri/Studio-managed server: fire its graceful-shutdown oneshot.
    //    Never await the serve handle from inside the server (deadlock).
    let mut in_process = false;
    {
        let mut ctrl = state.server.lock().await;
        if let Some(tx) = ctrl.shutdown_tx.take() {
            let _ = tx.send(());
            in_process = true;
        }
        ctrl.handle = None;
        ctrl.running = false;
    }
    // 2) Headless CLI monitor serve loop (same process when started via
    //    `katana start` / `katana start local monitor`).
    let notify = state.shutdown_notify.clone();
    tokio::spawn(async move {
        // Let this HTTP response flush before the listener closes.
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        notify.notify_waiters();
    });
    state.bus.emit(OrchEvent::Log {
        level: "warn".into(),
        message: "server shutdown requested via /api/server/shutdown (monitor kill switch)".into(),
    });
    Json(json!({
        "ok": true,
        "in_process": in_process,
        "message": "shutdown signal sent — the Katana gateway is stopping"
    }))
    .into_response()
}

async fn api_workspace_checkpoint(State(state): State<Arc<Engine>>) -> Response {
    let ws = context_engine::resolve_workspace(&state.db);
    match git_tracker::checkpoint(&ws) {
        Ok(msg) => Json(json!({ "ok": true, "message": msg })).into_response(),
        Err(e) => error_response(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

/// One-click skill importer: local `.md` path, raw content, or GitHub/raw URL.
/// Validates frontmatter (name + triggers required; roles optional), saves into
/// `<workspace_dir>/.katana/skills/` and broadcasts `SkillsUpdated`.
async fn api_skills_import(State(state): State<Arc<Engine>>, Json(body): Json<Value>) -> Response {
    let source = body
        .get("source")
        .and_then(|s| s.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    let inline = body
        .get("content")
        .and_then(|c| c.as_str())
        .map(|s| s.to_string())
        .filter(|c| !c.trim().is_empty());
    let text = match inline {
        Some(c) => c,
        None => {
            if source.is_empty() {
                return error_response(StatusCode::BAD_REQUEST, "source or content required");
            }
            if source.starts_with("http://") || source.starts_with("https://") {
                match reqwest::Client::new().get(&source).send().await {
                    Ok(r) if r.status().is_success() => match r.text().await {
                        Ok(t) => t,
                        Err(e) => {
                            return error_response(StatusCode::BAD_GATEWAY, &format!("fetch failed: {e}"))
                        }
                    },
                    Ok(r) => {
                        return error_response(StatusCode::BAD_GATEWAY, &format!("HTTP {}", r.status()))
                    }
                    Err(e) => {
                        return error_response(StatusCode::BAD_GATEWAY, &format!("fetch failed: {e}"))
                    }
                }
            } else {
                match std::fs::read_to_string(&source) {
                    Ok(t) => t,
                    Err(e) => {
                        return error_response(StatusCode::BAD_REQUEST, &format!("cannot read file: {e}"))
                    }
                }
            }
        }
    };

    // Frontmatter validation: name + triggers required, roles optional.
    let trimmed = text.trim_start();
    if !trimmed.starts_with("---") {
        return error_response(StatusCode::BAD_REQUEST, "missing frontmatter (--- ... ---)");
    }
    let rest = &trimmed[3..];
    let end = match rest.find("---") {
        Some(i) => i,
        None => return error_response(StatusCode::BAD_REQUEST, "unterminated frontmatter"),
    };
    let front = &rest[..end];
    let mut name = String::new();
    let mut triggers = String::new();
    let mut roles = String::new();
    for line in front.lines() {
        let l = line.trim();
        if let Some(v) = l.strip_prefix("name:") {
            name = v.trim().to_string();
        } else if let Some(v) = l.strip_prefix("triggers:") {
            triggers = v.trim().to_string();
        } else if let Some(v) = l.strip_prefix("roles:") {
            roles = v.trim().to_string();
        }
    }
    if name.is_empty() || triggers.is_empty() {
        return error_response(StatusCode::BAD_REQUEST, "frontmatter requires name and triggers");
    }

    let safe_name: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect();
    let ws = context_engine::resolve_workspace(&state.db);
    let dir = ws.join(".katana").join("skills");
    if let Err(e) = std::fs::create_dir_all(&dir) {
        return error_response(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string());
    }
    let path = dir.join(format!("{safe_name}.md"));
    if let Err(e) = std::fs::write(&path, &text) {
        return error_response(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string());
    }
    let role_note = if roles.is_empty() {
        String::new()
    } else {
        format!(" (roles: {roles})")
    };
    state.bus.emit(OrchEvent::SkillsUpdated {
        summary: Some(format!("imported skill '{name}'{role_note} from {source}")),
    });
    Json(json!({ "ok": true, "path": path.to_string_lossy(), "name": name, "roles": roles }))
        .into_response()
}

async fn api_mcp_templates() -> Response {
    Json(json!({ "templates": crate::db::MCP_TEMPLATES })).into_response()
}

async fn api_workspace_context_get(State(state): State<Arc<Engine>>) -> Response {
    let ws = context_engine::resolve_workspace(&state.db);
    let _ = context_engine::refresh_context(&ws);
    Json(context_engine::context_json(&ws)).into_response()
}

async fn api_workspace_context_post(State(state): State<Arc<Engine>>, Json(body): Json<Value>) -> Response {
    let content = body.get("content").and_then(|c| c.as_str()).unwrap_or("");
    let ws = context_engine::resolve_workspace(&state.db);
    match context_engine::save_context_content(&ws, content) {
        Ok(_) => {
            state.bus.emit(OrchEvent::ContextUpdated {
                summary: Some("CONTEXT.md edited from Studio".into()),
            });
            Json(json!({ "ok": true })).into_response()
        }
        Err(e) => error_response(StatusCode::BAD_REQUEST, &e),
    }
}

async fn api_project_init(State(state): State<Arc<Engine>>, Json(body): Json<Value>) -> Response {
    let s = |k: &str| body.get(k).and_then(|v| v.as_str()).map(String::from);
    match context_engine::project_init(
        &state.db,
        s("workspace").as_deref(),
        s("name").as_deref(),
        s("openrouter_key").as_deref(),
    ) {
        Ok(v) => Json(v).into_response(),
        Err(e) => error_response(StatusCode::BAD_REQUEST, &e),
    }
}

async fn api_locks_list() -> Response {
    let locks = crate::context_engine::locks().json();
    Json(locks).into_response()
}

async fn api_lock_release(
    State(state): State<Arc<Engine>>,
    Path(id): Path<String>,
) -> Response {
    let released = crate::context_engine::locks().release(&id);
    state.bus.emit(OrchEvent::LocksUpdated {
        summary: Some(if released {
            format!("lease {id} force-released")
        } else {
            format!("lease {id} not found")
        }),
    });
    Json(json!({ "ok": true, "released": released })).into_response()
}

async fn api_operator_abort() -> Response {
    crate::desktop_operator::abort();
    Json(json!({ "ok": true, "aborted": true })).into_response()
}

async fn api_operator_config(State(state): State<Arc<Engine>>, Json(body): Json<Value>) -> Response {
    if let Some(v) = body.get("auto_approve_desktop").and_then(|b| b.as_bool()) {
        state
            .db
            .set_setting("auto_approve_desktop", if v { "true" } else { "false" });
    }
    let auto = state
        .db
        .get_setting("auto_approve_desktop")
        .map(|v| v == "true")
        .unwrap_or(false);
    Json(json!({ "ok": true, "auto_approve_desktop": auto })).into_response()
}

async fn api_workspace_context_refresh(State(state): State<Arc<Engine>>) -> Response {
    let ws = context_engine::resolve_workspace(&state.db);
    match context_engine::refresh_context(&ws) {
        Ok(text) => {
            let tokens = crate::optimize::estimate_tokens(&text);
            state.bus.emit(OrchEvent::ContextUpdated {
                summary: Some(format!("CONTEXT.md refreshed ({tokens} tok)")),
            });
            Json(json!({ "ok": true, "tokens": tokens, "chars": text.len() })).into_response()
        }
        Err(e) => error_response(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

async fn api_skills_get(State(state): State<Arc<Engine>>) -> Response {
    let ws = context_engine::resolve_workspace(&state.db);
    let skills = optimize::load_all_skills(&state.skills_dir, Some(&ws));
    Json(json!({
        "skills": skills.iter().map(|s| json!({ "name": s.name, "triggers": s.triggers })).collect::<Vec<_>>()
    }))
    .into_response()
}

async fn api_skills_post(State(state): State<Arc<Engine>>, Json(body): Json<Value>) -> Response {
    let name = body
        .get("name")
        .and_then(|n| n.as_str())
        .unwrap_or("skill")
        .trim()
        .to_string();
    let content = body.get("body").and_then(|n| n.as_str()).unwrap_or("");
    let triggers = body.get("triggers").and_then(|t| t.as_str()).unwrap_or("");
    if name.is_empty() || content.is_empty() {
        return error_response(StatusCode::BAD_REQUEST, "name and body required");
    }
    let ws = context_engine::resolve_workspace(&state.db);
    let dir = ws.join(".katana").join("skills");
    if let Err(e) = std::fs::create_dir_all(&dir) {
        return error_response(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string());
    }
    let md = format!("---\nname: {name}\ntriggers: {triggers}\n---\n{content}\n");
    let path = dir.join(format!("{}.md", name));
    match std::fs::write(&path, md) {
        Ok(()) => {
            state.bus.emit(OrchEvent::Log {
                level: "info".into(),
                message: format!("skill '{name}' added to workspace .katana/skills"),
            });
            Json(json!({ "ok": true, "path": format!(".katana/skills/{}.md", name) })).into_response()
        }
        Err(e) => error_response(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    }
}

async fn api_telemetry(State(state): State<Arc<Engine>>) -> Response {
    let sid = state.current_session.lock().await.clone();
    let (prompt, completion, saved, cost) = state.db.usage_totals(&sid);
    let (local, total) = state.db.token_split(&sid);
    let split = if total > 0 {
        ((local as f64 / total as f64) * 100.0).round() as u32
    } else {
        82
    };
    Json(json!({
        "local_split": split.min(100),
        "saved_tokens": saved,
        "cost_usd": cost,
        "mcp_calls": state.db.mcp_call_count(),
        "total_tokens": prompt + completion,
        "prompt_tokens": prompt,
        "completion_tokens": completion
    }))
    .into_response()
}

async fn api_sessions(State(state): State<Arc<Engine>>) -> Response {
    let sessions = state.db.list_sessions(20);
    Json(json!({
        "sessions": sessions.iter().map(|(id, title, upd)| json!({ "id": id, "title": title, "updated_at": upd })).collect::<Vec<_>>()
    }))
    .into_response()
}

async fn api_session_detail(State(state): State<Arc<Engine>>, Path(id): Path<String>) -> Response {
    let messages = state.db.list_messages(&id, 100);
    let board = state.db.list_board(&id);
    let crews = state.db.list_crews();
    let crew_id = crews.first().map(|c| c.id);
    Json(json!({
        "id": id,
        "messages": messages.iter().map(|(role, content, ts)| json!({ "role": role, "content": content, "created_at": ts })).collect::<Vec<_>>(),
        "board_tasks": board.iter().map(|t| json!({ "id": t.id, "label": t.label, "assignee": t.assignee, "state": t.state, "node_id": t.node_id })).collect::<Vec<_>>(),
        "crew_id": crew_id
    }))
    .into_response()
}

async fn api_pipeline_config(State(state): State<Arc<Engine>>, Json(body): Json<Value>) -> Response {
    if let Some(mr) = body.get("max_rounds").and_then(|m| m.as_u64()) {
        state.pipeline.lock().await.max_rounds = mr as u32;
        state.db.set_setting("max_rounds", &mr.to_string());
        state.bus.emit(OrchEvent::ConfigUpdated {
            key: "max_rounds".into(),
            value: json!(mr),
            summary: Some(format!("Review loop capped at {} round(s).", mr)),
        });
    }
    if let Some(aa) = body.get("auto_approve_writes").and_then(|a| a.as_bool()) {
        state.db.set_setting("auto_approve_writes", if aa { "true" } else { "false" });
        // Step 13 (autopilot): same contract as the chat control — enabling
        // auto-approve flushes every staged file so pending work completes.
        let mut suffix = String::new();
        if aa {
            let (written, failed) = pipeline::apply_pending_proposals(&state).await;
            if written > 0 || failed > 0 {
                suffix = format!(
                    " Autopilot applied {written} staged file(s){}.",
                    if failed > 0 {
                        format!(" — {failed} could not be written")
                    } else {
                        String::new()
                    }
                );
                let sid = state.current_session.lock().await.clone();
                let board = state.db.list_board(&sid);
                state.bus.emit(OrchEvent::BoardUpdated {
                    session_id: sid,
                    tasks: board
                        .iter()
                        .map(|t| {
                            json!({
                                "id": t.id, "session_id": t.session_id, "node_id": t.node_id,
                                "label": t.label, "assignee": t.assignee, "state": t.state
                            })
                        })
                        .collect(),
                });
            } else {
                suffix =
                    " No staged files were pending — future runs write directly.".into();
            }
        }
        state.bus.emit(OrchEvent::ConfigUpdated {
            key: "auto_approve_writes".into(),
            value: json!(aa),
            summary: Some(format!(
                "Auto-approve writes {}.{suffix}",
                if aa { "enabled" } else { "disabled" }
            )),
        });
    }
    if let Some(vc) = body.get("verify_commands").and_then(|v| v.as_str()) {
        state.db.set_setting("verify_commands", vc);
        state.bus.emit(OrchEvent::ConfigUpdated {
            key: "verify_commands".into(),
            value: json!(vc),
            summary: Some(if vc.trim().is_empty() {
                "Verification gate cleared.".to_string()
            } else {
                format!("Verification gate set: `{vc}`")
            }),
        });
    }
    if let Some(vt) = body.get("verify_timeout_secs").and_then(|v| v.as_u64()) {
        state.db.set_setting("verify_timeout_secs", &vt.to_string());
    }
    if let Some(mt) = body.get("max_tool_rounds").and_then(|v| v.as_u64()) {
        state
            .db
            .set_setting("max_tool_rounds", &mt.clamp(1, 20).to_string());
    }
    if let Some(ws) = body.get("workspace_dir").and_then(|w| w.as_str()) {
        state.db.set_setting("workspace_dir", ws);
        // Step 13: staged proposals belong to the previous workspace.
        let sid = state.current_session.lock().await.clone();
        state.db.clear_proposed_files(&sid);
        state.bus.emit(OrchEvent::ConfigUpdated {
            key: "workspace_dir".into(),
            value: json!(ws),
            summary: Some(format!("Workspace set to {}", ws)),
        });
    }
    if let Some(crew_name) = body.get("active_crew").and_then(|c| c.as_str()) {
        state.db.set_setting("active_crew", crew_name);
        let sid = state.current_session.lock().await.clone();
        state.bus.emit(OrchEvent::SessionStateChanged {
            session_id: sid,
            crew: crew_name.to_string(),
            summary: Some(format!("Switched active crew to {}.", crew_name)),
        });
        if let Some(crew) = state.db.crew_by_name(crew_name) {
            if let Ok(graph) = serde_json::from_str::<Value>(&crew.graph_json) {
                state.bus.emit(OrchEvent::CrewGraphUpdated {
                    crew: crew_name.to_string(),
                    graph,
                    summary: Some(format!("Switched active crew to {}.", crew_name)),
                });
            }
        }
    }
    if let Some(node_id) = body.get("node_id").and_then(|n| n.as_str()) {
        let crew_name = body
            .get("crew")
            .and_then(|c| c.as_str())
            .map(String::from)
            .unwrap_or_else(|| control::active_crew(&state.db));
        if let Some(crew) = state.db.crew_by_name(&crew_name) {
            if let Ok(mut graph) = serde_json::from_str::<Value>(&crew.graph_json) {
                let mut changed = false;
                if let Some(nodes) = graph.get_mut("nodes").and_then(|n| n.as_array_mut()) {
                    for n in nodes.iter_mut() {
                        if n.get("id").and_then(|i| i.as_str()) == Some(node_id) {
                            if let Some(data) = n.get_mut("data") {
                                if let Some(m) = body.get("model") {
                                    data["model"] = m.clone();
                                    changed = true;
                                }
                                if let Some(bp) = body.get("breakpoint") {
                                    data["breakpoint"] = bp.clone();
                                    changed = true;
                                }
                                if let Some(sk) = body.get("skills") {
                                    data["skills"] = sk.clone();
                                    changed = true;
                                }
                                if let Some(mc) = body.get("mcps") {
                                    data["mcps"] = mc.clone();
                                    changed = true;
                                }
                            }
                        }
                    }
                }
                if changed {
                    state.db.upsert_crew(&crew_name, &graph.to_string());
                    state.bus.emit(OrchEvent::CrewGraphUpdated {
                        crew: crew_name.clone(),
                        graph,
                        summary: Some(format!("Node {} updated in {}.", node_id, crew_name)),
                    });
                }
            }
        }
    }
    Json(json!({ "ok": true })).into_response()
}

async fn api_session_activate(State(state): State<Arc<Engine>>, Path(id): Path<String>) -> Response {
    // Bind the active session so board / apply-files / pipeline target it server-side.
    *state.current_session.lock().await = id.clone();
    let messages = state.db.list_messages(&id, 100);
    let board = state.db.list_board(&id);
    let crews = state.db.list_crews();
    let crew_id = crews.first().map(|c| c.id);
    state.bus.emit(OrchEvent::SessionStateChanged {
        session_id: id.clone(),
        crew: control::active_crew(&state.db),
        summary: Some(format!("Activated session {}.", id)),
    });
    Json(json!({
        "id": id,
        "messages": messages.iter().map(|(role, content, ts)| json!({ "role": role, "content": content, "created_at": ts })).collect::<Vec<_>>(),
        "board_tasks": board.iter().map(|t| json!({ "id": t.id, "label": t.label, "assignee": t.assignee, "state": t.state, "node_id": t.node_id })).collect::<Vec<_>>(),
        "crew_id": crew_id
    }))
    .into_response()
}

async fn api_board_apply_files(State(state): State<Arc<Engine>>, _body: Json<Value>) -> Response {
    // Always operate on the ACTIVE session.
    let sid = state.current_session.lock().await.clone();
    let workspace = state
        .db
        .get_setting("workspace_dir")
        .unwrap_or_else(|| "./orchestrator".into());
    let workspace_path = std::path::PathBuf::from(&workspace);
    let files = state.db.list_proposed_files(&sid);
    let mut written = 0;
    let mut failed = 0;
    for (id, path, content, _node, base_sha, base_snap) in files {
        let rel = crate::lock_manager::normalize_file_key(&path);
        let safe = !rel.is_empty()
            && !rel.starts_with('/')
            && rel.chars().nth(1) != Some(':')
            && !rel.split('/').any(|c| c == "..");
        if safe {
            let full = workspace_path.join(&rel);
            if let Some(parent) = full.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            // Step 12: same optimistic hash + 3-way merge guard as auto_approve.
            let held: Vec<crate::lock_manager::Lease> = if base_sha.is_empty() {
                Vec::new()
            } else {
                vec![crate::lock_manager::Lease {
                    id: format!("proposed-{id}"),
                    resource_key: crate::lock_manager::file_key(&rel),
                    holder_id: _node.clone().unwrap_or_else(|| "project-folder".into()),
                    holder_model: "proposed".into(),
                    ticket_id: format!("proposed-{id}"),
                    base_sha256: base_sha,
                    base_snapshot: base_snap.map(std::path::PathBuf::from),
                    acquired_at: 0,
                    expires_at: i64::MAX,
                }]
            };
            let (wrote, _merged, _conflicted) =
                pipeline::guarded_file_write(&workspace_path, &rel, content.as_bytes(), &held);
            if wrote {
                written += 1;
            } else {
                failed += 1;
            }
        } else {
            failed += 1;
        }
        state.db.delete_proposed_file(id);
    }
    let board = state.db.list_board(&sid);
    Json(json!({ "written": written, "failed": failed, "tasks": board })).into_response()
}

fn extract_text(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter_map(|p| p.get("text").and_then(|t| t.as_str()))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

fn last_user_text(messages: &[Value]) -> String {
    messages
        .iter()
        .rev()
        .find(|m| m.get("role").and_then(|r| r.as_str()) == Some("user"))
        .map(|m| extract_text(m.get("content").unwrap_or(&Value::Null)))
        .unwrap_or_default()
}

fn error_response(code: StatusCode, msg: &str) -> Response {
    (
        code,
        Json(json!({ "error": { "message": msg, "type": "orchestrator_error" } })),
    )
        .into_response()
}

fn client_source(headers: &HeaderMap) -> String {
    if let Some(v) = headers
        .get("x-katana-source")
        .and_then(|v| v.to_str().ok())
    {
        if !v.trim().is_empty() {
            return v.trim().to_string();
        }
    }
    let ua = headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_lowercase();
    if ua.contains("cline") {
        "cline".into()
    } else if ua.contains("cursor") {
        "cursor".into()
    } else if ua.contains("vscode") || ua.contains("visual studio code") {
        "vscode".into()
    } else if ua.contains("curl") || ua.contains("postman") {
        "cli".into()
    } else {
        "api".into()
    }
}

/// Step 12: crew name -> model slug (lowercase, non-alphanumerics to '-').
pub fn crew_slug(name: &str) -> String {
    name.to_lowercase()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c
            } else {
                '-'
            }
        })
        .collect::<String>()
        .trim_matches('-')
        .to_string()
}

/// Resolve a chat `model` value to a saved crew name (slug, `katana/<slug>`,
/// `crew/<slug>`, or the exact crew name).
pub fn crew_for_model(state: &Engine, model: &str) -> Option<String> {
    let m = model.trim();
    let m2 = m
        .strip_prefix("katana/")
        .or_else(|| m.strip_prefix("crew/"))
        .unwrap_or(m);
    if m2.is_empty() || m2.eq_ignore_ascii_case("auto") {
        return None;
    }
    state
        .db
        .list_crews()
        .into_iter()
        .find(|c| crew_slug(&c.name) == m2.to_lowercase() || c.name.eq_ignore_ascii_case(m2))
        .map(|c| c.name)
}

/// Step 12: workspace merkle proxy for cache keying (porcelain hash).
fn workspace_merkle(state: &Engine) -> String {
    let ws = context_engine::resolve_workspace(&state.db);
    let st = git_tracker::refresh_state(&ws);
    format!("{:x}", crate::context_engine::fnv1a64(st.porcelain.as_bytes()))
}

/// True when a plain prompt asks for a file/folder change, so it must go through
/// the edit pipeline (read → patch → verify) instead of a single prose reply.
/// Deliberately broad: a false positive only costs latency, a false negative means
/// the model answers in chat and nothing is ever written to disk.
pub fn is_edit_intent(prompt: &str) -> bool {
    const INTENTS: &[&str] = &[
        "create", "add", "edit", "modify", "update", "delete", "rename", "write", "folder",
        "file", "scaffold",
    ];
    const EXTS: &[&str] = &[
        ".md", ".py", ".rs", ".ts", ".tsx", ".js", ".json", ".txt", ".toml",
    ];
    let lower = prompt.to_lowercase();
    if INTENTS.iter().any(|k| lower.contains(k)) {
        return true;
    }
    // Any token that mentions a known extension counts as an edit request. Using
    // `contains` (not `ends_with`) so trailing punctuation like "notes.md," still matches.
    prompt.split_whitespace().any(|tok| EXTS.iter().any(|e| tok.to_lowercase().contains(e)))
}

fn should_orchestrate(model: &str, prompt: &str, has_client_tools: bool) -> bool {
    if has_client_tools {
        // IDE tool-call loops must stay on the flat pass-through path so client tools
        // (write_to_file / execute_command / ...) keep working exactly as provided.
        return false;
    }
    let m = model.trim().to_lowercase();
    let auto = m.is_empty() || matches!(m.as_str(), "auto" | "default" | "katana" | "orchestrator");
    if !auto {
        return false;
    }
    let p = prompt.trim();
    p.to_lowercase().starts_with("/architect")
        || crate::router::classify(p) == "architect"
        || is_edit_intent(p)
}

fn narration_for(event: &OrchEvent) -> Option<String> {
    match event {
        OrchEvent::NodeStatus {
            node_id,
            status,
            detail,
            provider,
            model,
        } => {
            // Step 12: the scheduler trace forwards verbatim into the SSE
            // <think> stream so external IDEs see wave/file ownership.
            if node_id == "scheduler" {
                return Some(detail.clone().unwrap_or_else(|| status.clone()));
            }
            let attr = match (provider, model) {
                (Some(p), Some(m)) => format!(" • {p}/{m}"),
                _ => String::new(),
            };
            Some(format!(
                "[Katana {node_id}{attr}] {status}{}",
                detail
                    .as_ref()
                    .map(|d| format!(" — {d}"))
                    .unwrap_or_default()
            ))
        }
        OrchEvent::RouteCompleted {
            role,
            provider,
            model,
            tokens,
            latency_ms,
            cost_usd,
            task,
        } => {
            let tok_s = if *latency_ms > 0 {
                *tokens as f64 / (*latency_ms as f64 / 1000.0)
            } else {
                0.0
            };
            Some(format!(
                "[Katana {role} • {provider}/{model}]{} — {tokens} tok • {tok_s:.0} tok/s • {latency_ms} ms • ${cost_usd:.4}",
                task.as_ref()
                    .map(|t| format!(" {t}"))
                    .unwrap_or_default()
            ))
        }
        OrchEvent::BoardUpdated { session_id, tasks } => Some(format!(
            "[Katana Board] {} ticket(s) queued for {}",
            tasks.len(),
            session_id
        )),
        // Step 13: pipeline warnings (e.g. a run that changed no files) now
        // reach the SSE narration + monitor instead of dying on `_ => None`.
        OrchEvent::Log { level, message } => Some(format!("[Katana {level}] {message}")),
        OrchEvent::BreakpointPaused { node_id, .. } => {
            Some(format!("[Katana Gate] paused before {node_id}"))
        }
        OrchEvent::McpTool {
            tool, ok, detail, ..
        } => Some(format!(
            "[MCP] {tool} -> {}{}",
            if *ok { "" } else { "failed: " },
            detail
        )),
        OrchEvent::FailoverTriggered { from, to, reason } => {
            Some(format!("[Failover] {from} -> {to} ({reason})"))
        }
        OrchEvent::ContextOffloaded {
            tool,
            file,
            chars,
            tokens_saved,
        } => Some(format!(
            "[Katana context] offloaded {tool} -> .katana/offload/{file} ({chars} chars, ~{tokens_saved} tok saved)"
        )),
        OrchEvent::SkillsUpdated { summary } => Some(format!(
            "[Katana skills] {}",
            summary.as_deref().unwrap_or("library updated")
        )),
        OrchEvent::ContextUpdated { summary } => Some(format!(
            "[Katana context] {}",
            summary.as_deref().unwrap_or("CONTEXT.md refreshed")
        )),
        OrchEvent::LocksUpdated { summary } => Some(format!(
            "[Katana locks] {}",
            summary.as_deref().unwrap_or("lease table updated")
        )),
        OrchEvent::CacheHit { saved_tokens, model } => Some(format!(
            "[cache] hit{} — {saved_tokens} tokens saved, 0 spent",
            model.as_deref().map(|m| format!(" {m}")).unwrap_or_default()
        )),
        OrchEvent::PipelineStarted { crew, nodes } => Some(format!(
            "[Katana] pipeline started for {crew} ({nodes} nodes)"
        )),
        OrchEvent::PipelineFinished { crew, ok, detail } => Some(format!(
            "[Katana] pipeline finished for {crew} (ok={ok}){}",
            detail
                .as_ref()
                .map(|d| format!(" — {d}"))
                .unwrap_or_default()
        )),
        _ => None,
    }
}

fn orchestration_final(result: Result<Value, String>) -> (bool, String) {
    match result {
        Ok(v) => {
            let blueprint = v
                .get("blueprint")
                .and_then(|b| b.as_str())
                .unwrap_or("");
            let mut swarm = String::new();
            if let Some(outputs) = v.get("outputs").and_then(|o| o.as_array()) {
                for o in outputs.iter().rev() {
                    if o.get("node").and_then(|n| n.as_str()) == Some("swarm") {
                        if let Some(arr) = o.get("outputs").and_then(|x| x.as_array()) {
                            swarm = arr
                                .iter()
                                .filter_map(|s| s.as_str())
                                .collect::<Vec<_>>()
                                .join("\n\n---\n\n");
                            break;
                        }
                    }
                }
            }
            let summary = v
                .get("run_summary")
                .and_then(|s| s.as_str())
                .unwrap_or("");
            let mut out = String::new();
            if !blueprint.trim().is_empty() {
                out.push_str("# Katana Orchestration Plan\n\n");
                out.push_str(blueprint.trim());
                out.push_str("\n\n");
            }
            if !swarm.trim().is_empty() {
                out.push_str("## Dev Swarm Output\n\n");
                out.push_str(swarm.trim());
            }
            // Step 13: every orchestrated run ends with the plain-language
            // Run Summary (docs/KATANA_SPEC.md §4 rule 9) — what was done,
            // which agents ran and what each did, and what each was thinking.
            if !summary.trim().is_empty() {
                if !out.trim().is_empty() {
                    out.push_str("\n\n---\n\n");
                }
                out.push_str(summary.trim());
            }
            if out.trim().is_empty() {
                out.push_str("Katana orchestration completed.");
            }
            (true, out)
        }
        Err(e) => (false, format!("Katana orchestration failed: {e}")),
    }
}

fn sse_chunk(model: &str, delta: Value, finish: Option<&str>) -> Vec<u8> {
    let v = json!({
        "id": "chatcmpl-katana-orchestrated",
        "object": "chat.completion.chunk",
        "model": model,
        "choices": [{
            "index": 0,
            "delta": delta,
            "finish_reason": finish
        }]
    });
    format!("data: {v}\n\n").into_bytes()
}

fn narration_chunk(model: &str, line: &str) -> Vec<u8> {
    let text = format!("{line}\n");
    sse_chunk(
        model,
        json!({ "content": text, "reasoning_content": text }),
        None,
    )
}

/// Multi-agent delegation for complex `model: "auto"` requests.
/// Streams a `<think>` narration block (plus `delta.reasoning_content`) while the
/// Orchestrator -> Architect -> Dev Swarm -> Reviewer pipeline runs, then emits the
/// clean consolidated answer outside the think block.
async fn orchestrated_completion(
    state: Arc<Engine>,
    model: String,
    task: String,
    session_id: Option<String>,
    stream: bool,
    source: String,
    crew_override: Option<String>,
) -> Response {
    let crew_name = crew_override.unwrap_or_else(|| control::active_crew(&state.db));
    let graph_value = state
        .db
        .crew_by_name(&crew_name)
        .and_then(|c| serde_json::from_str::<Value>(&c.graph_json).ok())
        .unwrap_or_else(|| json!({"nodes":[],"edges":[]}));
    let sid = state.current_session.lock().await.clone();
    let graph = pipeline::PipelineGraph::from_value(&graph_value);

    let mut rx = state.bus.subscribe();
    let eng = state.clone();
    let task_for_pipeline = task.clone();
    let sid_for_pipeline = sid.clone();
    let mut handle = tokio::spawn(async move {
        pipeline::run_pipeline(eng, graph, task_for_pipeline, sid_for_pipeline).await
    });

    if stream {
        let state_for_stream = state.clone();
        let sid_for_stream = session_id.clone();
        let source_for_stream = source.clone();
        let model_for_stream = model.clone();
        let body_stream = async_stream::stream! {
            yield Ok::<Vec<u8>, std::io::Error>(sse_chunk(
                &model_for_stream,
                json!({ "role": "assistant", "content": "<think\n" }),
                None,
            ));

            let mut result: Option<Result<Value, String>> = None;
            while result.is_none() {
                tokio::select! {
                    ev = rx.recv() => {
                        if let Ok(event) = ev {
                            if let Some(line) = narration_for(&event) {
                                yield Ok(narration_chunk(&model_for_stream, &line));
                            }
                        }
                    }
                    res = &mut handle => {
                        result = Some(match res {
                            Ok(r) => r,
                            Err(e) => Err(format!("pipeline task failed: {e}")),
                        });
                    }
                }
            }
            while let Ok(event) = rx.try_recv() {
                if let Some(line) = narration_for(&event) {
                    yield Ok(narration_chunk(&model_for_stream, &line));
                }
            }

            let (ok, final_text) = orchestration_final(result.unwrap_or_else(|| Err("no result".into())));
            yield Ok(sse_chunk(&model_for_stream, json!({ "content": "</think\n\n" }), None));
            yield Ok(sse_chunk(&model_for_stream, json!({ "content": final_text }), None));
            yield Ok(sse_chunk(&model_for_stream, json!({}), Some("stop")));
            yield Ok(b"data: [DONE]\n\n".to_vec());

            if let Some(sid) = &sid_for_stream {
                state_for_stream
                    .db
                    .append_message(sid, "assistant", &final_text, None);
            }
            state_for_stream.bus.emit(OrchEvent::ExternalRequestFinished {
                source: source_for_stream,
                ok,
                tokens: optimize::estimate_tokens(&final_text),
            });
        };

        return Response::builder()
            .header(header::CONTENT_TYPE, "text/event-stream")
            .header(header::CACHE_CONTROL, "no-cache")
            .header(header::CONNECTION, "keep-alive")
            .body(Body::from_stream(body_stream))
            .unwrap_or_else(|_| {
                error_response(StatusCode::INTERNAL_SERVER_ERROR, "orchestration stream failed")
            });
    }

    let mut narration = String::new();
    let mut result: Option<Result<Value, String>> = None;
    while result.is_none() {
        tokio::select! {
            ev = rx.recv() => {
                if let Ok(event) = ev {
                    if let Some(line) = narration_for(&event) {
                        narration.push_str(&line);
                        narration.push('\n');
                    }
                }
            }
            res = &mut handle => {
                result = Some(match res {
                    Ok(r) => r,
                    Err(e) => Err(format!("pipeline task failed: {e}")),
                });
            }
        }
    }
    let (ok, final_text) = orchestration_final(result.unwrap_or_else(|| Err("no result".into())));
    if let Some(sid) = &session_id {
        state.db.append_message(sid, "assistant", &final_text, None);
    }
    state.bus.emit(OrchEvent::ExternalRequestFinished {
        source,
        ok,
        tokens: optimize::estimate_tokens(&final_text),
    });

    Json(json!({
        "id": "chatcmpl-katana-orchestrated",
        "object": "chat.completion",
        "created": 0,
        "model": model,
        "choices": [{
            "index": 0,
            "message": {
                "role": "assistant",
                "content": final_text,
                "reasoning_content": narration
            },
            "finish_reason": "stop"
        }],
        "usage": {
            "prompt_tokens": optimize::estimate_tokens(&task),
            "completion_tokens": optimize::estimate_tokens(&final_text),
            "total_tokens": optimize::estimate_tokens(&task) + optimize::estimate_tokens(&final_text)
        },
        "katana_orchestrated": true
    }))
    .into_response()
}

/// Synthetic OpenAI-compatible reply for a handled Studio control intent.
fn control_response(message: &str, stream: bool) -> Response {
    let model = "katana-control";
    if stream {
        let chunk = json!({
            "id": "chatcmpl-katana-control",
            "object": "chat.completion.chunk",
            "model": model,
            "choices": [{
                "index": 0,
                "delta": { "role": "assistant", "content": message },
                "finish_reason": null
            }]
        });
        let done = json!({
            "id": "chatcmpl-katana-control",
            "object": "chat.completion.chunk",
            "model": model,
            "choices": [{
                "index": 0,
                "delta": {},
                "finish_reason": "stop"
            }]
        });
        let body = format!("data: {}\n\ndata: {}\n\ndata: [DONE]\n\n", chunk, done);
        return Response::builder()
            .header(header::CONTENT_TYPE, "text/event-stream")
            .header(header::CACHE_CONTROL, "no-cache")
            .header(header::CONNECTION, "keep-alive")
            .body(Body::from(body))
            .unwrap_or_else(|_| {
                error_response(StatusCode::INTERNAL_SERVER_ERROR, "control stream build failed")
            });
    }

    Json(json!({
        "id": "chatcmpl-katana-control",
        "object": "chat.completion",
        "created": 0,
        "model": model,
        "choices": [{
            "index": 0,
            "message": { "role": "assistant", "content": message },
            "finish_reason": "stop"
        }],
        "usage": { "prompt_tokens": 0, "completion_tokens": 0, "total_tokens": 0 },
        "katana_control": true
    }))
    .into_response()
}

async fn chat_completions(
    State(state): State<Arc<Engine>>,
    headers: HeaderMap,
    Json(req): Json<Value>,
) -> Response {
    let model = req
        .get("model")
        .and_then(|m| m.as_str())
        .unwrap_or("auto")
        .to_string();
    let messages = req
        .get("messages")
        .cloned()
        .unwrap_or(Value::Array(Vec::new()));
    let stream = req
        .get("stream")
        .and_then(|s| s.as_bool())
        .unwrap_or(false);
    let session_id = req
        .get("session_id")
        .and_then(|s| s.as_str())
        .map(String::from);
    let enable_search = req.get("enable_search").and_then(|s| s.as_bool());
    let source = client_source(&headers);
    let user_text = messages
        .as_array()
        .map(|arr| last_user_text(arr))
        .unwrap_or_default();
    let prompt_preview: String = user_text.chars().take(160).collect();

    state.bus.emit(OrchEvent::ExternalRequestStarted {
        source: source.clone(),
        model: model.clone(),
        prompt: prompt_preview,
    });

    if let Some(sid) = &session_id {
        state.db.ensure_session(sid);
        if let Some(user) = messages.as_array().and_then(|a| a.iter().rev().find(|m| {
            m.get("role").and_then(|r| r.as_str()) == Some("user")
        })) {
            let text = extract_text(user.get("content").unwrap_or(&Value::Null));
            if !text.is_empty() {
                state.db.append_message(sid, "user", &text, None);
            }
        }
    }

    // --- Studio control intent short-circuit ---
    // A PromptBar / chat request that mutates Studio state (crews, models, breakpoints,
    // workspace) is handled here instead of being sent to a model. The exact graph
    // mutation is broadcast as `crewGraphUpdated` so every open canvas stays in sync.
    if control::looks_like_control(&user_text) {
        let outcome = control::handle(&state, &user_text).await;
        if outcome.handled {
            if let Some(sid) = &session_id {
                state.db.append_message(sid, "assistant", &outcome.message, None);
            }
            state.bus.emit(OrchEvent::ExternalRequestFinished {
                source: source.clone(),
                ok: true,
                tokens: optimize::estimate_tokens(&outcome.message),
            });
            return control_response(&outcome.message, stream);
        }
    }

    // --- Smart multi-agent delegation for complex `auto` requests ---
    let has_client_tools = req
        .get("tools")
        .and_then(|t| t.as_array())
        .map(|a| !a.is_empty())
        .unwrap_or(false);
    // Step 12: a crew slug ("katana-swarm1", "katana/pure-local-strata-crew",
    // or the exact crew name) activates that crew and runs its full pipeline.
    if let Some(crew_name) = crew_for_model(&state, &model) {
        state.db.set_setting("active_crew", &crew_name);
        state.bus.emit(OrchEvent::ConfigUpdated {
            key: "active_crew".into(),
            value: json!(crew_name),
            summary: Some(format!("activated crew {crew_name}")),
        });
        return orchestrated_completion(
            state.clone(),
            model,
            user_text,
            session_id,
            stream,
            source,
            Some(crew_name),
        )
        .await;
    }
    // --- Step 3: Pi bridge routing ---
    // Edit-intent prompts (is_edit_intent) are delegated to the Pi coding agent
    // instead of the old in-house pipeline. The legacy pipeline stays reachable
    // through the explicit `/pipeline` prefix.
    let is_pipeline_override = user_text
        .trim()
        .to_lowercase()
        .starts_with("/pipeline");
    let is_architect_override = user_text
        .trim()
        .to_lowercase()
        .starts_with("/architect");
    if !has_client_tools
        && !is_pipeline_override
        && !is_architect_override
        && crate::router::classify(&user_text) != "architect"
        && is_edit_intent(&user_text)
    {
        return crate::pi_bridge::pi_completion(
            state.clone(),
            model,
            user_text,
            session_id,
            stream,
            source,
        )
        .await;
    }
    // Step 12: SimHash semantic response cache (15-min TTL, <5ms, 0 tokens).
    if !has_client_tools {
        let temp = req.get("temperature").and_then(|t| t.as_f64()).unwrap_or(1.0);
        let sim = crate::context_engine::simhash64(&optimize::flatten_text(
            messages.as_array().cloned().unwrap_or_default().as_slice(),
        ));
        let merkle = workspace_merkle(&state);
        let role = crate::router::classify(&user_text);
        let max_ham = if temp <= 0.2 { 2 } else { 0 };
        if let Some((cached_text, _h)) =
            state.db.cache_get(role, &model, &merkle, sim as i64, max_ham, 900)
        {
            let saved = optimize::estimate_tokens(&cached_text);
            state.bus.emit(OrchEvent::CacheHit {
                saved_tokens: saved,
                model: Some(model.clone()),
            });
            state.db.log_usage(&crate::db::UsageRow {
                id: 0,
                session_id: session_id.clone().unwrap_or_else(|| "katana-main".into()),
                provider: "cache".into(),
                model: model.clone(),
                role: role.into(),
                prompt_tokens: 0,
                completion_tokens: 0,
                cached_tokens: saved,
                tokens_saved: saved,
                cost_usd: 0.0,
                latency_ms: 0,
                created_at: String::new(),
            });
            if stream {
                let model_for_stream = model.clone();
                let text = cached_text.clone();
                let body_stream = async_stream::stream! {
                    yield Ok::<Vec<u8>, std::io::Error>(sse_chunk(
                        &model_for_stream,
                        json!({ "role": "assistant", "content": text }),
                        None,
                    ));
                    yield Ok(sse_chunk(&model_for_stream, json!({}), Some("stop")));
                    yield Ok(b"data: [DONE]\n\n".to_vec());
                };
                return Response::builder()
                    .header(header::CONTENT_TYPE, "text/event-stream")
                    .body(Body::from_stream(body_stream))
                    .unwrap_or_else(|_| {
                        error_response(StatusCode::INTERNAL_SERVER_ERROR, "cache stream failed")
                    });
            }
            return Json(json!({
                "id": "chatcmpl-katana-cache",
                "object": "chat.completion",
                "model": model,
                "choices": [{
                    "index": 0,
                    "message": { "role": "assistant", "content": cached_text },
                    "finish_reason": "stop"
                }],
                "usage": { "prompt_tokens": 0, "completion_tokens": 0, "total_tokens": 0 }
            }))
            .into_response();
        }
    }
    if should_orchestrate(&model, &user_text, has_client_tools) {
        return orchestrated_completion(
            state.clone(),
            model,
            user_text,
            session_id,
            stream,
            source,
            None,
        )
        .await;
    }

    // LinUCB contextual bandit: for plain "auto" requests, learn the optimal
    // local-vs-cloud route from reviewer rewards + latency; fall back to the
    // deterministic rule-based route when the bandit cannot serve.
    let auto_text = messages
        .as_array()
        .map(|arr| {
            arr.iter()
                .rev()
                .find(|m| m.get("role").and_then(|r| r.as_str()) == Some("user"))
                .and_then(|m| m.get("content").and_then(|c| c.as_str()))
                .unwrap_or("")
                .to_string()
        })
        .unwrap_or_default();
    let plan = match if model.eq_ignore_ascii_case("auto") {
        crate::router::auto_plan(&state.db, &auto_text)
            .or_else(|| state.db.resolve_route(&model, &messages))
    } else {
        state.db.resolve_route(&model, &messages)
    } {
        Some(p) => p,
        None => return error_response(StatusCode::BAD_REQUEST, "could not resolve model"),
    };

    // --- Optimization chain ---
    let mut msgs: Vec<Value> = messages.as_array().cloned().unwrap_or_default();
    let last_user = last_user_text(&msgs);

    // Step 7: workspace scratchpad + two-stage context engine.
    let ws = context_engine::resolve_workspace(&state.db);
    let _ = context_engine::ensure_scratchpad(&ws);
    let session_key = session_id.as_deref().unwrap_or("katana-main");

    let skills = optimize::load_all_skills(&state.skills_dir, Some(&ws));
    optimize::inject_skills(&mut msgs, &skills, None, &last_user);

    if let Some(query) = tools::search_requested(enable_search, &last_user) {
        if let Some(exa) = state.db.provider_by_name("exa") {
            let results = tools::exa_search(&exa, &query, 4).await;
            if !results.is_empty() {
                let ctx = tools::build_search_context(&results);
                // Lossless offload of bulky search context (>3k chars) -> pointer stub.
                match context_engine::offload_text(&ws, "exa-search", &ctx) {
                    Some(res) => {
                        context_engine::record_offload(&state.db, session_key, res.tokens_saved, &res.filename);
                        context_engine::emit_offloaded(&state.bus, "exa-search", &res);
                        msgs.insert(0, json!({ "role": "system", "content": res.stub }));
                    }
                    None => msgs.insert(0, json!({ "role": "system", "content": ctx })),
                }
            }
        }
    }

    // Stage 1 (prune consumed tool outputs) + Stage 2 (Strata rolling compaction).
    let (mut msgs, saved) = context_engine::two_stage_compact(&state.db, &state.providers, &ws, msgs).await;
    if saved > 0 {
        context_engine::record_offload(&state.db, session_key, saved, "two-stage compaction");
    }

    // Universal context: inject .katana/CONTEXT.md ONCE at the top system context
    // (deduped when the client already sent it).
    if let Some(ctx) = context_engine::inject_system(&ws) {
        let dup = msgs.iter().any(|m| {
            m.get("content")
                .and_then(|c| c.as_str())
                .map(|c| c.contains(context_engine::CONTEXT_MARKER))
                .unwrap_or(false)
        });
        if !dup {
            msgs.insert(0, json!({ "role": "system", "content": ctx }));
        }
    }

    let mut extra = req.clone();
    if let Some(obj) = extra.as_object_mut() {
        for k in ["enable_search", "session_id", "model", "messages", "stream"] {
            obj.remove(k);
        }
    }

    // Merge client-supplied tools (Cline / Cursor / VS Code) with Katana's MCP hub
    // tools — which now include Katana's built-in virtual context tools (registered
    // alongside external stdio/sse servers). Client tools win on name collisions;
    // tool_choice is forwarded untouched. katana_* tools are always dispatchable
    // internally via serves_tool/execute_tool_calls even when not merged here.
    if !state.db.list_mcp().is_empty() {
        let mcp_tools = state.mcp.tools_for_role(&state.db, &plan.role).await;
        if !mcp_tools.is_empty() {
            let mut merged: Vec<Value> = extra
                .get("tools")
                .and_then(|t| t.as_array())
                .cloned()
                .unwrap_or_default();
            for tool in mcp_tools {
                let exists = merged.iter().any(|t| {
                    t.pointer("/function/name").and_then(|n| n.as_str())
                        == Some(tool.name.as_str())
                });
                if !exists {
                    merged.push(json!({
                        "type": "function",
                        "function": {
                            "name": tool.name,
                            "description": tool.description,
                            "parameters": tool.input_schema
                        }
                    }));
                }
            }
            if let Some(obj) = extra.as_object_mut() {
                obj.insert("tools".into(), json!(merged));
            }
        }
    }

    let start = Instant::now();

    // --- Dispatch with failover loop ---
    let mut provider = plan.provider.clone();
    let mut current_model = plan.model.clone();
    // Preemptive failover: local latency anomaly (latest > mean + 3σ) is handed
    // to the fallback chain BEFORE dispatch, instead of waiting for a failure.
    if provider.name == "strata"
        && crate::router::latency_anomaly(&state.db, "strata", &current_model)
        && !plan.fallbacks.is_empty()
    {
        let (fp, fm) = &plan.fallbacks[0];
        state.bus.emit(OrchEvent::FailoverTriggered {
            from: provider.name.clone(),
            to: fp.name.clone(),
            reason: "preemptive: local latency > mean + 3σ".into(),
        });
        provider = fp.clone();
        current_model = fm.clone();
    }
    let mut attempt = 0usize;
    let mut last_err = String::from("no attempt made");
    let mut resp_opt: Option<reqwest::Response> = None;

    // Step 12: speculative TTFT racing (ORCH_HEDGE_MS, default 1500ms): if the
    // local Strata is slow to first response, fire the cloud fallback
    // concurrently and stream whichever wins; the loser is aborted.
    if stream && provider.name == "strata" && !plan.fallbacks.is_empty() {
        let (fp, fm) = &plan.fallbacks[0];
        let local_body =
            Providers::build_body(&current_model, Value::Array(msgs.clone()), stream, &extra);
        let cloud_body = Providers::build_body(fm, Value::Array(msgs.clone()), stream, &extra);
        let lp = provider.clone();
        let cp = fp.clone();
        let hedge_ms: u64 = std::env::var("ORCH_HEDGE_MS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(1500);
        let lf = Box::pin(state.providers.chat_raw(&lp, &local_body));
        let cf = Box::pin(state.providers.chat_raw(&cp, &cloud_body));
        match Providers::hedge_response(lf, cf, hedge_ms).await {
            Ok((resp, is_cloud)) => {
                if is_cloud {
                    state.bus.emit(OrchEvent::FailoverTriggered {
                        from: lp.name.clone(),
                        to: cp.name.clone(),
                        reason: format!(
                            "speculative TTFT hedge: local first byte > {hedge_ms}ms"
                        ),
                    });
                    provider = cp.clone();
                    current_model = fm.clone();
                }
                resp_opt = Some(resp);
            }
            Err(e) => last_err = e,
        }
    }

    loop {
        if resp_opt.is_some() {
            break;
        }
        let mut body =
            Providers::build_body(&current_model, Value::Array(msgs.clone()), stream, &extra);
        optimize::apply_cache_hints(&mut body, &provider.name, &current_model, session_id.as_deref());

        match state.providers.chat_raw(&provider, &body).await {
            Ok(resp) => {
                let status = resp.status();
                if (status.is_server_error()
                    || status == StatusCode::SERVICE_UNAVAILABLE
                    || status == StatusCode::TOO_MANY_REQUESTS
                    || status == StatusCode::PAYMENT_REQUIRED
                    || status.as_u16() == 529)
                    && attempt < plan.fallbacks.len()
                {
                    let _ = resp.text().await; // drain
                    let from_name = provider.name.clone();
                    last_err = format!("{} returned {}", provider.name, status);
                    attempt += 1;
                    let (fp, fm) = &plan.fallbacks[attempt - 1];
                    state.bus.emit(OrchEvent::FailoverTriggered {
                        from: from_name,
                        to: fp.name.clone(),
                        reason: last_err.clone(),
                    });
                    provider = fp.clone();
                    current_model = fm.clone();
                    continue;
                }
                resp_opt = Some(resp);
                break;
            }
            Err(e) => {
                let from_name = provider.name.clone();
                last_err = e;
                if attempt < plan.fallbacks.len() {
                    attempt += 1;
                    let (fp, fm) = &plan.fallbacks[attempt - 1];
                    state.bus.emit(OrchEvent::FailoverTriggered {
                        from: from_name,
                        to: fp.name.clone(),
                        reason: last_err.clone(),
                    });
                    provider = fp.clone();
                    current_model = fm.clone();
                    continue;
                }
                break;
            }
        }
    }

    let resp = match resp_opt {
        Some(r) => r,
        None => return error_response(StatusCode::BAD_GATEWAY, &last_err),
    };

    let status = resp.status();
    if !status.is_success() {
        let text = resp.text().await.unwrap_or_default();
        return error_response(
            status,
            &format!("upstream error: {}", &text[..text.len().min(300)]),
        );
    }

    if stream {
        stream_response(
            state,
            provider,
            current_model,
            resp,
            session_id,
            plan.role.clone(),
            start,
            msgs.clone(),
            source,
        )
        .await
    } else {
        non_stream_response(
            state,
            provider,
            current_model,
            resp,
            session_id,
            plan.role.clone(),
            start,
            msgs,
            source,
        )
        .await
    }
}

/// Streaming passthrough with sidecar capture of assistant text + usage, plus MCP
/// tool_call interception: buffered tool calls are executed, announced over the bus,
/// and the follow-up completion is streamed seamlessly onto the same response.
async fn stream_response(
    state: Arc<Engine>,
    provider: ProviderRow,
    model: String,
    resp: reqwest::Response,
    session_id: Option<String>,
    role: String,
    start: Instant,
    messages: Vec<Value>,
    source: String,
) -> Response {
    // Step 12: KV-cache-aligned static-first ordering (stable prefix at 0).
    let messages = optimize::order_for_kv_cache(&messages);
    let mut byte_stream = resp.bytes_stream();
    let sid = session_id.clone();
    let prov_name = provider.name.clone();
    let model_for_log = model.clone();
    let role_for_log = role.clone();
    let bus = state.bus.clone();

    let stream = async_stream::stream! {
        let mut sse = crate::sse::SseParser::new();
        let mut assistant_text = String::new();
        let mut prompt_tokens: i64 = 0;
        let mut completion_tokens: i64 = 0;
        let mut cached_tokens: i64 = 0;
        // Buffered tool calls: (id, name, arguments-fragments)
        let mut tool_calls: Vec<(String, String, String)> = Vec::new();

        let stall = Providers::chunk_stall_for(&prov_name);
        loop {
            let chunk = match tokio::time::timeout(stall, byte_stream.next()).await {
                Err(_elapsed) => {
                    bus.emit(OrchEvent::FailoverTriggered {
                        from: prov_name.clone(),
                        to: "aborted".into(),
                        reason: format!("mid-stream stall ({}s without a chunk) — aborted", stall.as_secs()),
                    });
                    yield Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "stream stalled"));
                    break;
                }
                Ok(opt) => opt,
            };
            match chunk {
                Some(Ok(bytes)) => {
                    yield Ok::<Vec<u8>, std::io::Error>(bytes.to_vec());
                    // Robust SSE accumulation (handles `data:` with/without
                    // space, multi-line data, CRLF, and the [DONE] sentinel).
                    for ev in sse.push(&String::from_utf8_lossy(&bytes)) {
                        match ev {
                            crate::sse::UpstreamEvent::Content(c) => {
                                assistant_text.push_str(&c);
                            }
                            crate::sse::UpstreamEvent::ToolDelta { index, call_id, name, arguments } => {
                                let idx = index as usize;
                                while tool_calls.len() <= idx {
                                    tool_calls.push((String::new(), String::new(), String::new()));
                                }
                                if let Some(id) = call_id {
                                    if !id.is_empty() { tool_calls[idx].0 = id; }
                                }
                                if let Some(n) = name {
                                    if !n.is_empty() { tool_calls[idx].1 = n; }
                                }
                                tool_calls[idx].2.push_str(&arguments);
                            }
                            crate::sse::UpstreamEvent::Usage { prompt_tokens: p, completion_tokens: c, cached_tokens: ct } => {
                                if p > 0 { prompt_tokens = p; }
                                if c > 0 { completion_tokens = c; }
                                cached_tokens = ct;
                            }
                            _ => {}
                        }
                    }
                }
                Some(Err(e)) => {
                    yield Err(std::io::Error::new(std::io::ErrorKind::Other, e.to_string()));
                    break;
                }
                None => break,
            }
        }
        // Flush a trailing SSE block that lacked its blank-line terminator.
        for ev in sse.finish() {
            match ev {
                crate::sse::UpstreamEvent::Content(c) => assistant_text.push_str(&c),
                crate::sse::UpstreamEvent::Usage { prompt_tokens: p, completion_tokens: c, cached_tokens: ct } => {
                    if p > 0 { prompt_tokens = p; }
                    if c > 0 { completion_tokens = c; }
                    cached_tokens = ct;
                }
                _ => {}
            }
        }

        // --- MCP tool_call interception: execute + stream the follow-up ---
        let active_tcs: Vec<(String, String, String)> = tool_calls
            .into_iter()
            .filter(|(_, n, _)| !n.is_empty())
            .collect();
        if !active_tcs.is_empty() {
            let openai_tcs: Vec<Value> = active_tcs
                .iter()
                .enumerate()
                .map(|(i, (id, name, args))| {
                    let call_id = if id.is_empty() {
                        format!("call_{}_{}", uuid::Uuid::new_v4(), i)
                    } else {
                        id.clone()
                    };
                    json!({ "id": call_id, "type": "function", "function": { "name": name, "arguments": args } })
                })
                .collect();

            let mut results = state
                .mcp
                .execute_tool_calls(
                    &state.db,
                    &openai_tcs,
                    &context_engine::resolve_workspace(&state.db),
                    sid.as_deref().unwrap_or("katana-main"),
                )
                .await;
            // Offload bulky tool outputs losslessly before they enter the prompt.
            context_engine::offload_tool_results(
                &context_engine::resolve_workspace(&state.db),
                &mut results,
                &state.db,
                sid.as_deref().unwrap_or("katana-main"),
                &bus,
            );
            // Step 9: context-mutating virtual tools refresh the UI context view.
            if openai_tcs.iter().any(|tc| {
                matches!(
                    tc.pointer("/function/name").and_then(|n| n.as_str()),
                    Some("katana_pin_decision") | Some("katana_update_context")
                )
            }) {
                bus.emit(OrchEvent::ContextUpdated {
                    summary: Some("CONTEXT.md updated via MCP tool".into()),
                });
            }
            for tc in openai_tcs.iter() {
                let name = tc.pointer("/function/name").and_then(|n| n.as_str()).unwrap_or("").to_string();
                bus.emit(OrchEvent::McpTool {
                    node_id: "mcp".into(),
                    server: "mcp".into(),
                    tool: name,
                    ok: true,
                    detail: "executed".into(),
                });
            }

            let mut followup = messages.clone();
            followup.push(json!({ "role": "assistant", "content": assistant_text, "tool_calls": openai_tcs }));
            followup.extend(results);
            let body = Providers::build_body(&model, Value::Array(followup), true, &json!({}));
            if let Ok(resp2) = state.providers.chat_raw(&provider, &body).await {
                let mut bs2 = resp2.bytes_stream();
                let mut sse2 = crate::sse::SseParser::new();
                let stall2 = Providers::chunk_stall_for(&provider.name);
                loop {
                    let chunk = match tokio::time::timeout(stall2, bs2.next()).await {
                        Err(_elapsed) => {
                            bus.emit(OrchEvent::FailoverTriggered {
                                from: provider.name.clone(),
                                to: "aborted".into(),
                                reason: format!("follow-up mid-stream stall ({}s)", stall2.as_secs()),
                            });
                            break;
                        }
                        Ok(opt) => opt,
                    };
                    match chunk {
                        Some(Ok(bytes)) => {
                            yield Ok(bytes.to_vec());
                            for ev in sse2.push(&String::from_utf8_lossy(&bytes)) {
                                match ev {
                                    crate::sse::UpstreamEvent::Content(c) => {
                                        assistant_text.push_str(&c);
                                    }
                                    crate::sse::UpstreamEvent::Usage { prompt_tokens: p, completion_tokens: c, .. } => {
                                        if p > 0 { prompt_tokens = p; }
                                        if c > 0 { completion_tokens = c; }
                                    }
                                    _ => {}
                                }
                            }
                        }
                        Some(Err(_)) => break,
                        None => break,
                    }
                }
                for ev in sse2.finish() {
                    match ev {
                        crate::sse::UpstreamEvent::Content(c) => assistant_text.push_str(&c),
                        crate::sse::UpstreamEvent::Usage { prompt_tokens: p, completion_tokens: c, .. } => {
                            if p > 0 { prompt_tokens = p; }
                            if c > 0 { completion_tokens = c; }
                        }
                        _ => {}
                    }
                }
            }
        }

        // Step 13 (tool completion): Katana-executed tools ran this turn —
        // prove completion with the configured tests/linters before "done".
        if !active_tcs.is_empty() {
            let ws = context_engine::resolve_workspace(&state.db);
            let verify = pipeline::run_verification(&state, &ws).await;
            let failed: Vec<&pipeline::VerifyResult> =
                verify.iter().filter(|v| !v.ok).collect();
            if !failed.is_empty() {
                let note = format!(
                    "\n\n---\n[Katana autopilot] VERIFICATION FAILED after tool calls: {}. The task is NOT done — fix the failures or adjust `verify_commands`.",
                    failed
                        .iter()
                        .map(|v| format!(
                            "`{}` (exit {})",
                            v.command,
                            v.exit_code
                                .map(|c| c.to_string())
                                .unwrap_or_else(|| "?".into())
                        ))
                        .collect::<Vec<_>>()
                        .join(", ")
                );
                assistant_text.push_str(&note);
                state.bus.emit(OrchEvent::Log {
                    level: "warn".into(),
                    message: "tool-call task (stream) ended with failing verification".into(),
                });
                yield Ok(sse_chunk(&model_for_log, json!({ "content": note }), None));
            }
        }

        // Step 9: refresh the universal context after the streamed turn.
        {
            let ws = context_engine::resolve_workspace(&state.db);
            context_engine::note_handoff(
                &ws,
                &format!("{}:{}", prov_name, model_for_log),
                "await next instruction",
            );
            let _ = context_engine::refresh_context(&ws);
            bus.emit(OrchEvent::ContextUpdated {
                summary: Some("turn completed — CONTEXT.md refreshed".into()),
            });
        }
        let latency = start.elapsed().as_millis() as i64;
        if let Some(sid) = &sid {
            if !assistant_text.is_empty() {
                state.db.append_message(sid, "assistant", &assistant_text, None);
            }
        }
        state.db.log_usage(&UsageRow {
            id: 0,
            session_id: sid.clone().unwrap_or_default(),
            provider: prov_name.clone(),
            model: model_for_log.clone(),
            role: role_for_log.clone(),
            prompt_tokens,
            completion_tokens,
            cached_tokens,
            tokens_saved: 0,
            cost_usd: 0.0,
            latency_ms: latency,
            created_at: String::new(),
        });
        bus.emit(OrchEvent::RouteCompleted {
            role: role_for_log,
            provider: prov_name,
            model: model_for_log,
            tokens: prompt_tokens + completion_tokens,
            latency_ms: latency,
            cost_usd: 0.0,
            task: None,
        });
        bus.emit(OrchEvent::ExternalRequestFinished {
            source,
            ok: true,
            tokens: prompt_tokens + completion_tokens,
        });
    };

    Response::builder()
        .header(header::CONTENT_TYPE, "text/event-stream")
        .header(header::CACHE_CONTROL, "no-cache")
        .header(header::CONNECTION, "keep-alive")
        .body(Body::from_stream(stream))
        .unwrap_or_else(|_| error_response(StatusCode::INTERNAL_SERVER_ERROR, "stream build failed"))
}

/// Non-streaming response with tool-call interception loop.
async fn non_stream_response(
    state: Arc<Engine>,
    provider: ProviderRow,
    model: String,
    resp: reqwest::Response,
    session_id: Option<String>,
    role: String,
    start: Instant,
    mut msgs: Vec<Value>,
    source: String,
) -> Response {
    let status = resp.status();
    let mut value: Value = match resp.json().await {
        Ok(v) => v,
        Err(e) => return error_response(StatusCode::BAD_GATEWAY, &format!("bad json: {}", e)),
    };
    if !status.is_success() {
        let msg = value
            .pointer("/error/message")
            .and_then(|m| m.as_str())
            .unwrap_or("upstream error");
        return error_response(status, msg);
    }

    // Step 13 (tool completion): a tool-call task is not done until the
    // configured tests/linters pass — same completion oracle as the pipeline.
    let cap = max_tool_rounds(&state.db);
    let mut rounds = 0;
    let mut tool_ran = false;
    let mut last_verify: Vec<pipeline::VerifyResult> = Vec::new();
    let mut footer: Option<String> = None;
    loop {
        let has_tool_calls = value
            .pointer("/choices/0/message/tool_calls")
            .and_then(|t| t.as_array())
            .map(|a| !a.is_empty())
            .unwrap_or(false);
        if !has_tool_calls {
            if tool_ran {
                let ws = context_engine::resolve_workspace(&state.db);
                last_verify = pipeline::run_verification(&state, &ws).await;
                let failed: Vec<pipeline::VerifyResult> = last_verify
                    .iter()
                    .filter(|v| !v.ok)
                    .cloned()
                    .collect();
                if !failed.is_empty() && rounds < cap {
                    rounds += 1;
                    state.bus.emit(OrchEvent::Log {
                        level: "warn".into(),
                        message: format!(
                            "tool-call task verification FAILED — continuing (round {}/{}) so the agent fixes it",
                            rounds, cap
                        ),
                    });
                    msgs.push(json!({
                        "role": "user",
                        "content": format!(
                            "VERIFICATION FAILED after your tool calls - the workspace tests/linters do not pass. Fix the failures with your tools, then finish:\n{}",
                            failed
                                .iter()
                                .map(|v| format!("$ {}\n{}", v.command, v.output_tail))
                                .collect::<Vec<_>>()
                                .join("\n\n")
                        )
                    }));
                    let mut body = Providers::build_body(&model, Value::Array(msgs.clone()), false, &json!({}));
                    optimize::apply_cache_hints(&mut body, &provider.name, &model, session_id.as_deref());
                    match state.providers.chat(&provider, &body).await {
                        Ok(v) => {
                            value = v;
                            continue;
                        }
                        Err(e) => return error_response(StatusCode::BAD_GATEWAY, &e),
                    }
                }
            }
            break;
        }
        if rounds >= cap {
            footer = Some(format!(
                "\n\n---\n[Katana autopilot] tool loop hit the {cap}-round cap with tool calls still pending — the task may be incomplete. Raise `max_tool_rounds` or continue manually."
            ));
            state.bus.emit(OrchEvent::Log {
                level: "warn".into(),
                message: format!("tool loop hit the {cap}-round cap with pending tool calls"),
            });
            break;
        }
        rounds += 1;
        let tool_calls = value
            .pointer("/choices/0/message/tool_calls")
            .and_then(|t| t.as_array())
            .cloned()
            .unwrap_or_default();

        // External IDE tools (Cline write_to_file / execute_command / ...) are NOT
        // served by Katana's MCP hub. Forward the upstream response back to the client
        // unchanged so the IDE executes those tools. Only Katana-owned MCP calls are
        // executed internally and followed up here.
        let mut forward_client_tools = false;
        for tc in &tool_calls {
            let name = tc
                .pointer("/function/name")
                .and_then(|n| n.as_str())
                .unwrap_or("");
            if name.is_empty() || !state.mcp.serves_tool(&state.db, name).await {
                forward_client_tools = true;
                break;
            }
        }
        if forward_client_tools {
            break;
        }

        if let Some(msg) = value.pointer("/choices/0/message") {
            msgs.push(msg.clone());
        }
        let mut results = state
            .mcp
            .execute_tool_calls(
                &state.db,
                &tool_calls,
                &context_engine::resolve_workspace(&state.db),
                session_id.as_deref().unwrap_or("katana-main"),
            )
            .await;
        context_engine::offload_tool_results(
            &context_engine::resolve_workspace(&state.db),
            &mut results,
            &state.db,
            session_id.as_deref().unwrap_or("katana-main"),
            &state.bus,
        );
        // Step 9: context-mutating virtual tools refresh the UI context view.
        if tool_calls.iter().any(|tc| {
            matches!(
                tc.pointer("/function/name").and_then(|n| n.as_str()),
                Some("katana_pin_decision") | Some("katana_update_context")
            )
        }) {
            state.bus.emit(OrchEvent::ContextUpdated {
                summary: Some("CONTEXT.md updated via MCP tool".into()),
            });
        }
        msgs.extend(results);
        tool_ran = true;

        let mut body = Providers::build_body(&model, Value::Array(msgs.clone()), false, &json!({}));
        optimize::apply_cache_hints(&mut body, &provider.name, &model, session_id.as_deref());
        match state.providers.chat(&provider, &body).await {
            Ok(v) => value = v,
            Err(e) => return error_response(StatusCode::BAD_GATEWAY, &e),
        }
    }

    // Step 13: unresolved verification failures must be visible, never silent.
    if footer.is_none() && !last_verify.is_empty() {
        let failed: Vec<&pipeline::VerifyResult> =
            last_verify.iter().filter(|v| !v.ok).collect();
        if !failed.is_empty() {
            footer = Some(format!(
                "\n\n---\n[Katana autopilot] VERIFICATION FAILED after {} tool round(s): {}. The task is NOT done — fix the failures or adjust `verify_commands`.",
                rounds,
                failed
                    .iter()
                    .map(|v| format!(
                        "`{}` (exit {})",
                        v.command,
                        v.exit_code
                            .map(|c| c.to_string())
                            .unwrap_or_else(|| "?".into())
                    ))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
            state.bus.emit(OrchEvent::Log {
                level: "warn".into(),
                message: "tool-call task ended with failing verification — reported to the caller"
                    .into(),
            });
        }
    }
    if let Some(f) = footer {
        if let Some(c) = value.pointer_mut("/choices/0/message/content") {
            let existing = c.as_str().unwrap_or("").to_string();
            *c = json!(format!("{existing}{f}"));
        }
    }

    let latency = start.elapsed().as_millis() as i64;
    let prompt_tokens = value.pointer("/usage/prompt_tokens").and_then(|t| t.as_i64()).unwrap_or(0);
    let completion_tokens = value.pointer("/usage/completion_tokens").and_then(|t| t.as_i64()).unwrap_or(0);
    let cached_tokens = value.pointer("/usage/prompt_tokens_details/cached_tokens").and_then(|t| t.as_i64()).unwrap_or(0);

    if let Some(sid) = &session_id {
        if let Some(text) = value.pointer("/choices/0/message/content").and_then(|c| c.as_str()) {
            if !text.is_empty() {
                state.db.append_message(sid, "assistant", text, None);
            }
        }
    }
    let cost_usd = value.get("cost").and_then(|c| c.as_f64()).unwrap_or(0.0);
    let role_cached = role.clone();
    let logged_model = value.get("model").and_then(|m| m.as_str()).unwrap_or(&model).to_string();
    state.db.log_usage(&UsageRow {
        id: 0,
        session_id: session_id.clone().unwrap_or_default(),
        provider: provider.name.clone(),
        model: logged_model.clone(),
        role: role.clone(),
        prompt_tokens,
        completion_tokens,
        cached_tokens,
        tokens_saved: 0,
        cost_usd,
        latency_ms: latency,
        created_at: String::new(),
    });
    // Step 9: refresh the universal context after the turn (handoff attribution).
    {
        let ws = context_engine::resolve_workspace(&state.db);
        context_engine::note_handoff(
            &ws,
            &format!("{}:{}", provider.name, logged_model),
            "await next instruction",
        );
        let _ = context_engine::refresh_context(&ws);
        state.bus.emit(OrchEvent::ContextUpdated {
            summary: Some("turn completed — CONTEXT.md refreshed".into()),
        });
    }
    state.bus.emit(OrchEvent::RouteCompleted {
        role,
        provider: provider.name,
        model: logged_model,
        tokens: prompt_tokens + completion_tokens,
        latency_ms: latency,
        cost_usd,
        task: None,
    });
    state.bus.emit(OrchEvent::ExternalRequestFinished {
        source,
        ok: true,
        tokens: prompt_tokens + completion_tokens,
    });

    // Step 12: store the response in the SimHash semantic cache (15-min TTL).
    if let Some(text) = value.pointer("/choices/0/message/content").and_then(|c| c.as_str()) {
        if !text.is_empty() {
            let sim = crate::context_engine::simhash64(&optimize::flatten_text(&msgs));
            let merkle = workspace_merkle(&state);
            state.db.cache_put(&role_cached, &model, &merkle, sim as i64, text);
        }
    }

    Json(value).into_response()
}

async fn list_models(State(state): State<Arc<Engine>>) -> Response {
    let mut all = Vec::new();
    for p in state.db.list_providers() {
        if !p.enabled || p.name == "exa" {
            continue;
        }
        if let Ok(models) = state.providers.list_models(&p).await {
            for m in models {
                all.push(json!({ "id": format!("{}!{}", p.name, m), "owned_by": p.name, "object": "model" }));
            }
        }
    }
    // Step 12: every saved crew is a selectable model slug (katana-swarm1, ...).
    for c in state.db.list_crews() {
        let slug = crew_slug(&c.name);
        all.push(json!({ "id": slug, "owned_by": "katana-crew", "object": "model" }));
        if c.name != slug {
            all.push(json!({ "id": c.name, "owned_by": "katana-crew", "object": "model" }));
        }
    }
    Json(json!({ "object": "list", "data": all })).into_response()
}

async fn health(State(state): State<Arc<Engine>>) -> Response {
    let strata = state.db.provider_by_name("strata");
    let connected = match strata {
        Some(p) => state.providers.health(&p).await,
        None => false,
    };
    Json(json!({ "strata": connected, "status": if connected { "ok" } else { "degraded" } }))
        .into_response()
}

async fn session_status(State(state): State<Arc<Engine>>) -> Response {
    Json(compute_session_status(&state).await).into_response()
}

async fn list_providers(State(state): State<Arc<Engine>>) -> Response {
    Json(json!({ "providers": state.db.list_providers() })).into_response()
}

async fn list_crews(State(state): State<Arc<Engine>>) -> Response {
    Json(json!({ "crews": state.db.list_crews() })).into_response()
}

// ================= Live WebSocket event stream =================

async fn ws_handler(ws: WebSocketUpgrade, State(state): State<Arc<Engine>>) -> Response {
    ws.on_upgrade(move |socket| handle_socket(socket, state))
}

async fn handle_socket(mut socket: WebSocket, state: Arc<Engine>) {
    let mut rx = state.bus.subscribe();
    loop {
        tokio::select! {
            ev = rx.recv() => {
                match ev {
                    Ok(event) => {
                        if let Ok(txt) = serde_json::to_string(&event) {
                            if socket.send(Message::Text(txt.into())).await.is_err() {
                                break;
                            }
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                }
            }
            msg = socket.recv() => {
                match msg {
                    Some(Ok(_)) => {}
                    _ => break,
                }
            }
        }
    }
}

// ================= Provider & MCP vault =================

async fn api_providers_get(State(state): State<Arc<Engine>>) -> Response {
    Json(json!({ "providers": state.db.list_providers() })).into_response()
}

async fn api_providers_post(State(state): State<Arc<Engine>>, Json(body): Json<Value>) -> Response {
    let name = body.get("name").and_then(|n| n.as_str()).unwrap_or("").to_string();
    let base_url = body.get("base_url").and_then(|n| n.as_str()).unwrap_or("").to_string();
    let api_key = body.get("api_key").and_then(|n| n.as_str()).unwrap_or("").to_string();
    let enabled = body.get("enabled").and_then(|n| n.as_bool()).unwrap_or(true);
    if name.is_empty() || base_url.is_empty() {
        return error_response(StatusCode::BAD_REQUEST, "name and base_url required");
    }
    match state.db.upsert_provider(&name, &base_url, &api_key, enabled) {
        Ok(_) => {
            state.bus.emit(OrchEvent::ProvidersUpdated {
                summary: Some(format!("Provider {} saved.", name)),
            });
            Json(json!({ "ok": true })).into_response()
        }
        Err(e) => error_response(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    }
}

async fn api_provider_delete(State(state): State<Arc<Engine>>, Path(id): Path<i64>) -> Response {
    state.db.delete_provider(id);
    state.bus.emit(OrchEvent::ProvidersUpdated {
        summary: Some("Provider removed.".into()),
    });
    Json(json!({ "ok": true })).into_response()
}

async fn api_discover(State(state): State<Arc<Engine>>, Path(name): Path<String>) -> Response {
    match state.db.provider_by_name(&name) {
        Some(p) => match state.providers.list_models(&p).await {
            Ok(models) => Json(json!({ "provider": name, "models": models })).into_response(),
            Err(e) => error_response(StatusCode::BAD_GATEWAY, &e),
        },
        None => error_response(StatusCode::NOT_FOUND, "provider not found"),
    }
}

async fn api_roster_get(State(state): State<Arc<Engine>>) -> Response {
    Json(json!({ "roster": state.db.all_roster() })).into_response()
}

async fn api_roster_post(State(state): State<Arc<Engine>>, Json(body): Json<Value>) -> Response {
    if let Some(id) = body.get("id").and_then(|i| i.as_i64()) {
        if let Some(enabled) = body.get("enabled").and_then(|e| e.as_bool()) {
            state.db.set_roster_enabled(id, enabled);
        }
        if let Some(role) = body.get("role_tag").and_then(|r| r.as_str()) {
            state.db.set_roster_role(id, role);
        }
        state.bus.emit(OrchEvent::ProvidersUpdated {
            summary: Some("Roster updated.".into()),
        });
        return Json(json!({ "ok": true })).into_response();
    }
    let provider_id = body.get("provider_id").and_then(|p| p.as_i64()).unwrap_or(0);
    let slug = body.get("model_slug").and_then(|s| s.as_str()).unwrap_or("").to_string();
    let role = body.get("role_tag").and_then(|r| r.as_str()).unwrap_or("swarm").to_string();
    if provider_id == 0 || slug.is_empty() {
        return error_response(StatusCode::BAD_REQUEST, "provider_id and model_slug required");
    }
    match state.db.add_roster_model(provider_id, &slug, &role) {
        Ok(_) => {
            state.bus.emit(OrchEvent::ProvidersUpdated {
                summary: Some(format!("Added {} to {} roster.", slug, role)),
            });
            Json(json!({ "ok": true })).into_response()
        }
        Err(e) => error_response(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    }
}

async fn api_mcps_get(State(state): State<Arc<Engine>>) -> Response {
    Json(json!({ "mcps": state.db.list_mcp() })).into_response()
}

async fn api_mcps_post(State(state): State<Arc<Engine>>, Json(body): Json<Value>) -> Response {
    let name = body.get("name").and_then(|n| n.as_str()).unwrap_or("").to_string();
    let transport = body.get("transport").and_then(|n| n.as_str()).unwrap_or("stdio").to_string();
    let command_or_url = body.get("command_or_url").and_then(|n| n.as_str()).unwrap_or("").to_string();
    let args_json = body.get("args").map(|a| a.to_string()).unwrap_or_else(|| "[]".into());
    let allowed = body.get("allowed_roles").map(|a| a.to_string()).unwrap_or_else(|| "[]".into());
    let enabled = body.get("enabled").and_then(|n| n.as_bool()).unwrap_or(true);
    if name.is_empty() {
        return error_response(StatusCode::BAD_REQUEST, "name required");
    }
    match state.db.add_mcp(&name, &transport, &command_or_url, &args_json, &allowed, enabled) {
        Ok(_) => Json(json!({ "ok": true })).into_response(),
        Err(e) => error_response(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    }
}

async fn api_mcp_delete(State(state): State<Arc<Engine>>, Path(id): Path<i64>) -> Response {
    state.db.delete_mcp(id);
    Json(json!({ "ok": true })).into_response()
}

async fn api_mcp_tools(State(state): State<Arc<Engine>>, Path(id): Path<i64>) -> Response {
    let rows = state.db.list_mcp();
    if let Some(row) = rows.iter().find(|r| r.id == id) {
        let tools = state.mcp.list_tools(row).await;
        return Json(json!({
            "tools": tools.iter().map(|t| json!({ "name": t.name, "description": t.description, "server": t.server })).collect::<Vec<_>>()
        }))
        .into_response();
    }
    error_response(StatusCode::NOT_FOUND, "mcp server not found")
}

// ================= Crews =================

async fn api_control(State(state): State<Arc<Engine>>, Json(body): Json<Value>) -> Response {
    let text = body
        .get("text")
        .and_then(|t| t.as_str())
        .or_else(|| body.get("command").and_then(|t| t.as_str()))
        .unwrap_or("")
        .to_string();
    if text.trim().is_empty() {
        return error_response(StatusCode::BAD_REQUEST, "text required");
    }
    let outcome = control::handle(&state, &text).await;
    Json(outcome.to_json()).into_response()
}

// ================= Headless monitor settings =================

fn default_monitor_local_model(state: &Engine) -> String {
    let strata_id = state.db.provider_by_name("strata").map(|p| p.id);
    state
        .db
        .roster_for_role("swarm")
        .iter()
        .find(|r| Some(r.provider_id) == strata_id)
        .map(|r| r.model_slug.clone())
        .or_else(|| std::env::var("STRATA_MODEL").ok())
        .unwrap_or_else(|| "qwen4-35b-a3b-ud-iq4_xs".into())
}

fn monitor_settings_value(state: &Engine) -> Value {
    let port = state
        .db
        .get_setting("monitor_port")
        .and_then(|v| v.trim().parse::<u16>().ok())
        .unwrap_or(8787);
    let local_model = state
        .db
        .get_setting("monitor_local_model")
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| default_monitor_local_model(state));
    let cloud_model = state
        .db
        .get_setting("monitor_cloud_model")
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "google/gemini-2.5-flash".into());
    let launch_strata = state
        .db
        .get_setting("monitor_launch_strata")
        .map(|v| v == "true" || v == "1")
        .unwrap_or(false);
    json!({
        "port": port,
        "local_model": local_model,
        "cloud_model": cloud_model,
        "launch_strata": launch_strata,
        "endpoint": format!("http://127.0.0.1:{}/v1", port)
    })
}

async fn api_monitor_get(State(state): State<Arc<Engine>>) -> Response {
    Json(json!({ "settings": monitor_settings_value(&state) })).into_response()
}

async fn api_monitor_post(State(state): State<Arc<Engine>>, Json(body): Json<Value>) -> Response {
    if let Some(port_val) = body.get("port") {
        let port = port_val
            .as_u64()
            .or_else(|| port_val.as_str().and_then(|s| s.trim().parse::<u64>().ok()));
        match port {
            Some(p) if p > 0 && p <= 65535 => {
                state.db.set_setting("monitor_port", &p.to_string());
            }
            _ => return error_response(StatusCode::BAD_REQUEST, "port must be 1..65535"),
        }
    }
    if let Some(local) = body.get("local_model").and_then(|v| v.as_str()) {
        state.db.set_setting("monitor_local_model", local.trim());
    }
    if let Some(cloud) = body.get("cloud_model").and_then(|v| v.as_str()) {
        state.db.set_setting("monitor_cloud_model", cloud.trim());
    }
    if let Some(launch) = body.get("launch_strata").and_then(|v| v.as_bool()) {
        state
            .db
            .set_setting("monitor_launch_strata", if launch { "true" } else { "false" });
    }

    let settings = monitor_settings_value(&state);
    let summary = format!(
        "Monitor settings saved (port {}, local {}, cloud {}).",
        settings["port"], settings["local_model"], settings["cloud_model"]
    );
    state.bus.emit(OrchEvent::ConfigUpdated {
        key: "monitor_settings".into(),
        value: settings.clone(),
        summary: Some(summary),
    });
    Json(json!({ "ok": true, "settings": settings })).into_response()
}

async fn api_crews_get(State(state): State<Arc<Engine>>) -> Response {
    Json(json!({ "crews": state.db.list_crews() })).into_response()
}

async fn api_crews_post(State(state): State<Arc<Engine>>, Json(body): Json<Value>) -> Response {
    let name = body.get("name").and_then(|n| n.as_str()).unwrap_or("").to_string();
    let graph = body.get("graph").cloned().unwrap_or(json!({"nodes":[],"edges":[]}));
    if name.is_empty() {
        return error_response(StatusCode::BAD_REQUEST, "name required");
    }
    state.db.upsert_crew(&name, &graph.to_string());
    state.bus.emit(OrchEvent::CrewGraphUpdated {
        crew: name.clone(),
        graph: graph.clone(),
        summary: Some(format!("Crew {} saved.", name)),
    });
    Json(json!({ "ok": true })).into_response()
}

async fn api_crew_import(State(state): State<Arc<Engine>>, Json(body): Json<Value>) -> Response {
    let name = body.get("name").and_then(|n| n.as_str()).unwrap_or("Imported Crew").to_string();
    let graph = if body.get("nodes").is_some() {
        body.clone()
    } else {
        body.get("graph").cloned().unwrap_or(json!({"nodes":[],"edges":[]}))
    };
    state.db.upsert_crew(&name, &graph.to_string());
    state.bus.emit(OrchEvent::CrewGraphUpdated {
        crew: name.clone(),
        graph: graph.clone(),
        summary: Some(format!("Crew {} imported.", name)),
    });
    Json(json!({ "ok": true, "name": name })).into_response()
}

// ================= Pipeline =================

async fn api_pipeline_run(State(state): State<Arc<Engine>>, Json(body): Json<Value>) -> Response {
    let task = body.get("task").and_then(|t| t.as_str()).unwrap_or("").to_string();
    // Step 9: workers see the freshest universal context from turn one.
    {
        let ws = context_engine::resolve_workspace(&state.db);
        let _ = context_engine::refresh_context(&ws);
    }
    let crew = body.get("crew").and_then(|c| c.as_str()).map(String::from);
    if task.is_empty() {
        return error_response(StatusCode::BAD_REQUEST, "task required");
    }
    let eng = state.clone();
    let crew_name = crew.unwrap_or_else(|| "Hybrid Architect + Local Strata Swarm".into());
    let graph_value = eng
        .db
        .crew_by_name(&crew_name)
        .map(|c| serde_json::from_str::<Value>(&c.graph_json).unwrap_or(json!({"nodes":[],"edges":[]})))
        .unwrap_or(json!({"nodes":[],"edges":[]}));
    let graph = pipeline::PipelineGraph::from_value(&graph_value);
    let sid = eng.current_session.lock().await.clone();
    eng.pipeline.lock().await.last_task = Some(task.clone());
    tokio::spawn(async move {
        let _ = pipeline::run_pipeline(eng, graph, task, sid).await;
    });
    Json(json!({ "started": true })).into_response()
}

async fn api_pipeline_resume(
    State(state): State<Arc<Engine>>,
    Path(node_id): Path<String>,
    Json(body): Json<Value>,
) -> Response {
    let sid = state.current_session.lock().await.clone();
    let blueprint = body
        .get("blueprint")
        .cloned()
        .or_else(|| body.get("edited").cloned());
    // Persist the edited blueprint into the session board + settings.
    if let Some(bp) = &blueprint {
        let bp_str = if let Some(s) = bp.as_str() {
            s.to_string()
        } else {
            bp.to_string()
        };
        state.db.add_board_task(&sid, Some(node_id.as_str()), "Blueprint (edited)", "architect", "done");
        state.db.set_setting("last_blueprint", &bp_str);
    }
    let mut ctrl = state.pipeline.lock().await;
    match ctrl.resume_tx.take() {
        Some(tx) => {
            let payload = blueprint.unwrap_or_else(|| ctrl.blueprint.clone().unwrap_or(json!({})));
            let _ = tx.send(payload);
            Json(json!({ "resumed": true })).into_response()
        }
        None => error_response(StatusCode::CONFLICT, "no active breakpoint"),
    }
}

async fn api_pipeline_rerun(State(state): State<Arc<Engine>>, Path(node_id): Path<String>) -> Response {
    let (task, blueprint) = {
        let ctrl = state.pipeline.lock().await;
        (
            ctrl.last_task.clone().unwrap_or_default(),
            ctrl.last_blueprint.clone().unwrap_or_default(),
        )
    };
    let eng = state.clone();
    let graph_value = eng
        .db
        .crew_by_name("Hybrid Architect + Local Strata Swarm")
        .map(|c| serde_json::from_str::<Value>(&c.graph_json).unwrap_or(json!({"nodes":[],"edges":[]})))
        .unwrap_or(json!({"nodes":[],"edges":[]}));
    let graph = pipeline::PipelineGraph::from_value(&graph_value);
    let node_for_resp = node_id.clone();
    tokio::spawn(async move {
        let _ = pipeline::rerun_node(eng, graph, &node_id, &task, &blueprint).await;
    });
    Json(json!({ "rerun": true, "node": node_for_resp })).into_response()
}

async fn api_pipeline_status(State(state): State<Arc<Engine>>) -> Response {
    let ctrl = state.pipeline.lock().await;
    Json(json!({
        "running": ctrl.running,
        "paused_at": ctrl.paused_at,
        "max_rounds": ctrl.max_rounds
    }))
    .into_response()
}

async fn api_board_get(State(state): State<Arc<Engine>>) -> Response {
    let sid = state.current_session.lock().await.clone();
    let tasks = state.db.list_board(&sid);
    let proposed = state.db.list_proposed_files(&sid);
    Json(json!({
        "session_id": sid,
        "tasks": tasks,
        "proposed_files": proposed.iter().map(|(id, path, _c, node, _bs, _snap)| json!({ "id": id, "path": path, "node_id": node })).collect::<Vec<_>>()
    }))
    .into_response()
}

// ================= Pi RPC bridge endpoints (Step 3) =================

/// POST /pi/prompt — run a prompt through the Pi coding agent.
/// Body: `{ "prompt": "...", "scope": ["pi-acceptance"], "session": "optional-id" }`
async fn api_pi_prompt(State(state): State<Arc<Engine>>, Json(body): Json<Value>) -> Response {
    let prompt = body
        .get("prompt")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if prompt.is_empty() {
        return error_response(StatusCode::BAD_REQUEST, "prompt is required");
    }
    let scope = body
        .get("scope")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|s| s.as_str())
                .collect::<Vec<_>>()
                .join(",")
        })
        .unwrap_or_default();
    let session = body
        .get("session")
        .and_then(|v| v.as_str())
        .map(String::from);

    let bus = state.bus.clone();
    let result = crate::pi_bridge::bridge()
        .run_prompt(&scope, session.as_deref(), &prompt, &mut |ev| {
            crate::pi_bridge::relay_to_bus(&bus, "pi", &ev);
        })
        .await;

    match result {
        Ok(r) => {
            state.bus.emit(OrchEvent::ExternalRequestFinished {
                source: "pi".into(),
                ok: true,
                tokens: optimize::estimate_tokens(&r.reply) as i64,
            });
            Json(json!({
                "ok": true,
                "reply": r.reply,
                "files": r.files,
                "session_id": r.session_id
            }))
            .into_response()
        }
        Err(e) => {
            state.bus.emit(OrchEvent::ExternalRequestFinished {
                source: "pi".into(),
                ok: false,
                tokens: 0,
            });
            error_response(StatusCode::BAD_GATEWAY, &format!("pi bridge failed: {e}"))
        }
    }
}

/// POST /pi/abort — abort the in-flight Pi run.
async fn api_pi_abort(State(state): State<Arc<Engine>>) -> Response {
    crate::pi_bridge::bridge().abort().await;
    state.bus.emit(OrchEvent::Log {
        level: "pi".into(),
        message: "abort requested".into(),
    });
    Json(json!({ "ok": true })).into_response()
}

/// GET /pi/sessions — list Pi sessions for this workspace.
async fn api_pi_sessions(State(_state): State<Arc<Engine>>) -> Response {
    Json(json!({ "sessions": crate::pi_bridge::list_sessions() })).into_response()
}

#[cfg(test)]
mod routing_tests {
    use super::*;

    #[test]
    fn plain_edit_prompt_is_edit_intent() {
        assert!(is_edit_intent("Create the folder zz with hello.txt"));
        assert!(is_edit_intent("add a file notes.md"));
        assert!(is_edit_intent("write iskatanaworking/notes.md"));
    }

    #[test]
    fn non_edit_prompt_is_not_edit_intent() {
        assert!(!is_edit_intent("what is rust?"));
        assert!(!is_edit_intent("explain how the gateway works"));
    }

    #[test]
    fn auto_model_routes_plain_edit_into_pipeline() {
        assert!(should_orchestrate("auto", "add a file notes.md", false));
        // A non-edit question stays on the flat path.
        assert!(!should_orchestrate("auto", "what is rust?", false));
    }
}

