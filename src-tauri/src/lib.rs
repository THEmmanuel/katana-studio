use serde::Serialize;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::Arc;
use tauri::State;

pub mod cli;
pub mod context_engine;
pub mod desktop_operator;
pub mod control;
pub mod db;
pub mod events;
pub mod git_tracker;
pub mod harness;
pub mod lock_manager;
pub mod mcp_hub;
pub mod optimize;
pub mod pipeline;
pub mod pi_bridge;
pub mod providers;
pub mod router;
pub mod reasoning;
pub mod server;
pub mod sse;
pub mod tools;

use db::Db;
use events::EventBus;
use mcp_hub::McpHub;
use providers::Providers;

#[derive(Serialize, Clone)]
pub struct SessionStatus {
    pub endpoint: String,
    pub strata_connected: bool,
    pub strata_model: String,
    pub local_split: u32,
    pub saved_tokens: String,
    pub session_cost: String,
    pub session_live: bool,
    pub active_roles: u32,
    pub crew: String,
}

pub struct ServerControl {
    pub shutdown_tx: Option<tokio::sync::oneshot::Sender<()>>,
    pub handle: Option<tokio::task::JoinHandle<()>>,
    pub running: bool,
    pub port: u16,
}

/// Live state for the swarm pipeline (breakpoint pause/resume + rerun context).
pub struct PipelineControl {
    pub running: bool,
    pub paused_at: Option<String>,
    pub resume_tx: Option<tokio::sync::oneshot::Sender<Value>>,
    pub blueprint: Option<Value>,
    pub max_rounds: u32,
    pub last_task: Option<String>,
    pub last_blueprint: Option<String>,
}

pub struct Engine {
    pub db: Db,
    pub providers: Providers,
    pub mcp: McpHub,
    pub skills_dir: PathBuf,
    /// Shared swarm read/write ledger (jcode-style stale-read invalidation +
    /// per-file write mutexes) used by the native harness file tools.
    pub ledger: harness::ledger::WorkspaceLedger,
    pub server: tokio::sync::Mutex<ServerControl>,
    pub current_session: tokio::sync::Mutex<String>,
    pub bus: EventBus,
    pub pipeline: tokio::sync::Mutex<PipelineControl>,
    /// Step 13: global kill switch signalled by POST /api/server/shutdown.
    /// The headless CLI monitor's serve loop selects on it alongside its own
    /// oneshot, so the monitor's KILL SERVER button (`x`) stops the gateway
    /// even when the server was started by `katana start`.
    pub shutdown_notify: Arc<tokio::sync::Notify>,
}

fn format_k_tokens(n: i64) -> String {
    if n >= 1000 {
        format!("{:.1}k tok", n as f64 / 1000.0)
    } else {
        format!("{} tok", n)
    }
}

/// Compute live session status from the DB + server state + a Strata health ping.
pub async fn compute_session_status(engine: &Engine) -> SessionStatus {
    let strata = engine.db.provider_by_name("strata");
    let strata_connected = match &strata {
        Some(p) => engine.providers.health(p).await,
        None => false,
    };
    let strata_model = engine
        .db
        .roster_for_role("swarm")
        .first()
        .map(|r| r.model_slug.clone())
        .unwrap_or_else(|| "qwen4-35b-a3b-ud-iq4_xs".into());

    let sid = engine.current_session.lock().await.clone();
    let (_prompt, _completion, saved, cost) = engine.db.usage_totals(&sid);
    let (local, total) = engine.db.token_split(&sid);
    let local_split = if total > 0 {
        ((local as f64 / total as f64) * 100.0).round() as u32
    } else {
        82
    };

    let running = engine.server.lock().await.running;

    SessionStatus {
        endpoint: "http://localhost:8787/v1".into(),
        strata_connected,
        strata_model,
        local_split: local_split.min(100),
        saved_tokens: format_k_tokens(saved),
        session_cost: format!("${:.2}", cost),
        session_live: running,
        active_roles: engine.db.all_roster().len() as u32,
        crew: engine
            .db
            .get_setting("active_crew")
            .unwrap_or_else(|| "Hybrid Architect + Local Strata Swarm".into()),
    }
}

