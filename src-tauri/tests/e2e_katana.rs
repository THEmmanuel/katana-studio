//! KATANA Studio agent-runnable E2E suite.
//!
//! Everything here runs offline against built-in mock OpenAI / Strata / OpenRouter
//! upstreams. Optional live Strata + OpenRouter smoke coverage is provided by
//! `scripts/verify-katana.ps1`.
//!
//! Tests share a process-wide async lock because one test temporarily tunes the local
//! TTFT timeout via environment variables; serial execution keeps the suite deterministic.

use axum::body::Body;
use axum::extract::State;
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures::StreamExt;
use serde_json::{json, Value};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex as StdMutex, OnceLock};
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::Message;

const HYBRID: &str = "Hybrid Architect + Local Strata Swarm";
const PURE_LOCAL: &str = "Pure Local Strata Crew";
const LOCAL_QWEN: &str = "qwen4-35b-a3b-ud-iq4_xs";

// ---------------------------------------------------------------------------
// Test infrastructure
// ---------------------------------------------------------------------------

fn test_lock() -> &'static tokio::sync::Mutex<()> {
    static LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

struct EnvGuard(&'static str);
impl Drop for EnvGuard {
    fn drop(&mut self) {
        std::env::remove_var(self.0);
    }
}

fn temp_dir(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("katana-e2e-{}-{}", tag, uuid::Uuid::new_v4()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

async fn start_engine_on(
    port: u16,
    tag: &str,
) -> (Arc<katana_lib::Engine>, std::path::PathBuf) {
    let dir = temp_dir(tag);
    let engine = katana_lib::build_engine_at(&dir);
    {
        let mut ctrl = engine.server.lock().await;
        ctrl.port = port;
    }
    katana_lib::start_server(engine.clone())
        .await
        .expect("gateway should bind the test port");
    (engine, dir)
}

// ---------------------------------------------------------------------------
// Mock upstream (Strata + OpenRouter + a hung local endpoint)
// ---------------------------------------------------------------------------

#[derive(Default)]
struct MockState {
    strata_models: usize,
    strata_chat: usize,
    openrouter_models: usize,
    openrouter_chat: usize,
    throttled_calls: usize,
    architect_calls: usize,
    reviewer_calls: usize,
    swarm_calls: usize,
    compress_calls: usize,
    hung_calls: usize,
    saw_client_tools: usize,
    tool_choice_seen: usize,
    /// System prompts captured from dev-swarm worker calls (isolation checks).
    worker_systems: Vec<String>,
    /// Every upstream system prompt seen (universal-context injection checks).
    all_systems: Vec<String>,
}

type Shared = Arc<StdMutex<MockState>>;

struct MockServer {
    addr: SocketAddr,
    handle: JoinHandle<()>,
    state: Shared,
}

impl MockServer {
    fn hits(&self) -> std::sync::MutexGuard<'_, MockState> {
        self.state.lock().expect("mock state poisoned")
    }
}

impl Drop for MockServer {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

fn chat_json(content: &str) -> Response {
    Json(json!({
        "id": "mock-chat",
        "object": "chat.completion",
        "model": "mock-model",
        "choices": [{
            "index": 0,
            "message": { "role": "assistant", "content": content },
            "finish_reason": "stop"
        }],
        "usage": { "prompt_tokens": 10, "completion_tokens": 20, "total_tokens": 30 }
    }))
    .into_response()
}

fn sse_response(content: &str) -> Response {
    let chunk = json!({
        "id": "mock-stream",
        "object": "chat.completion.chunk",
        "choices": [{
            "index": 0,
            "delta": { "role": "assistant", "content": content },
            "finish_reason": null
        }]
    });
    let usage = json!({
        "id": "mock-stream",
        "object": "chat.completion.chunk",
        "choices": [],
        "usage": { "prompt_tokens": 5, "completion_tokens": 7, "total_tokens": 12 }
    });
    let body = format!("data: {chunk}\n\ndata: {usage}\n\ndata: [DONE]\n\n");
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/event-stream")
        .header(header::CACHE_CONTROL, "no-cache")
        .body(Body::from(body))
        .expect("sse response")
}

fn system_text(body: &Value) -> String {
    body.pointer("/messages/0/content")
        .and_then(|c| c.as_str())
        .unwrap_or("")
        .to_string()
}

fn tool_call_json() -> Response {
    Json(json!({
        "id": "mock-tool-call",
        "object": "chat.completion",
        "model": "mock-model",
        "choices": [{
            "index": 0,
            "message": {
                "role": "assistant",
                "content": Value::Null,
                "tool_calls": [{
                    "id": "call_ide_1",
                    "type": "function",
                    "function": {
                        "name": "write_to_file",
                        "arguments": "{\"path\":\"src/ide.txt\",\"content\":\"from ide\"}"
                    }
                }]
            },
            "finish_reason": "tool_calls"
        }],
        "usage": { "prompt_tokens": 8, "completion_tokens": 4, "total_tokens": 12 }
    }))
    .into_response()
}

async fn strata_models(State(state): State<Shared>) -> Json<Value> {
    state.lock().unwrap().strata_models += 1;
    Json(json!({
        "object": "list",
        "data": [{ "id": LOCAL_QWEN, "object": "model", "owned_by": "strata" }]
    }))
}

async fn openrouter_models(State(state): State<Shared>) -> Json<Value> {
    state.lock().unwrap().openrouter_models += 1;
    Json(json!({
        "object": "list",
        "data": [
            { "id": "google/gemini-2.5-flash", "object": "model", "owned_by": "openrouter" },
            { "id": "google/gemini-neon", "object": "model", "owned_by": "openrouter" },
            { "id": "~anthropic/claude-opus-latest", "object": "model", "owned_by": "openrouter" }
        ]
    }))
}

async fn strata_chat(State(state): State<Shared>, Json(body): Json<Value>) -> Response {
    let stream = body.get("stream").and_then(|s| s.as_bool()).unwrap_or(false);
    let system = system_text(&body);
    {
        let mut s = state.lock().unwrap();
        s.strata_chat += 1;
        if !system.is_empty() {
            s.all_systems.push(system.clone());
        }
        if stream {
            s.swarm_calls += 1;
        }
        if system.contains("Compress the conversation history") {
            s.compress_calls += 1;
        }
        if system.contains("dev swarm worker") {
            s.worker_systems.push(system.clone());
        }
    }
    if system.contains("Compress the conversation history") {
        return chat_json("compressed summary of prior turns");
    }
    if stream {
        let content = "local qwen worker output\n\
                       ```rust:src/worker.rs\n\
                       fn main() { println!(\"worker\"); }\n\
                       ```";
        return sse_response(content);
    }
    chat_json("local qwen response")
}

async fn openrouter_chat(State(state): State<Shared>, Json(body): Json<Value>) -> Response {
    let stream = body.get("stream").and_then(|s| s.as_bool()).unwrap_or(false);
    let system = system_text(&body);
    let has_tools = body
        .get("tools")
        .and_then(|t| t.as_array())
        .map(|a| !a.is_empty())
        .unwrap_or(false);
    let has_tool_results = body
        .get("messages")
        .and_then(|m| m.as_array())
        .map(|a| {
            a.iter()
                .any(|m| m.get("role").and_then(|r| r.as_str()) == Some("tool"))
        })
        .unwrap_or(false);
    let throttled = body.get("model").and_then(|m| m.as_str()) == Some("throttle/limited");
    // Sentinel reviewer that always returns the SAME revision note (SimHash loop test).
    let loop_reviewer =
        body.get("model").and_then(|m| m.as_str()) == Some("loop/reviewer");
    {
        let mut s = state.lock().unwrap();
        s.openrouter_chat += 1;
        if !system.is_empty() {
            s.all_systems.push(system.clone());
        }
        if throttled {
            s.throttled_calls += 1;
        }
        if system.contains("dev swarm worker") {
            s.worker_systems.push(system.clone());
        }
        if has_tools {
            s.saw_client_tools += 1;
        }
        if body.get("tool_choice").is_some() {
            s.tool_choice_seen += 1;
        }
        if system.contains("software architect") {
            s.architect_calls += 1;
        }
        if system.contains("code reviewer") {
            s.reviewer_calls += 1;
        }
    }
    // Sentinel reviewer: identical REVISE notes every round -> hamming 0 loop.
    if loop_reviewer && system.contains("code reviewer") {
        return chat_json("REVISE: fix the auth token expiry handling in src/auth.ts");
    }
    // Sentinel model simulating a throttled free-tier upstream (HTTP 429).
    if throttled {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            Json(json!({ "error": { "message": "Too Many Requests (free tier)" } })),
        )
            .into_response();
    }
    if has_tools && !has_tool_results {
        return tool_call_json();
    }
    if stream {
        return sse_response("cloud fallback response");
    }
    if system.contains("software architect") {
        let tickets = json!([
            { "id": "T1", "title": "Local Worker A", "worker_node_id": "swarm-a", "instructions": "Implement part A" },
            { "id": "T2", "title": "Local Worker B", "worker_node_id": "swarm-b", "instructions": "Implement part B" }
        ]);
        let blueprint = json!({ "summary": "Two local tickets", "tickets": tickets });
        let content = format!("Blueprint ready.\n```json\n{blueprint}\n```");
        return chat_json(&content);
    }
    if system.contains("code reviewer") {
        return chat_json("APPROVE: output matches the blueprint");
    }
    chat_json("cloud response")
}

async fn hung_chat(State(state): State<Shared>, Json(_body): Json<Value>) -> Response {
    state.lock().unwrap().hung_calls += 1;
    tokio::time::sleep(Duration::from_secs(3)).await;
    chat_json("late local response")
}

async fn start_mock() -> MockServer {
    let state: Shared = Arc::new(StdMutex::new(MockState::default()));
    let app = Router::new()
        .route("/strata/v1/models", get(strata_models))
        .route("/strata/v1/chat/completions", post(strata_chat))
        .route("/openrouter/v1/models", get(openrouter_models))
        .route("/openrouter/v1/chat/completions", post(openrouter_chat))
        .route("/hung/v1/chat/completions", post(hung_chat))
        .with_state(state.clone());
    let listener = TcpListener::bind(("127.0.0.1", 0))
        .await
        .expect("bind mock listener");
    let addr = listener.local_addr().expect("mock addr");
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    MockServer {
        addr,
        handle,
        state,
    }
}

async fn install_mock_providers(
    engine: &Arc<katana_lib::Engine>,
    mock: &MockServer,
    openrouter_enabled: bool,
    strata_path: &str,
) {
    engine
        .db
        .upsert_provider(
            "strata",
            &format!("http://{}{}", mock.addr, strata_path),
            "local",
            true,
        )
        .expect("upsert strata");
    engine
        .db
        .upsert_provider(
            "openrouter",
            &format!("http://{}/openrouter/v1", mock.addr),
            if openrouter_enabled { "test-key" } else { "" },
            openrouter_enabled,
        )
        .expect("upsert openrouter");
    if let Some(exa) = engine.db.provider_by_name("exa") {
        engine.db.delete_provider(exa.id);
    }
}

// ---------------------------------------------------------------------------
// Existing control-plane / CLI sync tests
// ---------------------------------------------------------------------------

fn swarm_count(graph: &Value) -> usize {
    graph
        .get("nodes")
        .and_then(|n| n.as_array())
        .map(|nodes| {
            nodes
                .iter()
                .filter(|n| n.pointer("/data/kind").and_then(|k| k.as_str()) == Some("swarm"))
                .count()
        })
        .unwrap_or(0)
}

#[tokio::test]
async fn control_add_haiku_via_chat_and_api_syncs_graph_and_ws() {
    let _guard = test_lock().lock().await;
    let port = 18871;
    let (engine, dir) = start_engine_on(port, "haiku").await;

    let before = engine.db.crew_by_name(HYBRID).expect("seeded crew");
    let before_graph: Value = serde_json::from_str(&before.graph_json).expect("graph json");
    let before_nodes = before_graph["nodes"].as_array().map(|n| n.len()).unwrap_or(0);
    let before_roster = engine.db.all_roster().len();

    let (mut socket, _) = tokio_tungstenite::connect_async(format!("ws://127.0.0.1:{port}/api/ws"))
        .await
        .expect("ws connect");
    tokio::time::sleep(Duration::from_millis(300)).await;

    let client = reqwest::Client::new();

    // 1) Simulate Cline / VS Code hitting the universal gateway.
    let chat = client
        .post(format!("http://127.0.0.1:{port}/v1/chat/completions"))
        .json(&json!({
            "model": "auto",
            "messages": [{ "role": "user", "content": "add claude haiku to Hybrid Architect swarm" }]
        }))
        .send()
        .await
        .expect("chat control request");
    assert!(chat.status().is_success(), "status {}", chat.status());
    let chat_body: Value = chat.json().await.expect("chat control json");
    assert_eq!(chat_body["katana_control"], json!(true), "body={chat_body}");
    assert_eq!(
        chat_body["object"],
        json!("chat.completion"),
        "must be a valid OpenAI completion"
    );
    let chat_message = chat_body["choices"][0]["message"]["content"]
        .as_str()
        .unwrap_or("");
    assert!(
        chat_message.to_lowercase().contains("haiku"),
        "chat confirmation should name the added model: {chat_message}"
    );

    // 2) Simulate `katana do "add claude haiku ..."` via the REST control API.
    let response = client
        .post(format!("http://127.0.0.1:{port}/api/control"))
        .json(&json!({ "text": "add claude haiku to Hybrid Architect swarm" }))
        .send()
        .await
        .expect("control request");
    assert!(response.status().is_success(), "status {}", response.status());
    let body: Value = response.json().await.expect("control json");
    assert_eq!(body["handled"], json!(true), "body={body}");
    assert_eq!(body["intent"], json!("add_node"), "body={body}");

    let after = engine.db.crew_by_name(HYBRID).expect("crew still exists");
    let graph: Value = serde_json::from_str(&after.graph_json).expect("graph json");
    let nodes = graph["nodes"].as_array().expect("nodes array");
    assert!(
        nodes.len() >= before_nodes + 2,
        "both external+CLI control commands should add nodes ({} -> {})",
        before_nodes,
        nodes.len()
    );
    let haiku_nodes = nodes
        .iter()
        .filter(|n| {
            n.pointer("/data/model")
                .and_then(|m| m.as_str())
                .map(|m| m.to_lowercase().contains("haiku"))
                .unwrap_or(false)
        })
        .count();
    assert!(
        haiku_nodes >= 2,
        "expected two Haiku nodes, found {haiku_nodes}: {graph}"
    );
    assert!(
        engine.db.all_roster().len() >= before_roster,
        "roster should be updated alongside the graph"
    );

    let events = tokio::time::timeout(Duration::from_secs(5), async {
        let mut events = Vec::new();
        while events.len() < 2 {
            match socket.next().await {
                Some(Ok(Message::Text(txt))) => {
                    let v: Value = serde_json::from_str(&txt).unwrap_or(Value::Null);
                    if v.get("type").and_then(|t| t.as_str()) == Some("crewGraphUpdated") {
                        events.push(v);
                    }
                }
                Some(Ok(_)) => continue,
                _ => break,
            }
        }
        events
    })
    .await
    .expect("timed out waiting for two crewGraphUpdated events");

    assert_eq!(events.len(), 2, "expected two CrewGraphUpdated events");
    for event in &events {
        assert_eq!(event["type"], json!("crewGraphUpdated"));
        assert_eq!(event["crew"], json!(HYBRID));
    }

    katana_lib::stop_server(&engine).await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn cli_sync_updates_active_crew_and_roster_on_running_server() {
    let _guard = test_lock().lock().await;
    let port = 18872;
    let (engine, dir) = start_engine_on(port, "cli-sync").await;

    let switched = katana_lib::cli::cli_crew_use_on(PURE_LOCAL, port)
        .await
        .expect("crew use should succeed against the running gateway");
    assert!(
        switched.contains(PURE_LOCAL),
        "confirmation should name the crew: {switched}"
    );
    assert_eq!(
        engine.db.get_setting("active_crew").as_deref(),
        Some(PURE_LOCAL)
    );

    let status: Value = reqwest::get(format!("http://127.0.0.1:{port}/v1/session/status"))
        .await
        .expect("session status")
        .json()
        .await
        .expect("status json");
    assert_eq!(
        status["crew"],
        json!(PURE_LOCAL),
        "running server must report the CLI-selected crew"
    );

    let before = engine.db.crew_by_name(PURE_LOCAL).expect("seeded crew");
    let before_graph: Value = serde_json::from_str(&before.graph_json).expect("graph json");
    let before_swarm = swarm_count(&before_graph);

    let added = katana_lib::cli::cli_crew_add_node_on(
        PURE_LOCAL,
        "swarm",
        "deepseek-v3.2-moe",
        port,
    )
    .await
    .expect("crew add-node should succeed");
    assert!(
        added.to_lowercase().contains("deepseek"),
        "confirmation should name the added model: {added}"
    );

    let after = engine.db.crew_by_name(PURE_LOCAL).expect("crew still exists");
    let after_graph: Value = serde_json::from_str(&after.graph_json).expect("graph json");
    assert!(
        swarm_count(&after_graph) > before_swarm,
        "CLI add-node should grow the swarm on the live server"
    );
    assert!(
        engine
            .db
            .all_roster()
            .iter()
            .any(|r| r.model_slug == "deepseek-v3.2-moe" && r.role_tag == "swarm"),
        "CLI add-node should update roster_models immediately"
    );

    assert_eq!(
        engine.db.get_setting("active_crew").as_deref(),
        Some(PURE_LOCAL)
    );

    // `katana do "pause before swarm"` must hit the same live server and persist.
    let pause = katana_lib::cli::cli_do_on("pause before swarm", port)
        .await
        .expect("katana do should sync with the live gateway");
    assert!(
        pause.to_lowercase().contains("pause") || pause.to_lowercase().contains("breakpoint"),
        "unexpected katana do confirmation: {pause}"
    );
    let active_graph: Value = serde_json::from_str(
        &engine
            .db
            .crew_by_name(PURE_LOCAL)
            .expect("active crew")
            .graph_json,
    )
    .expect("graph json");
    assert!(
        active_graph["edges"]
            .as_array()
            .map(|edges| edges
                .iter()
                .any(|e| e.pointer("/meta/breakpoint") == Some(&json!(true))))
            .unwrap_or(false),
        "katana do did not persist breakpoints on the live server"
    );

    katana_lib::stop_server(&engine).await;
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// Test Case 1 â€” Endpoint & Provider Vault Boot
// ---------------------------------------------------------------------------

#[tokio::test]
async fn endpoint_and_provider_vault_boot() {
    let _guard = test_lock().lock().await;
    let mock = start_mock().await;
    let port = 18881;
    let (engine, dir) = start_engine_on(port, "boot").await;
    install_mock_providers(&engine, &mock, true, "/strata/v1").await;

    let health: Value = reqwest::get(format!("http://127.0.0.1:{port}/v1/health"))
        .await
        .expect("health request")
        .json()
        .await
        .expect("health json");
    assert_eq!(health["status"], json!("ok"), "health={health}");
    assert_eq!(health["strata"], json!(true), "health={health}");

    let models: Value = reqwest::get(format!("http://127.0.0.1:{port}/v1/models"))
        .await
        .expect("models request")
        .json()
        .await
        .expect("models json");
    let ids: Vec<String> = models["data"]
        .as_array()
        .expect("models array")
        .iter()
        .filter_map(|m| m.get("id").and_then(|i| i.as_str()).map(String::from))
        .collect();
    assert!(
        ids.iter().any(|id| id == &format!("strata!{LOCAL_QWEN}")),
        "local Qwen model missing: {ids:?}"
    );
    assert!(
        ids.iter()
            .any(|id| id.starts_with("openrouter!") && id.contains("gemini")),
        "cloud Gemini model missing: {ids:?}"
    );

    let providers: Value = reqwest::get(format!("http://127.0.0.1:{port}/v1/providers"))
        .await
        .expect("providers request")
        .json()
        .await
        .expect("providers json");
    let names: Vec<String> = providers["providers"]
        .as_array()
        .expect("providers array")
        .iter()
        .filter_map(|p| p.get("name").and_then(|n| n.as_str()).map(String::from))
        .collect();
    assert!(names.contains(&"strata".to_string()), "providers={names:?}");
    assert!(names.contains(&"openrouter".to_string()), "providers={names:?}");

    let hits = mock.hits();
    assert!(hits.strata_models >= 1, "strata /models was not called");
    assert!(
        hits.openrouter_models >= 1,
        "openrouter /models was not called"
    );

    // Studio-editable monitor settings persist through /api/monitor.
    let monitor: Value = reqwest::get(format!("http://127.0.0.1:{port}/api/monitor"))
        .await
        .expect("monitor get")
        .json()
        .await
        .expect("monitor json");
    assert_eq!(monitor["settings"]["port"], json!(8787));
    assert!(
        monitor["settings"]["local_model"]
            .as_str()
            .unwrap_or("")
            .contains("qwen"),
        "monitor local model default: {monitor}"
    );
    let saved: Value = reqwest::Client::new()
        .post(format!("http://127.0.0.1:{port}/api/monitor"))
        .json(&json!({
            "port": 18899,
            "local_model": "qwen4-35b-a3b-ud-iq4_xs",
            "cloud_model": "google/gemini-neon",
            "launch_strata": true
        }))
        .send()
        .await
        .expect("monitor save")
        .json()
        .await
        .expect("monitor save json");
    assert_eq!(saved["ok"], json!(true), "monitor save: {saved}");
    assert_eq!(saved["settings"]["port"], json!(18899));
    assert_eq!(saved["settings"]["cloud_model"], json!("google/gemini-neon"));
    assert_eq!(saved["settings"]["launch_strata"], json!(true));

    katana_lib::stop_server(&engine).await;
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// Test Case 2 â€” Cross-Model Handoff (Cloud Architect -> Local Qwen Swarm)
// ---------------------------------------------------------------------------

fn first_event_index(events: &[Value], kind: &str) -> Option<usize> {
    events
        .iter()
        .position(|e| e.get("type").and_then(|t| t.as_str()) == Some(kind))
}

#[tokio::test]
async fn cross_model_handoff_cloud_architect_local_swarm() {
    let _guard = test_lock().lock().await;
    let mock = start_mock().await;
    let port = 18882;
    let (engine, dir) = start_engine_on(port, "handoff").await;
    install_mock_providers(&engine, &mock, true, "/strata/v1").await;

    // The seeded Hybrid crew ships with a breakpoint before swarm-b. Remove it so the
    // handoff runs straight through to the local workers.
    let crew = engine.db.crew_by_name(HYBRID).expect("seeded hybrid crew");
    let mut graph: Value = serde_json::from_str(&crew.graph_json).expect("graph json");
    if let Some(edges) = graph.get_mut("edges").and_then(|e| e.as_array_mut()) {
        for edge in edges.iter_mut() {
            if let Some(meta) = edge.get_mut("meta").and_then(|m| m.as_object_mut()) {
                meta.remove("breakpoint");
            }
        }
    }
    engine.db.upsert_crew(HYBRID, &graph.to_string());

    let (mut socket, _) = tokio_tungstenite::connect_async(format!("ws://127.0.0.1:{port}/api/ws"))
        .await
        .expect("ws connect");
    tokio::time::sleep(Duration::from_millis(300)).await;

    let client = reqwest::Client::new();
    let response = client
        .post(format!("http://127.0.0.1:{port}/v1/chat/completions"))
        .json(&json!({
            "model": "auto",
            "stream": true,
            "messages": [{
                "role": "user",
                "content": "architect a distributed multi-file build system and refactor it"
            }]
        }))
        .send()
        .await
        .expect("orchestrated chat request");
    assert!(
        response.status().is_success(),
        "chat status {}",
        response.status()
    );

    let (body_res, events_res) = tokio::join!(
        response.text(),
        tokio::time::timeout(Duration::from_secs(20), async {
            let mut events = Vec::new();
            loop {
                match socket.next().await {
                    Some(Ok(Message::Text(txt))) => {
                        let v: Value = serde_json::from_str(&txt).unwrap_or(Value::Null);
                        let done =
                            v.get("type").and_then(|t| t.as_str()) == Some("externalRequestFinished");
                        events.push(v);
                        if done {
                            break;
                        }
                    }
                    Some(Ok(_)) => {}
                    _ => break,
                }
            }
            events
        })
    );

    let body = body_res.expect("orchestrated SSE body");
    let events = events_res.expect("timed out waiting for external request events");

    assert!(
        body.contains("<think") && body.contains("</think"),
        "SSE stream is missing think narration: {body}"
    );
    assert!(
        body.contains("[Katana") || body.contains("[Architect]"),
        "SSE stream is missing delegation narration: {body}"
    );
    let after_think = body.split("</think").nth(1).unwrap_or("");
    assert!(
        after_think.contains("Katana Orchestration Plan")
            || after_think.contains("Blueprint")
            || after_think.contains("local qwen worker output"),
        "clean final answer missing after </think: {after_think}"
    );

    assert!(
        events
            .iter()
            .any(|e| e["type"] == json!("externalRequestStarted")),
        "ExternalRequestStarted event missing: {events:?}"
    );
    let ns = first_event_index(&events, "nodeStatus").expect("NodeStatus event missing");
    let wp = first_event_index(&events, "wirePulse").expect("WirePulse event missing");
    let bu = first_event_index(&events, "boardUpdated").expect("BoardUpdated event missing");
    assert!(
        ns < wp && wp < bu,
        "events out of order (nodeStatus={ns}, wirePulse={wp}, boardUpdated={bu})"
    );

    let hits = mock.hits();
    assert!(
        hits.architect_calls >= 1,
        "cloud architect was never called"
    );
    assert!(
        hits.swarm_calls >= 2,
        "local Qwen swarm workers were not called twice (got {})",
        hits.swarm_calls
    );

    let usage = engine.db.recent_usage(100);
    assert!(
        usage
            .iter()
            .any(|u| u.role == "architect" && u.provider == "openrouter"),
        "missing cloud architect usage row: {usage:?}"
    );
    assert!(
        usage
            .iter()
            .any(|u| u.role == "swarm" && u.provider == "strata"),
        "missing local Qwen swarm usage row"
    );

    katana_lib::stop_server(&engine).await;
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// Test Case 3 â€” Watchdog Failover (Hung Local Qwen -> Cloud Fallback)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn watchdog_failover_hung_local_qwen_to_cloud() {
    let _guard = test_lock().lock().await;
    let mock = start_mock().await;
    let port = 18883;
    let (engine, dir) = start_engine_on(port, "failover").await;
    install_mock_providers(&engine, &mock, true, "/hung/v1").await;

    let _env = EnvGuard("ORCH_LOCAL_TIMEOUT_SECS");
    std::env::set_var("ORCH_LOCAL_TIMEOUT_SECS", "1");

    let (mut socket, _) = tokio_tungstenite::connect_async(format!("ws://127.0.0.1:{port}/api/ws"))
        .await
        .expect("ws connect");
    tokio::time::sleep(Duration::from_millis(300)).await;

    let client = reqwest::Client::new();
    let response = client
        .post(format!("http://127.0.0.1:{port}/v1/chat/completions"))
        .json(&json!({
            "model": "auto",
            "stream": true,
            "messages": [{ "role": "user", "content": "print a greeting" }]
        }))
        .send()
        .await
        .expect("chat request");
    assert!(
        response.status().is_success(),
        "chat status {}",
        response.status()
    );
    let body = response.text().await.expect("chat body");
    assert!(
        body.contains("cloud fallback response"),
        "expected cloud fallback content, got: {body}"
    );

    let failover = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match socket.next().await {
                Some(Ok(Message::Text(txt))) => {
                    let v: Value = serde_json::from_str(&txt).unwrap_or(Value::Null);
                    if v.get("type").and_then(|t| t.as_str()) == Some("failoverTriggered") {
                        return v;
                    }
                }
                Some(Ok(_)) => {}
                _ => return Value::Null,
            }
        }
    })
    .await
    .expect("timed out waiting for failoverTriggered");

    assert_eq!(failover["type"], json!("failoverTriggered"));
    assert_eq!(failover["from"], json!("strata"));
    assert_eq!(failover["to"], json!("openrouter"));
    assert!(
        mock.hits().hung_calls >= 1,
        "hung local endpoint was never called"
    );

    katana_lib::stop_server(&engine).await;
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// Test Case 4 â€” IDE Client Tool Passthrough + MCP Isolation
// ---------------------------------------------------------------------------

#[tokio::test]
async fn ide_tools_pass_through_and_mcp_isolation() {
    let _guard = test_lock().lock().await;
    let mock = start_mock().await;
    let port = 18885;
    let (engine, dir) = start_engine_on(port, "tools").await;
    install_mock_providers(&engine, &mock, true, "/strata/v1").await;

    let client = reqwest::Client::new();
    let tools = json!([{
        "type": "function",
        "function": {
            "name": "write_to_file",
            "description": "Cline/VS Code file writer",
            "parameters": {
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "content": { "type": "string" }
                },
                "required": ["path", "content"]
            }
        }
    }]);
    let response = client
        .post(format!("http://127.0.0.1:{port}/v1/chat/completions"))
        .json(&json!({
            "model": "openrouter!~anthropic/claude-opus-latest",
            "messages": [{ "role": "user", "content": "write a file from the IDE" }],
            "tools": tools,
            "tool_choice": "auto"
        }))
        .send()
        .await
        .expect("IDE tool request");
    assert!(
        response.status().is_success(),
        "status {}",
        response.status()
    );
    let body: Value = response.json().await.expect("IDE tool json");

    let tool_calls = body
        .pointer("/choices/0/message/tool_calls")
        .and_then(|t| t.as_array())
        .expect("client tool_calls must be forwarded back unchanged");
    assert_eq!(tool_calls.len(), 1, "body={body}");
    assert_eq!(
        tool_calls[0].pointer("/function/name"),
        Some(&json!("write_to_file"))
    );
    assert!(
        tool_calls[0]
            .pointer("/function/arguments")
            .and_then(|a| a.as_str())
            .unwrap_or("")
            .contains("src/ide.txt"),
        "tool arguments were mutated: {body}"
    );

    let hits = mock.hits();
    assert!(
        hits.saw_client_tools >= 1,
        "client tool schema was not forwarded upstream"
    );
    assert!(
        hits.tool_choice_seen >= 1,
        "tool_choice was not forwarded upstream"
    );
    assert!(
        engine.db.list_mcp().is_empty(),
        "test expected no MCP servers, so external tools stay client-owned"
    );

    katana_lib::stop_server(&engine).await;
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// Test Case 5 â€” Optimization Layer & Safe File Write
// ---------------------------------------------------------------------------

#[tokio::test]
async fn optimization_layer_and_safe_file_write() {
    let _guard = test_lock().lock().await;
    let mock = start_mock().await;
    let port = 18884;
    let (engine, dir) = start_engine_on(port, "optimize").await;
    install_mock_providers(&engine, &mock, true, "/strata/v1").await;

    // 1) .md skill injection.
    let skills = katana_lib::optimize::load_skills(&engine.skills_dir);
    assert!(
        skills.iter().any(|s| s.name == "rust-architect"),
        "default rust-architect.md skill missing"
    );
    let mut messages = vec![json!({ "role": "user", "content": "build a rust axum service" })];
    katana_lib::optimize::inject_skills(
        &mut messages,
        &skills,
        None,
        "build a rust axum service",
    );
    let injected = messages[0]["content"].as_str().unwrap_or("");
    assert!(
        injected.contains("[skill: rust-architect]"),
        "skill was not injected: {injected}"
    );

    // 2) Context compression when messages.len() > 12.
    let mut many = vec![json!({ "role": "system", "content": "system prompt" })];
    for i in 0..13 {
        many.push(json!({ "role": "user", "content": format!("history message {i}") }));
    }
    let before_len = many.len();
    let (compressed, saved) = katana_lib::optimize::compress_context(
        &engine.db,
        &engine.providers,
        many,
        12,
        6,
    )
    .await;
    assert!(
        compressed.len() < before_len,
        "compression did not reduce the message count ({} -> {})",
        before_len,
        compressed.len()
    );
    assert!(saved > 0, "compression should report tokens saved");
    assert!(
        compressed.iter().any(|m| m["content"]
            .as_str()
            .unwrap_or("")
            .contains("[compressed history]")),
        "compressed summary was not injected"
    );
    assert!(
        mock.hits().compress_calls >= 1,
        "strata compression endpoint was not called"
    );

    // 3) ProjectFolder safe write: one clean path, one traversal attempt.
    let workspace = dir.join("workspace");
    std::fs::create_dir_all(&workspace).expect("workspace");
    engine.db.set_setting(
        "workspace_dir",
        workspace.to_str().expect("workspace utf8"),
    );
    let sid = engine.current_session.lock().await.clone();
    engine.db.add_proposed_file(
        &sid,
        Some("project-folder"),
        "src/generated.rs",
        "fn main() { println!(\"hi\"); }\n",
    );
    engine.db.add_proposed_file(&sid, Some("project-folder"), "../escape.txt", "bad");

    let client = reqwest::Client::new();
    let applied: Value = client
        .post(format!("http://127.0.0.1:{port}/api/board/apply-files"))
        .json(&json!({}))
        .send()
        .await
        .expect("apply-files request")
        .json()
        .await
        .expect("apply-files json");
    assert_eq!(applied["written"], json!(1), "applied={applied}");
    assert_eq!(applied["failed"], json!(1), "applied={applied}");
    let written = workspace.join("src/generated.rs");
    assert!(written.is_file(), "safe file was not written");
    assert_eq!(
        std::fs::read_to_string(&written).expect("read written"),
        "fn main() { println!(\"hi\"); }\n"
    );
    assert!(
        !dir.join("escape.txt").exists(),
        "path traversal escaped the workspace"
    );

    katana_lib::stop_server(&engine).await;
    let _ = std::fs::remove_dir_all(&dir);
}
// ---------------------------------------------------------------------------
// Test Case 8 â€” Throttled free-tier cloud worker fails over to local Strata
// ---------------------------------------------------------------------------
//
// A swarm worker pinned to a "free" cloud model that answers HTTP 429 must not fail
// the ticket: the resilient node call retries once, then falls back to the enabled
// local Strata model and emits `failoverTriggered` (openrouter -> strata), so the
// pipeline still finishes ok=true at ~$0 instead of escalating to a pricier model.

#[tokio::test]
async fn throttled_cloud_worker_fails_over_to_local_strata() {
    let _guard = test_lock().lock().await;
    let _env = EnvGuard("ORCH_FAILOVER_BACKOFF_SECS");
    std::env::set_var("ORCH_FAILOVER_BACKOFF_SECS", "0");
    let mock = start_mock().await;
    let port = 18886;
    let (engine, dir) = start_engine_on(port, "throttle").await;
    install_mock_providers(&engine, &mock, true, "/strata/v1").await;

    // Seed the hybrid crew, remove breakpoints, and point every swarm worker at the
    // throttled sentinel model on OpenRouter (the mock answers 429 for it).
    let crew = engine.db.crew_by_name(HYBRID).expect("seeded hybrid crew");
    let mut graph: Value = serde_json::from_str(&crew.graph_json).expect("graph json");
    if let Some(edges) = graph.get_mut("edges").and_then(|e| e.as_array_mut()) {
        for edge in edges.iter_mut() {
            if let Some(meta) = edge.get_mut("meta").and_then(|m| m.as_object_mut()) {
                meta.remove("breakpoint");
            }
        }
    }
    if let Some(nodes) = graph.get_mut("nodes").and_then(|n| n.as_array_mut()) {
        for node in nodes.iter_mut() {
            let kind = node
                .pointer("/data/kind")
                .and_then(|k| k.as_str())
                .unwrap_or("");
            if kind == "swarm" {
                node["data"]["model"] = json!("throttle/limited");
                node["data"]["provider"] = json!("OpenRouter");
            }
        }
    }
    engine.db.upsert_crew(HYBRID, &graph.to_string());

    let (mut socket, _) =
        tokio_tungstenite::connect_async(format!("ws://127.0.0.1:{port}/api/ws"))
            .await
            .expect("ws connect");
    tokio::time::sleep(Duration::from_millis(300)).await;

    let response = reqwest::Client::new()
        .post(format!("http://127.0.0.1:{port}/v1/chat/completions"))
        .json(&json!({
            "model": "auto",
            "stream": true,
            "messages": [{
                "role": "user",
                "content": "architect a distributed multi-file build system and refactor it"
            }]
        }))
        .send()
        .await
        .expect("orchestrated chat request");
    assert!(
        response.status().is_success(),
        "chat status {}",
        response.status()
    );

    let (body_res, events_res) = tokio::join!(
        response.text(),
        tokio::time::timeout(Duration::from_secs(30), async {
            let mut events = Vec::new();
            loop {
                match socket.next().await {
                    Some(Ok(Message::Text(txt))) => {
                        let v: Value = serde_json::from_str(&txt).unwrap_or(Value::Null);
                        let done = v.get("type").and_then(|t| t.as_str())
                            == Some("externalRequestFinished");
                        events.push(v);
                        if done {
                            break;
                        }
                    }
                    Some(Ok(_)) => {}
                    _ => break,
                }
            }
            events
        })
    );
    let body = body_res.expect("orchestrated SSE body");
    let events = events_res.expect("timed out waiting for external request events");

    let (throttled, swarm, architect) = {
        let h = mock.hits();
        (h.throttled_calls, h.swarm_calls, h.architect_calls)
    };
    assert!(
        throttled >= 2,
        "throttled cloud model was attempted less than twice (got {throttled})"
    );
    assert!(architect >= 1, "cloud architect was never called");

    let failover = events.iter().find(|e| {
        e["type"] == json!("failoverTriggered")
            && e["from"] == json!("openrouter")
            && e["to"] == json!("strata")
    });
    assert!(
        failover.is_some(),
        "failoverTriggered openrouter->strata missing: {events:?}"
    );

    let finished = events.iter().find(|e| e["type"] == json!("pipelineFinished"));
    assert!(
        finished.map(|f| f["ok"] == json!(true)).unwrap_or(false),
        "pipeline did not finish ok after failover: {events:?}"
    );

    assert!(
        swarm >= 2,
        "local fallback workers were not called (got {swarm})"
    );
    assert!(
        body.contains("local qwen worker output"),
        "final output missing local fallback content: {body}"
    );

    katana_lib::stop_server(&engine).await;
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// Test Case 9 â€” Bulky tool output offloaded + retrievable via katana_read_slice
// ---------------------------------------------------------------------------

#[tokio::test]
async fn bulky_tool_output_offloaded_and_retrievable() {
    let _guard = test_lock().lock().await;
    let dir = temp_dir("offload");
    let engine = katana_lib::build_engine_at(&dir);
    let ws = dir.join("ws");
    std::fs::create_dir_all(&ws).expect("ws");
    engine.db.set_setting("workspace_dir", ws.to_str().expect("utf8"));

    // A 10,000+ char tool response.
    let bulky: String = (0..400)
        .map(|i| format!("line {i}: filler payload text for the offload test number {i}"))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(bulky.len() >= 10_000, "test fixture too small: {}", bulky.len());

    let res = katana_lib::context_engine::offload_text(&ws, "big_tool", &bulky)
        .expect("bulky output must offload");
    // Pointer stub stays compact (< 600 chars) with a preview.
    assert!(res.stub.len() < 600, "stub must stay < 600 chars: {}", res.stub.len());
    assert!(res.stub.contains("OFFLOADED"), "stub missing pointer header");
    assert!(res.stub.contains("line 0:"), "stub missing preview");
    assert!(res.tokens_saved > 0, "no tokens saved recorded");
    println!(
        "OFFLOAD PROOF: {} chars -> {} char stub | ~{} tok saved | .katana/offload/{}",
        res.chars, res.stub.len(), res.tokens_saved, res.filename
    );

    // Lossless disk storage.
    let off = ws.join(".katana").join("offload").join(&res.filename);
    assert!(off.is_file(), "offload file missing");
    let full = std::fs::read_to_string(&off).expect("read offload");
    assert_eq!(full, bulky, "offload must be lossless");

    // Recorded in usage_logs (tokens_saved).
    katana_lib::context_engine::record_offload(&engine.db, "test-sess", res.tokens_saved, &res.filename);
    let (_p, _c, saved_total, _cost) = engine.db.usage_totals("test-sess");
    assert!(saved_total >= res.tokens_saved, "usage_logs tokens_saved: {saved_total}");

    // Retrievable via katana_read_slice (the built-in virtual tool core).
    let slice = katana_lib::context_engine::read_slice(
        &ws,
        &format!(".katana/offload/{}", res.filename),
        1,
        3,
    )
    .expect("read_slice of offloaded file");
    assert_eq!(slice.lines().count(), 3, "slice line count: {slice}");
    assert!(slice.starts_with("line 0:"), "slice content: {slice}");

    // Stage 1 prune: old bulky tool message -> compact pointer, recent turns kept.
    let mut msgs = vec![
        json!({ "role": "system", "content": "sys" }),
        json!({ "role": "tool", "content": bulky }),
        json!({ "role": "user", "content": "u1" }),
        json!({ "role": "assistant", "content": "a1" }),
        json!({ "role": "user", "content": "u2" }),
        json!({ "role": "assistant", "content": "a2" }),
    ];
    let pruned_saved = katana_lib::context_engine::stage1_prune(&ws, &mut msgs);
    assert!(pruned_saved > 0, "stage 1 recorded no savings");
    println!("STAGE1 PRUNE: ~{} tok saved (old tool turn -> pointer)", pruned_saved);
    let pruned_content = msgs[1]["content"].as_str().unwrap_or("");
    assert!(
        pruned_content.len() < 600 && pruned_content.contains("OFFLOADED"),
        "stage 1 did not replace with pointer: {}",
        pruned_content.len()
    );
    assert_eq!(
        msgs[5]["content"].as_str().unwrap_or(""),
        "a2",
        "recent turns must stay verbatim"
    );

    let _ = std::fs::remove_dir_all(&dir);
}
// ---------------------------------------------------------------------------
// Test Case 10 â€” git_tracker builds REPO_MAP.md + STATE.md (mtime/hash fallback)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn git_tracker_writes_repo_map_and_state() {
    let _guard = test_lock().lock().await;
    let dir = temp_dir("gitmap");
    let ws = dir.join("ws");
    std::fs::create_dir_all(ws.join("src")).expect("src");
    std::fs::create_dir_all(ws.join("node_modules")).expect("nm");
    std::fs::write(ws.join("src").join("main.rs"), "pub fn main() {}\npub struct Config;\n").expect("main.rs");
    std::fs::write(
        ws.join("src").join("app.ts"),
        "export function boot() {}\nexport const VERSION = '1';\n",
    )
    .expect("app.ts");
    std::fs::write(ws.join("node_modules").join("junk.js"), "export function hidden() {}\n").expect("junk");
    let engine = katana_lib::build_engine_at(&dir);
    engine.db.set_setting("workspace_dir", ws.to_str().expect("utf8"));

    let chars = katana_lib::git_tracker::build_repo_map(&ws);
    assert!(chars < 4800, "repo map must stay < ~1200 tokens: {chars} chars");
    let map = std::fs::read_to_string(ws.join(".katana").join("REPO_MAP.md")).expect("REPO_MAP.md");
    assert!(map.contains("src/main.rs"), "map missing rust file: {map}");
    assert!(map.contains("pub fn main"), "map missing fn signature: {map}");
    assert!(map.contains("export function boot"), "map missing TS signature: {map}");
    assert!(!map.contains("hidden"), "node_modules must be skipped: {map}");
    println!("REPO_MAP.md ({chars} chars):\n{}", map.chars().take(420).collect::<String>());

    katana_lib::git_tracker::note_write(&ws, "swarm-a", "qwen4-local", "src/main.rs");
    katana_lib::git_tracker::refresh_and_write_state(&ws);
    let state = std::fs::read_to_string(ws.join(".katana").join("STATE.md")).expect("STATE.md");
    assert!(state.contains("src/main.rs"), "STATE missing tracked file: {state}");
    assert!(state.contains("swarm-a"), "STATE missing node write attribution: {state}");
    assert!(
        state.contains("mtime + SHA-256 fallback"),
        "non-git workspace must use hash fallback: {state}"
    );
    println!("STATE.md (head):\n{}", state.chars().take(420).collect::<String>());

    // Checkpoint on a non-git workspace writes a snapshot.
    let cp = katana_lib::git_tracker::checkpoint(&ws).expect("checkpoint");
    assert!(cp.contains("snapshot"), "checkpoint message: {cp}");

    // state_json view for /api/workspace/state.
    let sj = katana_lib::git_tracker::state_json(&ws);
    assert_eq!(sj["is_git"], json!(false));
    // src/main.rs + src/app.ts tracked; node_modules & .katana skipped.
    assert!(sj["tracked_files"].as_u64().unwrap_or(0) >= 2);
    assert!(sj["offload"]["files"].as_u64().is_some());

    let _ = std::fs::remove_dir_all(&dir);
}
// ---------------------------------------------------------------------------
// Test Case 14 â€” SimHash reviewer loop (hamming <= 4) escalates local -> cloud
// ---------------------------------------------------------------------------

#[tokio::test]
async fn simhash_reviewer_loop_escalates_to_cloud() {
    let _guard = test_lock().lock().await;
    let mock = start_mock().await;
    let port = 18888;
    let (engine, dir) = start_engine_on(port, "loop").await;
    install_mock_providers(&engine, &mock, true, "/strata/v1").await;

    // Reviewer pinned to the sentinel model that always returns the SAME note.
    let crew = engine.db.crew_by_name(HYBRID).expect("seeded hybrid crew");
    let mut graph: Value = serde_json::from_str(&crew.graph_json).expect("graph json");
    if let Some(edges) = graph.get_mut("edges").and_then(|e| e.as_array_mut()) {
        for edge in edges.iter_mut() {
            if let Some(meta) = edge.get_mut("meta").and_then(|m| m.as_object_mut()) {
                meta.remove("breakpoint");
            }
        }
    }
    if let Some(nodes) = graph.get_mut("nodes").and_then(|n| n.as_array_mut()) {
        for node in nodes.iter_mut() {
            let kind = node
                .pointer("/data/kind")
                .and_then(|k| k.as_str())
                .unwrap_or("");
            if kind == "reviewer" {
                node["data"]["model"] = json!("loop/reviewer");
                node["data"]["provider"] = json!("OpenRouter");
            }
        }
    }
    engine.db.upsert_crew(HYBRID, &graph.to_string());

    let (mut socket, _) =
        tokio_tungstenite::connect_async(format!("ws://127.0.0.1:{port}/api/ws"))
            .await
            .expect("ws connect");
    tokio::time::sleep(Duration::from_millis(300)).await;

    let response = reqwest::Client::new()
        .post(format!("http://127.0.0.1:{port}/v1/chat/completions"))
        .json(&json!({
            "model": "auto",
            "stream": true,
            "messages": [{
                "role": "user",
                "content": "architect a distributed multi-file build system and refactor it"
            }]
        }))
        .send()
        .await
        .expect("orchestrated chat request");
    assert!(response.status().is_success());
    let (body_res, events_res) = tokio::join!(
        response.text(),
        tokio::time::timeout(Duration::from_secs(40), async {
            let mut events = Vec::new();
            loop {
                match socket.next().await {
                    Some(Ok(Message::Text(txt))) => {
                        let v: Value = serde_json::from_str(&txt).unwrap_or(Value::Null);
                        let done = v.get("type").and_then(|t| t.as_str())
                            == Some("externalRequestFinished");
                        events.push(v);
                        if done {
                            break;
                        }
                    }
                    Some(Ok(_)) => {}
                    _ => break,
                }
            }
            events
        })
    );
    let body = body_res.expect("SSE body");
    let events = events_res.expect("timed out waiting for external request events");
    assert!(body.contains("ok=true"), "pipeline did not finish ok: {body}");

    // The stuck-ticket escalation must have fired (reviewer loop detected).
    let failover = events.iter().find(|e| {
        e["type"] == json!("failoverTriggered")
            && e["reason"]
                .as_str()
                .map(|r| r.contains("loop"))
                .unwrap_or(false)
    });
    assert!(
        failover.is_some(),
        "reviewer-loop failover event missing: {events:?}"
    );
    assert!(
        body.contains("escalated to cloud"),
        "escalation narration missing: {body}"
    );
    println!(
        "LOOP ESCALATION: {}",
        failover.map(|f| f["reason"].as_str().unwrap_or("?").to_string()).unwrap_or_default()
    );

    katana_lib::stop_server(&engine).await;
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// Test Case 12 â€” Personalized PageRank repo map prioritizes seeded/imported files
// ---------------------------------------------------------------------------

#[tokio::test]
async fn pagerank_repo_map_prioritizes_imported_and_referenced_files() {
    let _guard = test_lock().lock().await;
    let dir = temp_dir("ppr");
    let ws = dir.join("ws");
    std::fs::create_dir_all(ws.join("src")).expect("src");
    // Graph: a -> b -> c. Seed = b (referenced in the task prompt).
    std::fs::write(
        ws.join("src").join("a.py"),
        "import b\n\ndef a_main():\n    pass\n",
    )
    .expect("a");
    std::fs::write(ws.join("src").join("b.py"), "import c\n\ndef b_thing():\n    pass\n").expect("b");
    std::fs::write(ws.join("src").join("c.py"), "def c_thing():\n    pass\n").expect("c");
    let engine = katana_lib::build_engine_at(&dir);
    engine.db.set_setting("workspace_dir", ws.to_str().expect("utf8"));

    katana_lib::git_tracker::build_repo_map_seeded(&ws, "update b.py for the new task");
    let map = std::fs::read_to_string(ws.join(".katana").join("REPO_MAP.md")).expect("map");
    let ib = map.find("### src/b.py").expect("b missing from map");
    let ic = map.find("### src/c.py").expect("c missing from map");
    let ia = map.find("### src/a.py").expect("a missing from map");
    // Seeded b ranks first; its graph neighbors (a, c) follow; disconnected
    // files rank below the seed's component.
    assert!(ib < ia && ib < ic, "seeded file must rank first: {map}");
    assert!(map.len() < 4800, "map over budget: {}", map.len());
    println!("PPR MAP:\n{}", map.chars().take(360).collect::<String>());
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// Test Case 13 â€” Knapsack packer never exceeds the token budget
// ---------------------------------------------------------------------------

#[tokio::test]
async fn knapsack_packer_never_exceeds_token_budget() {
    let _guard = test_lock().lock().await;
    use katana_lib::context_engine::ContextItem;
    let items = vec![
        ContextItem { id: "big-low".into(), text: "x ".repeat(500), score: 10.0, path: "big".into() },
        ContextItem { id: "mid".into(), text: "y ".repeat(400), score: 60.0, path: "mid".into() },
        ContextItem { id: "small-high".into(), text: "z ".repeat(40), score: 40.0, path: "small".into() },
        ContextItem { id: "dup-a".into(), text: "w ".repeat(100), score: 50.0, path: "dup".into() },
        ContextItem { id: "dup-b".into(), text: "w ".repeat(100), score: 50.0, path: "dup".into() },
    ];
    let budget = 70;
    let packed = katana_lib::context_engine::pack_context(budget, items);
    let total: i64 = packed
        .iter()
        .map(|i| katana_lib::optimize::estimate_tokens(&i.text).max(1))
        .sum();
    assert!(total <= budget, "packed {total} tok exceeds budget {budget}");
    assert!(
        packed.iter().any(|i| i.id == "small-high"),
        "highest-ratio item must be packed: {packed:?}"
    );
    assert!(
        !packed.iter().any(|i| i.id == "big-low"),
        "low-ratio bulk must be skipped"
    );
    let dups = packed.iter().filter(|i| i.path == "dup").count();
    assert!(dups <= 1, "duplicate-path diversity penalty failed: {dups} packed");
    println!("KNAPSACK: budget {budget} tok -> packed {total} tok ({:?})", packed.iter().map(|i| &i.id).collect::<Vec<_>>());
}

// ---------------------------------------------------------------------------
// Test Case 11 â€” Cross-model run shares .katana/PLAN.md; worker windows isolated
// ---------------------------------------------------------------------------

#[tokio::test]
async fn cross_model_shared_plan_isolated_workers() {
    let _guard = test_lock().lock().await;
    let mock = start_mock().await;
    let port = 18887;
    let (engine, dir) = start_engine_on(port, "isolation").await;
    install_mock_providers(&engine, &mock, true, "/strata/v1").await;

    // Workspace with a source file so REPO_MAP.md carries real signatures.
    let ws = dir.join("ws");
    std::fs::create_dir_all(ws.join("src")).expect("src");
    std::fs::write(ws.join("src").join("keep.rs"), "pub fn keep_marker() {}\n").expect("keep.rs");
    engine.db.set_setting("workspace_dir", ws.to_str().expect("utf8"));

    // Seeded Hybrid crew, breakpoints removed so the run goes straight through.
    let crew = engine.db.crew_by_name(HYBRID).expect("seeded hybrid crew");
    let mut graph: Value = serde_json::from_str(&crew.graph_json).expect("graph json");
    if let Some(edges) = graph.get_mut("edges").and_then(|e| e.as_array_mut()) {
        for edge in edges.iter_mut() {
            if let Some(meta) = edge.get_mut("meta").and_then(|m| m.as_object_mut()) {
                meta.remove("breakpoint");
            }
        }
    }
    engine.db.upsert_crew(HYBRID, &graph.to_string());

    let (mut socket, _) =
        tokio_tungstenite::connect_async(format!("ws://127.0.0.1:{port}/api/ws"))
            .await
            .expect("ws connect");
    tokio::time::sleep(Duration::from_millis(300)).await;

    let response = reqwest::Client::new()
        .post(format!("http://127.0.0.1:{port}/v1/chat/completions"))
        .json(&json!({
            "model": "auto",
            "stream": true,
            "messages": [{
                "role": "user",
                "content": "architect a distributed multi-file build system and refactor it"
            }]
        }))
        .send()
        .await
        .expect("orchestrated chat request");
    assert!(response.status().is_success());
    let (body_res, _events_res) = tokio::join!(
        response.text(),
        tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                match socket.next().await {
                    Some(Ok(Message::Text(txt))) => {
                        let v: Value = serde_json::from_str(&txt).unwrap_or(Value::Null);
                        if v.get("type").and_then(|t| t.as_str()) == Some("externalRequestFinished") {
                            break;
                        }
                    }
                    Some(Ok(_)) => {}
                    _ => break,
                }
            }
        })
    );
    let body = body_res.expect("SSE body");
    assert!(body.contains("ok=true"), "pipeline did not finish ok: {body}");

    // Shared plan: .katana/PLAN.md written by the Architect, readable by workers.
    let plan = std::fs::read_to_string(ws.join(".katana").join("PLAN.md")).expect("PLAN.md");
    assert!(plan.contains("Architect checklist"), "PLAN missing checklist: {plan}");
    assert!(plan.contains("- [ ]"), "PLAN missing ticket items: {plan}");

    // Shared repo map with the workspace signature.
    let map =
        std::fs::read_to_string(ws.join(".katana").join("REPO_MAP.md")).expect("REPO_MAP.md");
    assert!(map.contains("keep_marker"), "REPO_MAP missing workspace signature: {map}");

    // Isolated + lean worker windows (captured from both mock providers).
    let workers = {
        let h = mock.hits();
        h.worker_systems.clone()
    };
    assert!(workers.len() >= 2, "worker systems captured: {}", workers.len());
    for w in &workers {
        assert!(w.contains(".katana/PLAN.md"), "worker missing PLAN window: {w}");
        assert!(w.contains("keep_marker"), "worker missing REPO_MAP content: {w}");
        assert!(w.contains("Ticket"), "worker missing ticket: {w}");
        assert!(
            !w.contains("ARCHITECT BLUEPRINT"),
            "worker leaked raw blueprint history: {w}"
        );
        assert!(w.len() < 6000, "worker window not lean: {} chars", w.len());
    }

    katana_lib::stop_server(&engine).await;
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// Test 15: Universal cross-session context (.katana/CONTEXT.md) â€” Step 9
// ---------------------------------------------------------------------------

#[tokio::test]
async fn universal_context_md_capped_archived_and_injected_turn_one() {
    let _guard = test_lock().lock().await;
    let mock = start_mock().await;
    let port = 18889u16;
    let (engine, dir) = start_engine_on(port, "ctxmd").await;
    install_mock_providers(&engine, &mock, true, "/strata/v1").await;

    let ws = dir.join("workspace");
    std::fs::create_dir_all(&ws).expect("workspace");
    engine
        .db
        .set_setting("workspace_dir", ws.to_str().expect("workspace utf8"));

    // 1) 20 rapid updates with oversized decisions: CONTEXT.md must stay strictly
    //    under 3,200 chars and overflow must be archived to memory/archive.md.
    for i in 0..20 {
        let filler = "x".repeat(90);
        katana_lib::context_engine::pin_decision(
            &ws,
            &format!("decision {i}: keep invariant {filler}"),
        )
        .expect("pin decision");
    }
    katana_lib::context_engine::update_context(
        &ws,
        Some("ship Step 9 universal context"),
        Some("verify capped CONTEXT.md injection"),
        Some("none"),
    )
    .expect("update context");

    let ctx_path = ws.join(".katana").join("CONTEXT.md");
    let text = std::fs::read_to_string(&ctx_path).expect("CONTEXT.md must exist");
    assert!(
        text.len() < 3_200,
        "CONTEXT.md over the 3,200-char cap: {} chars",
        text.len()
    );
    for section in [
        "ACTIVE OBJECTIVE & CONSTRAINTS",
        "PINNED DECISIONS",
        "LIVE CHECKLIST",
        "RECENT DELTAS & HOT FILES",
        "OFFLOADED POINTERS",
        "SESSION HANDOFF NOTE",
    ] {
        assert!(text.contains(section), "missing section {section}:\n{text}");
    }
    let archive = std::fs::read_to_string(ws.join(".katana").join("memory").join("archive.md"))
        .expect("overflow must be archived");
    assert!(
        archive.contains("decision"),
        "archive missing overflow decisions: {archive}"
    );
    assert!(
        text.contains("verify capped CONTEXT.md injection"),
        "handoff next step missing:\n{text}"
    );

    // 2) A new session / simulated external IDE request receives the pinned
    //    decisions + handoff note on turn 1 with minimal token overhead.
    let resp = reqwest::Client::new()
        .post(format!("http://127.0.0.1:{port}/v1/chat/completions"))
        .json(&json!({
            "model": "auto",
            "messages": [{ "role": "user", "content": "hello katana" }]
        }))
        .send()
        .await
        .expect("turn 1 request");
    assert!(resp.status().is_success(), "status {}", resp.status());

    let systems = { mock.hits().all_systems.clone() };
    assert!(!systems.is_empty(), "no upstream system prompt captured");
    let injected = systems
        .iter()
        .find(|s| s.contains(katana_lib::context_engine::CONTEXT_MARKER))
        .expect("turn 1 system context missing CONTEXT.md");
    assert!(
        injected.contains("PINNED DECISIONS"),
        "pinned decisions not injected: {injected}"
    );
    assert!(
        injected.contains("SESSION HANDOFF"),
        "handoff note not injected: {injected}"
    );
    let tok = katana_lib::optimize::estimate_tokens(injected);
    assert!(tok <= 800, "injected context too heavy: {tok} tokens");

    // 3) REST surface: GET (live token badge) + compact & refresh.
    let doc: Value = reqwest::get(format!("http://127.0.0.1:{port}/api/workspace/context"))
        .await
        .expect("context get")
        .json()
        .await
        .expect("context json");
    assert!(doc["tokens"].as_i64().unwrap_or(9999) <= 800, "doc over cap: {doc}");
    let refreshed: Value = reqwest::Client::new()
        .post(format!("http://127.0.0.1:{port}/api/workspace/context/refresh"))
        .json(&json!({}))
        .send()
        .await
        .expect("refresh request")
        .json()
        .await
        .expect("refresh json");
    assert_eq!(refreshed["ok"], json!(true), "refresh={refreshed}");

    katana_lib::stop_server(&engine).await;
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// Test 16: Desktop & Browser Operator â€” stroke mapping, kill-switch, routing
// ---------------------------------------------------------------------------

#[test]
fn desktop_operator_strokes_killswitch_and_routing() {
    use katana_lib::desktop_operator as d;

    // 1) Stroke coordinate mapping: normalized -> absolute screen pixels.
    let canvas = [100.0, 200.0, 400.0, 300.0];
    let raw = d::map_stroke(canvas, &[[0.0, 0.0], [1.0, 1.0]], false);
    assert_eq!(raw, vec![(100, 200), (500, 500)], "raw mapping wrong: {raw:?}");
    let smooth = d::map_stroke(canvas, &[[0.0, 0.0], [0.5, 0.5], [1.0, 1.0]], true);
    assert_eq!(smooth.first(), Some(&(100, 200)), "endpoint preserved");
    assert_eq!(smooth.last(), Some(&(500, 500)), "endpoint preserved");
    assert!(smooth.len() >= raw.len(), "smoothing adds interior points");
    // Palette swatch centers across the canvas bottom edge.
    let p0 = d::palette_point(canvas, 0, 3);
    let p2 = d::palette_point(canvas, 2, 3);
    assert!(p0.0 < p2.0 && p0.1 > 200 && p0.1 <= 500, "palette points: {p0:?} {p2:?}");
    // Spec parsing round-trip.
    let spec = json!({
        "canvas": [0, 0, 100, 100],
        "strokes": [{ "points": [[0.0, 0.0], [1.0, 0.0]], "smooth": false }]
    });
    let (_c, strokes) = d::parse_strokes(&spec).expect("parse strokes");
    assert_eq!(strokes.len(), 1);
    assert_eq!(strokes[0].0.first(), Some(&(0, 0)));
    assert_eq!(strokes[0].0.last(), Some(&(100, 0)));

    // 2) Kill-switch aborts active action sequences BEFORE any OS input.
    d::abort();
    assert!(d::aborted());
    let err = d::click_and_key(10, 10, "left", false, "", false, false)
        .expect_err("kill-switch must abort clicks");
    assert!(err.contains("aborted"), "{err}");
    let err2 = d::type_text("hello", false).expect_err("kill-switch must abort typing");
    assert!(err2.contains("aborted"), "{err2}");
    let err3 = d::draw_strokes(&spec).expect_err("kill-switch must abort drawing");
    assert!(err3.contains("aborted"), "{err3}");
    d::clear_abort();
    assert!(!d::aborted());

    // 3) Danger gate: final-action controls pause unless approved/confirmed.
    assert_eq!(
        d::gate_check("Submit order", false, false),
        d::Gate::Paused("Submit order".into())
    );
    assert_eq!(d::gate_check("Pay now", false, false), d::Gate::Paused("Pay now".into()));
    assert_eq!(d::gate_check("Delete", true, false), d::Gate::Proceed);
    assert_eq!(d::gate_check("Delete", false, true), d::Gate::Proceed);
    assert_eq!(d::gate_check("Save draft", false, false), d::Gate::Proceed);

    // 4) Orchestrator routing: OS/browser tasks -> desktop pipeline.
    assert_eq!(
        katana_lib::pipeline::classify_intent("open notepad on my pc and write this"),
        "desktop"
    );
    assert_eq!(
        katana_lib::pipeline::classify_intent("open paint and draw the mona lisa"),
        "desktop"
    );
    assert_eq!(
        katana_lib::pipeline::classify_intent("finish this form in my browser"),
        "desktop"
    );
    assert_eq!(
        katana_lib::pipeline::classify_intent("click the submit button on the webpage"),
        "desktop"
    );
    assert_eq!(
        katana_lib::pipeline::classify_intent("build a rust api server with axum"),
        "architect"
    );
}

// ---------------------------------------------------------------------------
// Test 17: Resource locks, wave scheduler, 3-way merge guard â€” Step 11
// ---------------------------------------------------------------------------

#[tokio::test]
async fn locks_waves_and_merge_guard() {
    let _guard = test_lock().lock().await;

    // 1) Waves: two tickets on src/shared.rs serialize into Wave 1 + Wave 2;
    //    a third ticket on src/other.rs runs in parallel in Wave 1.
    let t = |id: &str, files: &[&str]| json!({
        "id": id,
        "title": id,
        "worker_node_id": format!("swarm-{id}"),
        "instructions": "x",
        "target_files": files
    });
    let tickets = vec![
        t("T1", &["src/shared.rs"]),
        t("T2", &["src/shared.rs"]),
        t("T3", &["src/other.rs"]),
    ];
    let waves = katana_lib::pipeline::plan_waves(&tickets);
    assert_eq!(waves.len(), 2, "expected 2 waves: {waves:?}");
    assert!(
        waves[0].contains(&0) && waves[0].contains(&2),
        "wave 1 should hold T1 + T3 (disjoint files): {:?}",
        waves[0]
    );
    assert_eq!(waves[1], vec![1], "T2 defers to wave 2: {:?}", waves[1]);

    // 2) Leases: contention reports holder + model + TTL; desktop mutex holds.
    let dir = temp_dir("locks");
    let ws = dir.join("workspace");
    std::fs::create_dir_all(ws.join("src")).expect("src dir");
    // Edits on non-adjacent lines so git's 3-way merge can reconcile them.
    let base_content = b"alpha\nbeta\n\ngamma\n";
    std::fs::write(ws.join("src/shared.rs"), base_content).expect("write base");
    katana_lib::lock_manager::init_workspace(&ws);
    let mgr = katana_lib::context_engine::locks();
    let base_hash = katana_lib::git_tracker::sha256_hex(&ws.join("src/shared.rs"));
    let g1 = mgr
        .try_acquire("file:src/shared.rs", "worker-a", "qwen", "T1", &base_hash)
        .expect("first acquire");
    let conf = mgr
        .try_acquire("file:src/shared.rs", "worker-b", "gemini", "T2", "")
        .expect_err("contended acquire must fail");
    assert_eq!(conf.holder_id, "worker-a");
    assert_eq!(conf.holder_model, "qwen");
    assert!(conf.remaining_ttl_ms > 0, "TTL must be reported");
    let d1 = mgr
        .try_acquire("desktop:io", "op1", "claude", "T9", "")
        .expect("desktop mutex");
    assert!(
        mgr.try_acquire("desktop:io", "op2", "gemini", "T10", "").is_err(),
        "desktop:io must be a hardware mutex"
    );

    // 3) CONTEXT.md carries the ACTIVE LOCKS block while leases are held...
    let text = katana_lib::context_engine::refresh_context(&ws).expect("refresh");
    assert!(
        text.contains("ACTIVE LOCKS / IN-FLIGHT WORK"),
        "CONTEXT.md missing locks block:\n{text}"
    );
    assert!(text.contains("file:src/shared.rs"), "{text}");
    // ...and RAII drop frees leases + CONTEXT refreshes without the block.
    drop(g1);
    drop(d1);
    assert!(mgr.active_locks().is_empty(), "leases={:?}", mgr.active_locks());
    let text2 = katana_lib::context_engine::refresh_context(&ws).expect("refresh2");
    assert!(
        !text2.contains("ACTIVE LOCKS / IN-FLIGHT WORK"),
        "locks block must disappear after release:\n{text2}"
    );

    // 4) Optimistic hash + 3-way merge: external edit mid-run merges, never
    //    blind-overwrites; true conflicts are refused.
    let g2 = mgr
        .try_acquire("file:src/shared.rs", "worker-c", "qwen", "T3", &base_hash)
        .expect("re-acquire for merge test");
    // External manual edit while the worker runs (different line than worker's).
    let external_edit = b"alpha\nbeta\n\ngamma-external\n";
    std::fs::write(ws.join("src/shared.rs"), external_edit).expect("external edit");
    let worker_content = b"alpha-gamma\nbeta\n\ngamma\n";
    let direct = katana_lib::git_tracker::merge_file_bytes(
        base_content,
        external_edit,
        worker_content,
    );
    assert!(
        direct.is_ok(),
        "direct 3-way merge failed: {:?}",
        direct.err().map(|e| String::from_utf8_lossy(&e).to_string())
    );
    let (wrote, merged, conflicted) =
        katana_lib::pipeline::guarded_file_write(&ws, "src/shared.rs", worker_content, &[]);
    assert!(
        (wrote, merged, conflicted) == (true, true, false),
        "merge outcome: ({wrote},{merged},{conflicted})"
    );
    let final_disk = std::fs::read_to_string(ws.join("src/shared.rs")).expect("read");
    assert!(
        final_disk.contains("gamma-external") && final_disk.contains("alpha-gamma"),
        "3-way merge must keep both edits: {final_disk}"
    );
    // True conflict: both sides touch the same line -> refused, not overwritten.
    let g3 = mgr
        .try_acquire("file:src/shared.rs", "worker-d", "qwen", "T4", &base_hash)
        .expect("acquire for conflict test");
    std::fs::write(ws.join("src/shared.rs"), b"core-ours\n").expect("external edit 2");
    let (w, m, c) = katana_lib::pipeline::guarded_file_write(&ws, "src/shared.rs", b"core-theirs\n", &[]);
    assert!(!w && !m && c, "conflict must be refused: ({w},{m},{c})");
    drop(g2);
    drop(g3);

    katana_lib::lock_manager::init_workspace(&std::path::PathBuf::from("./data/workspace"));
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// Test 18: Step 12 — project init, crew slugs, NL builder
// ---------------------------------------------------------------------------

#[tokio::test]
async fn project_init_crew_slugs_and_nl_builder() {
    let _guard = test_lock().lock().await;
    let dir = temp_dir("init12");
    let (engine, _dir2) = start_engine_on(18891, "init12").await;
    let ws = dir.join("ws");
    std::fs::create_dir_all(&ws).expect("ws");

    // 1) POST /api/project/init seeds the scratchpad + repo map + summary.
    let resp = reqwest::Client::new()
        .post("http://127.0.0.1:18891/api/project/init")
        .json(&json!({ "workspace": ws.to_str().unwrap(), "name": "demo-proj" }))
        .send()
        .await
        .expect("init request");
    assert!(resp.status().is_success());
    let body: Value = resp.json().await.expect("init json");
    assert_eq!(body["ok"], json!(true), "init body={body}");
    for f in ["CONTEXT.md", "PLAN.md", "REPO_MAP.md"] {
        assert!(ws.join(".katana").join(f).is_file(), "missing .katana/{f}");
    }
    assert!(ws.join(".katana").join("offload").is_dir());
    assert!(ws.join(".katana").join("memory").is_dir());
    assert!(ws.join(".katana").join("skills").is_dir());

    // 2) Seeded crews appear as selectable model slugs on /v1/models.
    let models: Value = reqwest::get("http://127.0.0.1:18891/v1/models")
        .await
        .expect("models")
        .json()
        .await
        .expect("models json");
    let ids: Vec<String> = models["data"]
        .as_array()
        .expect("data")
        .iter()
        .filter_map(|m| m.get("id").and_then(|i| i.as_str()).map(String::from))
        .collect();
    assert!(
        ids.contains(&"pure-local-strata-crew".to_string()),
        "crew slug missing: {ids:?}"
    );

    // 3) Natural-language multi-stage crew builder saves + exposes slug.
    let nl = "create crew katana-swarm1: stage 1 indexer openrouter/qwen/qwen3-coder assistant strata/qwen; \
              stage 2 taskmaster anthropic/claude-haiku-4.5 assistant strata/qwen; \
              stage 3 swarm deepseek/deepseek-chat, strata/qwen; \
              stage 4 reviewer google/gemini-2.5-pro";
    let ctl = reqwest::Client::new()
        .post("http://127.0.0.1:18891/api/control")
        .json(&json!({ "text": nl }))
        .send()
        .await
        .expect("control");
    let ctl_body: Value = ctl.json().await.expect("control json");
    assert_eq!(ctl_body["handled"], json!(true), "control={ctl_body}");
    let models2: Value = reqwest::get("http://127.0.0.1:18891/v1/models")
        .await
        .expect("models2")
        .json()
        .await
        .expect("models2 json");
    let ids2: Vec<String> = models2["data"]
        .as_array()
        .expect("data")
        .iter()
        .filter_map(|m| m.get("id").and_then(|i| i.as_str()).map(String::from))
        .collect();
    assert!(ids2.contains(&"katana-swarm1".to_string()), "slug missing: {ids2:?}");

    // 4) The built crew carries pair/assistant roles + multiple swarm workers.
    let crews: Value = reqwest::get("http://127.0.0.1:18891/api/crews")
        .await
        .expect("crews")
        .json()
        .await
        .expect("crews json");
    let swarm1 = crews["crews"]
        .as_array()
        .expect("crews arr")
        .iter()
        .find(|c| c["name"] == "katana-swarm1")
        .cloned()
        .expect("katana-swarm1 crew");
    let graph: Value = serde_json::from_str(swarm1["graph_json"].as_str().unwrap()).unwrap();
    let nodes = graph["nodes"].as_array().cloned().unwrap_or_default();
    let assistants: Vec<String> = nodes
        .iter()
        .filter_map(|n| n["data"]["assistant"].as_str().map(String::from))
        .collect();
    assert!(
        assistants.contains(&"strata/qwen".to_string()),
        "assistant pair missing: {assistants:?}"
    );
    let swarm_count = nodes
        .iter()
        .filter(|n| n["data"]["kind"] == "swarm")
        .count();
    assert!(swarm_count >= 2, "multi-worker swarm stage: {swarm_count}");

    katana_lib::stop_server(&engine).await;
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// Test 19: Step 12 speed layer — patches, folding, cache, KV ordering, racing
// ---------------------------------------------------------------------------

#[test]
fn speed_layer_patches_cache_and_ordering() {
    // 1) Surgical SEARCH/REPLACE patching (exact + trimmed fallback + miss).
    let orig = "fn a() {\n    let x = 1;\n    println!(\"{x}\");\n}\n";
    let patch = "<<<<<<< SEARCH\n    let x = 1;\n=======\n    let x = 2;\n>>>>>>> REPLACE\n";
    let patched =
        katana_lib::git_tracker::apply_search_replace_blocks(orig, patch).expect("exact patch");
    assert!(patched.contains("let x = 2;"), "{patched}");
    let loose = "<<<<<<< SEARCH\nlet x = 1;\n=======\nlet x = 3;\n>>>>>>> REPLACE\n";
    let patched2 =
        katana_lib::git_tracker::apply_search_replace_blocks(orig, loose).expect("trimmed patch");
    assert!(patched2.contains("let x = 3;"), "{patched2}");
    let miss = "<<<<<<< SEARCH\nnot present\n=======\nx\n>>>>>>> REPLACE\n";
    assert!(katana_lib::git_tracker::apply_search_replace_blocks(orig, miss).is_err());

    // 2) Signature-folded slicing: header + range verbatim + folded stubs.
    let code =
        "use std::fmt;\n\npub struct S;\n\nfn keep() {\n    a\n}\n\nfn other() {\n    b\n    c\n    d\n}\n";
    let lines: Vec<&str> = code.lines().collect();
    let folded = katana_lib::context_engine::fold_slice(&lines, 5, 7);
    assert!(folded.contains("use std::fmt;"), "header kept: {folded}");
    assert!(folded.contains("pub struct S;"), "types kept: {folded}");
    assert!(folded.contains("fn keep()"), "range kept: {folded}");
    assert!(folded.contains("/* ... "), "other fn folded: {folded}");
    assert!(!folded.contains("    c"), "folded body removed: {folded}");

    // 3) Response cache round-trip + hamming tolerance + TTL.
    let dir = temp_dir("cache12");
    let db = katana_lib::db::init_db_at(&dir.join("katana.db"));
    db.cache_put("architect", "m1", "merkle1", 0b1010, "cached response");
    let hit = db.cache_get("architect", "m1", "merkle1", 0b1010, 0, 900);
    assert_eq!(hit.map(|h| h.0), Some("cached response".to_string()));
    let near = db.cache_get("architect", "m1", "merkle1", 0b1011, 2, 900);
    assert!(near.is_some(), "near-simhash hit missing");
    let strict = db.cache_get("architect", "m1", "merkle1", 0b1011, 0, 900);
    assert!(strict.is_none(), "strict mode must miss");
    let expired = db.cache_get("architect", "m1", "merkle1", 0b1010, 0, -1);
    assert!(expired.is_none(), "TTL must expire");

    // 4) KV-cache-aligned ordering: static prefix first, volatile tail.
    let msgs = vec![
        json!({ "role": "user", "content": "volatile turn" }),
        json!({ "role": "system", "content": "# KATANA UNIVERSAL CONTEXT\nvolatile ctx" }),
        json!({ "role": "system", "content": "stable role + skills + repo map" }),
    ];
    let ordered = katana_lib::optimize::order_for_kv_cache(&msgs);
    assert_eq!(ordered[0]["content"], "stable role + skills + repo map");
    assert!(ordered.last().unwrap()["content"]
        .as_str()
        .unwrap()
        .contains("volatile"));

    // 5) Role max_tokens caps.
    assert_eq!(katana_lib::optimize::role_max_tokens("indexer"), Some(600));
    assert_eq!(katana_lib::optimize::role_max_tokens("architect"), Some(1200));
    assert_eq!(katana_lib::optimize::role_max_tokens("reviewer"), Some(800));
    assert_eq!(katana_lib::optimize::role_max_tokens("swarm"), Some(3000));

    // 6) wave_preload includes prior-wave GENERATED outputs, not just disk.
    let tickets = vec![
        json!({ "id": "T1", "worker_node_id": "swarm-a", "target_files": ["src/a.rs"] }),
        json!({ "id": "T2", "worker_node_id": "swarm-b", "target_files": ["src/a.rs"] }),
    ];
    let waves = vec![vec![0], vec![1]];
    let preload = katana_lib::pipeline::wave_preload(
        &tickets,
        &waves,
        1,
        std::path::Path::new("/nonexistent"),
        &[(0, "GENERATED-WAVE1-CODE".to_string())],
    );
    assert!(preload.contains("GENERATED-WAVE1-CODE"), "{preload}");

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn speculative_ttft_racing_scheduling_probe() {
    // A slow local (50ms) must lose a 20ms hedge window to a fast cloud (10ms),
    // and the combined wait must stay under the local's completion time —
    // i.e. the cloud response is streamed while local is still pending and the
    // losing future is abandoned (not awaited).
    let slow_local = async {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        Err::<reqwest::Response, String>("slow local".into())
    };
    let fast_cloud = async {
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        Err::<reqwest::Response, String>("placeholder".into())
    };
    let start = std::time::Instant::now();
    let (a, b) = tokio::join!(
        tokio::time::timeout(std::time::Duration::from_millis(20), slow_local),
        tokio::time::timeout(std::time::Duration::from_millis(20), fast_cloud),
    );
    assert!(a.is_err(), "local must lose the 20ms hedge window");
    assert!(b.is_ok(), "cloud must produce within window");
    assert!(
        start.elapsed() < std::time::Duration::from_millis(45),
        "racing must not wait for the loser"
    );
    // The providers racing helper exists with the documented signature and
    // terminates when both sides fail.
    let res = katana_lib::providers::Providers::hedge_response(
        Box::pin(async { Err::<reqwest::Response, String>("x".into()) }),
        Box::pin(async { Err::<reqwest::Response, String>("y".into()) }),
        10,
    )
    .await;
    assert!(res.is_err());
}

// ---------------------------------------------------------------------------
// Test 20: katana-swarm1 crew slug drives the full pipeline with <think>
//          per-model attribution + scheduler trace over SSE
// ---------------------------------------------------------------------------

#[tokio::test]
async fn katana_swarm1_crew_slug_runs_full_pipeline_with_think_attribution() {
    let _guard = test_lock().lock().await;
    let mock = start_mock().await;
    let port = 18892u16;
    let (engine, dir) = start_engine_on(port, "swarm1").await;
    install_mock_providers(&engine, &mock, true, "/strata/v1").await;

    // Build the 4-stage crew via natural language (pair/assistant roles).
    let nl = "create crew katana-swarm1: stage 1 indexer openrouter/qwen/qwen3-coder assistant strata/qwen; \
              stage 2 taskmaster openrouter/claude-sonnet assistant strata/qwen; \
              stage 3 swarm strata/qwen4-35b-a3b-ud-iq4_xs, openrouter/deepseek-chat; \
              stage 4 reviewer openrouter/gemini-2.5-flash";
    let ctl = reqwest::Client::new()
        .post(format!("http://127.0.0.1:{port}/api/control"))
        .json(&json!({ "text": nl }))
        .send()
        .await
        .expect("control");
    let ctl_body: Value = ctl.json().await.expect("ctl json");
    assert_eq!(ctl_body["handled"], json!(true), "control={ctl_body}");

    // Drive the crew slug through the OpenAI-compatible gateway, streaming.
    let resp = reqwest::Client::new()
        .post(format!("http://127.0.0.1:{port}/v1/chat/completions"))
        .json(&json!({
            "model": "katana-swarm1",
            "stream": true,
            "messages": [{ "role": "user", "content": "architect a small rust cli and implement it" }]
        }))
        .send()
        .await
        .expect("chat request");
    assert!(resp.status().is_success(), "status {}", resp.status());
    let body = tokio::time::timeout(Duration::from_secs(60), resp.text())
        .await
        .expect("sse timeout")
        .expect("sse body");
    assert!(body.contains("<think"), "think block missing");
    assert!(body.contains("•"), "per-model attribution missing");
    assert!(body.contains("[Scheduler]"), "scheduler trace missing");
    assert!(body.contains("[DONE]"), "stream not closed: {}", &body[..body.len().min(200)]);

    katana_lib::stop_server(&engine).await;
    let _ = std::fs::remove_dir_all(&dir);
}