pub async fn start_server(engine: Arc<Engine>) -> Result<(), String> {
    let mut ctrl = engine.server.lock().await;
    if ctrl.running {
        return Ok(());
    }
    let port = ctrl.port;
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port))
        .await
        .map_err(|e| format!("bind {}:{} failed: {}", "127.0.0.1", port, e))?;
    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    let app = server::router(engine.clone());
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app)
            .with_graceful_shutdown(async move {
                let _ = rx.await;
            })
            .await;
    });
    ctrl.shutdown_tx = Some(tx);
    ctrl.handle = Some(handle);
    ctrl.running = true;
    Ok(())
}

pub async fn stop_server(engine: &Engine) {
    let mut ctrl = engine.server.lock().await;
    if let Some(tx) = ctrl.shutdown_tx.take() {
        let _ = tx.send(());
    }
    if let Some(h) = ctrl.handle.take() {
        let _ = h.await;
    }
    ctrl.running = false;
}

// ---- Tauri commands ----

#[tauri::command]
fn get_app_status() -> Value {
    json!({
        "name": "KATANA Studio",
        "version": env!("CARGO_PKG_VERSION"),
        "engine": "strata-core v0.9.4",
        "proxy": "orch v0.1.0",
        "platform": std::env::consts::OS
    })
}

#[tauri::command]
async fn get_session_status(state: State<'_, Arc<Engine>>) -> Result<SessionStatus, String> {
    Ok(compute_session_status(&state).await)
}

#[tauri::command]
async fn toggle_session(state: State<'_, Arc<Engine>>) -> Result<SessionStatus, String> {
    let eng = state.inner().clone();
    let running = eng.server.lock().await.running;
    if running {
        stop_server(&eng).await;
    } else if let Err(e) = start_server(eng.clone()).await {
        tracing::warn!("server start failed: {}", e);
    }
    Ok(compute_session_status(&eng).await)
}

#[tauri::command]
fn copy_endpoint() -> String {
    "http://localhost:8787/v1".into()
}

#[tauri::command]
fn get_initial_graph(state: State<'_, Arc<Engine>>) -> Value {
    match state.db.crew_by_name("Hybrid Architect + Local Strata Swarm") {
        Some(crew) => serde_json::from_str(&crew.graph_json).unwrap_or(json!({"nodes":[],"edges":[]})),
        None => json!({"nodes":[],"edges":[]}),
    }
}

#[tauri::command]
async fn list_providers(state: State<'_, Arc<Engine>>) -> Result<Value, String> {
    Ok(json!({ "providers": state.db.list_providers() }))
}

#[tauri::command]
async fn run_pipeline(
    state: State<'_, Arc<Engine>>,
    task: String,
    crew: Option<String>,
) -> Result<Value, String> {
    let eng = state.inner().clone();
    let crew_name =
        crew.unwrap_or_else(|| "Hybrid Architect + Local Strata Swarm".into());
    let graph_value = eng
        .db
        .crew_by_name(&crew_name)
        .map(|c| {
            serde_json::from_str::<Value>(&c.graph_json)
                .unwrap_or(json!({"nodes":[],"edges":[]}))
        })
        .unwrap_or(json!({"nodes":[],"edges":[]}));
    let graph = pipeline::PipelineGraph::from_value(&graph_value);
    let sid = eng.current_session.lock().await.clone();
    eng.pipeline.lock().await.last_task = Some(task.clone());
    tauri::async_runtime::spawn(async move {
        let _ = pipeline::run_pipeline(eng, graph, task, sid).await;
    });
    Ok(json!({ "started": true }))
}

#[tauri::command]
async fn pipeline_resume(
    state: State<'_, Arc<Engine>>,
    blueprint: Option<Value>,
) -> Result<Value, String> {
    let mut ctrl = state.pipeline.lock().await;
    match ctrl.resume_tx.take() {
        Some(tx) => {
            let payload =
                blueprint.unwrap_or_else(|| ctrl.blueprint.clone().unwrap_or(json!({})));
            let _ = tx.send(payload);
            Ok(json!({ "resumed": true }))
        }
        None => Err("no active breakpoint".into()),
    }
}

#[tauri::command]
async fn pipeline_status(state: State<'_, Arc<Engine>>) -> Result<Value, String> {
    let ctrl = state.pipeline.lock().await;
    Ok(json!({
        "running": ctrl.running,
        "paused_at": ctrl.paused_at,
        "max_rounds": ctrl.max_rounds
    }))
}

#[tauri::command]
async fn provider_upsert(
    state: State<'_, Arc<Engine>>,
    name: String,
    base_url: String,
    api_key: String,
    enabled: bool,
) -> Result<Value, String> {
    state
        .db
        .upsert_provider(&name, &base_url, &api_key, enabled)
        .map_err(|e| e.to_string())?;
    Ok(json!({ "ok": true }))
}

#[tauri::command]
async fn provider_delete(state: State<'_, Arc<Engine>>, id: i64) -> Result<Value, String> {
    state.db.delete_provider(id);
    Ok(json!({ "ok": true }))
}

#[tauri::command]
async fn crew_save(
    state: State<'_, Arc<Engine>>,
    name: String,
    graph_json: String,
) -> Result<Value, String> {
    state.db.upsert_crew(&name, &graph_json);
    Ok(json!({ "ok": true }))
}

/// Build the shared orchestration engine (DB + providers + MCP hub + event bus).
/// Used by both the GUI (`run`) and the headless CLI (`katana start local monitor`).
pub fn build_engine() -> Arc<Engine> {
    engine_from(db::init_db(), db::skills_dir())
}

/// Build an engine around an explicit data directory. Tests and portable installs use
/// this so they never touch the user's real `katana.db`.
pub fn build_engine_at(data_dir: &std::path::Path) -> Arc<Engine> {
    let _ = std::fs::create_dir_all(data_dir);
    engine_from(
        db::init_db_at(&data_dir.join("katana.db")),
        data_dir.join("skills"),
    )
}

fn engine_from(database: db::Db, skills_dir: PathBuf) -> Arc<Engine> {
    // Default the active session to the most recent one (falls back to katana-main).
    let initial_session =
        database.latest_session_id().unwrap_or_else(|| "katana-main".to_string());

    // 8192: per-token ContentDelta/Thought events flow through this bus during
    // long generations; 512 overflowed and lagging receivers dropped events.
    let bus = EventBus::new(8192);
    // Desktop operator emits BreakpointPaused/NodeStatus over the shared bus.
    desktop_operator::init_bus(&bus);
    // Lock manager broadcasts LocksUpdated over the same bus.
    lock_manager::init_bus(&bus);
    Arc::new(Engine {
        db: database,
        providers: Providers::new(),
        mcp: McpHub::new(),
        skills_dir,
        ledger: harness::ledger::WorkspaceLedger::default(),
        server: tokio::sync::Mutex::new(ServerControl {
            shutdown_tx: None,
            handle: None,
            running: false,
            port: 8787,
        }),
        current_session: tokio::sync::Mutex::new(initial_session),
        bus,
        pipeline: tokio::sync::Mutex::new(PipelineControl {
            running: false,
            paused_at: None,
            resume_tx: None,
            blueprint: None,
            max_rounds: 3,
            last_task: None,
            last_blueprint: None,
        }),
        shutdown_notify: Arc::new(tokio::sync::Notify::new()),
    })
}

pub fn run() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info,katana=info".into()),
        )
        .init();

    let engine = build_engine();
    let engine_for_setup = engine.clone();

    tauri::Builder::default()
        .manage(engine)
        .setup(move |_app| {
            let eng = engine_for_setup.clone();
            tauri::async_runtime::spawn(async move {
                if let Err(e) = start_server(eng).await {
                    tracing::warn!("orchestrator server not started: {}", e);
                }
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            get_app_status,
            get_session_status,
            toggle_session,
            copy_endpoint,
            get_initial_graph,
            list_providers,
            run_pipeline,
            pipeline_resume,
            pipeline_status,
            provider_upsert,
            provider_delete,
            crew_save
        ])
        .run(tauri::generate_context!())
        .expect("error while running KATANA Studio");
}

#[cfg(test)]
mod gui_bundle {
    /// `v` in the monitor (and `katana app`) opens the desktop window. Tauri
    /// picks between the Vite dev URL and the embedded `ui/dist` bundle at
    /// compile time: without the `custom-protocol` feature it emits
    /// `cargo:dev=true`, the window points at http://localhost:5173 and shows
    /// a "can't load" page whenever no dev server is running. `Cargo.toml`
    /// enables the feature by default; this test fails loudly if that is ever
    /// dropped (e.g. `--no-default-features`).
    #[test]
    fn studio_window_uses_embedded_assets() {
        assert!(
            !tauri::is_dev(),
            "tauri was compiled in dev mode: enable the `custom-protocol` feature \
             so the Studio window loads the embedded ui/dist bundle instead of devUrl"
        );
    }
}
