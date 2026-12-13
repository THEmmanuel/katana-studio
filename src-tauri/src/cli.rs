//! Headless CLI mode for KATANA Studio: `katana start local monitor`.
//!
//! `katana.exe` runs as the GUI desktop app when launched with no arguments, and as
//! a full headless CLI when subcommands are passed. This module implements:
//!
//! ```text
//! katana start local monitor [--port 8787] [--local-model <slug>]
//!                            [--cloud-model <slug>] [--openrouter-key <key>]
//!                            [--launch-strata]
//! ```
//!
//! It loads `.env`, upserts the OpenRouter key into `katana.db` (auto-enabling the
//! cloud provider), verifies Strata (local Qwen) reachability with startup
//! diagnostics, registers both models in the active session roster, starts the
//! OpenAI-compatible Axum gateway, and renders a live refreshing terminal dashboard
//! of routed requests, Local-vs-Cloud split, and Tokens Saved.

use crate::db::Db;
use crate::events::OrchEvent;
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::io::Write;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const DEFAULT_PORT: u16 = 8787;
const DEFAULT_CLOUD_MODEL: &str = "google/gemini-2.5-flash";
const DEFAULT_LOCAL_MODEL: &str = "qwen4-35b-a3b-ud-iq4_xs";
const OPENROUTER_BASE: &str = "https://openrouter.ai/api/v1";

// ---------------------------------------------------------------------------
// Console handling (release builds use the `windows` subsystem: no console)
// ---------------------------------------------------------------------------

/// Re-attach to the parent terminal so CLI output is visible when the GUI-subsystem
/// binary is launched from a shell. If no parent console exists (e.g. double-click
/// from Explorer), allocate a fresh console window instead.
pub fn attach_parent_console() {
    #[cfg(windows)]
    {
        const ATTACH_PARENT_PROCESS: u32 = 0xFFFF_FFFF;
        const CP_UTF8: u32 = 65001;
        const STD_INPUT_HANDLE: u32 = -10i32 as u32;
        const STD_OUTPUT_HANDLE: u32 = -11i32 as u32;
        const STD_ERROR_HANDLE: u32 = -12i32 as u32;
        unsafe extern "system" {
            fn AttachConsole(pid: u32) -> i32;
            fn AllocConsole() -> i32;
            fn GetConsoleWindow() -> *mut std::ffi::c_void;
            fn GetStdHandle(which: u32) -> *mut std::ffi::c_void;
            fn GetConsoleMode(handle: *mut std::ffi::c_void, mode: *mut u32) -> i32;
            fn SetConsoleOutputCP(cp: u32) -> i32;
            fn SetConsoleCP(cp: u32) -> i32;
        }

        /// A handle is a console only if `GetConsoleMode` accepts it.
        /// Pipes, files, and NUL all fail, so this distinguishes "interactive
        /// terminal" from "somebody is talking to us over stdio".
        unsafe fn is_console_handle(handle: *mut std::ffi::c_void) -> bool {
            let mut mode: u32 = 0;
            !handle.is_null() && handle as isize != -1 && GetConsoleMode(handle, &mut mode) != 0
        }

        unsafe {
            // If a shell, an IDE, or an MCP client is driving us through pipes or
            // files, then stdin/stdout *are* that channel. FreeConsole/AllocConsole
            // rebind the standard handles, which silently severs it: the JSON-RPC
            // client then reports a dead server while this process is still running.
            // So when stdio is redirected, leave it strictly alone.
            let stdio_redirected = !is_console_handle(GetStdHandle(STD_INPUT_HANDLE))
                || !is_console_handle(GetStdHandle(STD_OUTPUT_HANDLE))
                || !is_console_handle(GetStdHandle(STD_ERROR_HANDLE));
            if stdio_redirected {
                return;
            }
            if GetConsoleWindow().is_null()
                && AttachConsole(ATTACH_PARENT_PROCESS) == 0
            {
                // Truly detached (e.g. double-clicked from Explorer): give it a window.
                let _ = AllocConsole();
            }
            // The dashboard frame uses box-drawing glyphs; without this the console
            // decodes our UTF-8 bytes with the OEM code page and shows "â”Œâ”€â”€".
            let _ = SetConsoleOutputCP(CP_UTF8);
            let _ = SetConsoleCP(CP_UTF8);
        }
    }
}

// ---------------------------------------------------------------------------
// Argument parsing
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct MonitorArgs {
    port: u16,
    local_model: Option<String>,
    cloud_model: String,
    openrouter_key: Option<String>,
    launch_strata: bool,
    // --- Strata-style read-only client controls -----------------------------
    /// Gateway root to attach to (`--url`); falls back to KATANA_URL, then 127.0.0.1:<port>.
    url: Option<String>,
    /// Saved read-only connection name (`--connection`).
    connection: Option<String>,
    /// Environment variable holding the bearer credential (`--credential-env`).
    credential_env: Option<String>,
    /// Per-request timeout in seconds (`--timeout`, Strata default 3).
    timeout_secs: f64,
    /// Print one snapshot and exit instead of starting the TUI (`--once`).
    once: bool,
    /// Machine-readable output (`--output json` / `--json`).
    json: bool,
    /// Suppress one-shot informational chatter (`--quiet`).
    quiet: bool,
    /// Colour policy: auto | always | never (`--color`).
    color: String,
    /// Glyph set: auto | unicode | braille | ascii (`--glyphs`).
    glyphs: String,
    /// Theme: auto | dark | light | terminal (`--theme`).
    theme: String,
    /// Refresh period in seconds (`--interval`, Strata default 1.0).
    interval_secs: f64,
    /// Recent requests kept on screen (`--requests`, Strata default 12).
    requests: usize,
    /// Opt in to the DB-writing startup (key upsert + roster seeding). Without it the
    /// monitor stays read-only, matching `strata monitor`.
    bootstrap: bool,
    /// Attach to a reachable gateway when one exists. `katana start` clears this so
    /// it always binds its own server instead of silently observing someone else's.
    attach: bool,
}

pub fn print_help() {
    println!(
        "KATANA Studio v{}\n\
         \n\
         USAGE:\n\
         \x20  katana                            Launch the GUI desktop app\n\
         \x20  katana app | launch | open        Launch the desktop window (detached)\n\
         \x20  katana start local monitor [OPT]  Headless gateway + live monitor\n\
         \x20  katana monitor [OPT]              Alias for the line above (headless: no window)\n\
         \x20  katana start [OPT]                 Provision crew + serve + dashboard\n\
         \x20  katana do \"<instruction>\"        Natural-language Studio control command\n\
         \x20  katana crew list                  List crews\n\
         \x20  katana crew use <name>            Switch the active crew\n\
         \x20  katana crew add-node --crew <name> --role <role> --model <slug>\n\
         \x20  katana use <name>                 Alias for `crew use`\n\
         \x20  katana providers list             List providers\n\
         \x20  katana providers add --name <n> --base-url <u> --api-key <k> [--disabled]\n\
         \n\
         OPTIONS for `start local monitor`:\n\
         \x20  --port <port>            Gateway port (default {})\n\
         \x20  --local-model <slug>     Local Strata/Qwen model (default: active Strata model)\n\
         \x20  --cloud-model <slug>     Cloud model via OpenRouter (default {})\n\
         \x20  --openrouter-key <key>   Upsert into katana.db + enable OpenRouter\n\
         \x20  --launch-strata          Auto-launch `strata serve` if Strata is down and on PATH\n\
         \x20\n\
         ATTACH FIRST (read-only by default, like `strata monitor`):\n\
         \x20  --url <root>             Attach to a running gateway instead of starting one\n\
         \x20  --connection NAME        Saved read-only connection name\n\
         \x20  --credential-env NAME    Env var holding the bearer credential (never stored)\n\
         \x20  --timeout SECS           Per-request timeout (default 3)\n\
         \x20  --once                   Print one snapshot and exit (no TUI)\n\
         \x20  --output human|json      Snapshot format; --json is an alias\n\
         \x20  --quiet                  Suppress one-shot informational output\n\
         \x20  --bootstrap              Opt IN to writing katana.db (key upsert + roster seeding)\n\
         \x20  --theme auto|dark|light|terminal\n\
         \x20  --color auto|always|never\n\
         \x20  --glyphs auto|unicode|braille|ascii   (ascii/solid avoid conhost empty boxes)\n\
         \x20  --interval SECS          Refresh period (default 1)\n\
         \x20  --requests N             Recent requests kept on screen (default 12)\n\
         \n\
         Monitor defaults (port / local model / cloud model) are stored in katana.db and\n\
         can be edited in KATANA Studio > Monitor Settings. Flags override those defaults.\n",
        env!("CARGO_PKG_VERSION"),
        DEFAULT_PORT,
        DEFAULT_CLOUD_MODEL
    );
}

/// Entry point for CLI mode. Returns the process exit code.
pub fn run_cli() -> i32 {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() {
        print_help();
        return 0;
    }
    if matches!(args[0].as_str(), "-h" | "--help" | "help") {
        print_help();
        return 0;
    }

    match args[0].as_str() {
        "init" => {
            let mut workspace = None;
            let mut name = None;
            let mut key = None;
            let mut i = 1;
            while i < args.len() {
                match args[i].as_str() {
                    "--workspace" | "-w" => {
                        if i + 1 < args.len() {
                            workspace = Some(args[i + 1].clone());
                            i += 1;
                        }
                    }
                    "--name" | "-n" => {
                        if i + 1 < args.len() {
                            name = Some(args[i + 1].clone());
                            i += 1;
                        }
                    }
                    "--openrouter-key" | "-k" => {
                        if i + 1 < args.len() {
                            key = Some(args[i + 1].clone());
                            i += 1;
                        }
                    }
                    other => {
                        eprintln!("katana init: unknown argument {other}");
                        return 2;
                    }
                }
                i += 1;
            }
            let db = crate::db::init_db();
            match crate::context_engine::project_init(
                &db,
                workspace.as_deref(),
                name.as_deref(),
                key.as_deref(),
            ) {
                Ok(summary) => {
                    println!("{}", summary["summary"].as_str().unwrap_or(""));
                    // Best-effort: mirror onto a live daemon if one is running.
                    let rt = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                        .ok();
                    if let Some(rt) = rt {
                        rt.block_on(async {
                            let client = reqwest::Client::new();
                            let _ = client
                                .post("http://127.0.0.1:8787/api/project/init")
                                .json(&serde_json::json!({
                                    "workspace": workspace,
                                    "name": name,
                                    "openrouter_key": key,
                                }))
                                .timeout(std::time::Duration::from_millis(1500))
                                .send()
                                .await;
                        });
                    }
                    0
                }
                Err(e) => {
                    eprintln!("katana init failed: {e}");
                    1
                }
            }
        }
        // Short spelling of `start local monitor`; both funnel into `run_monitor`.
        "monitor" => run_monitor(&args),
        "start" => {
            if args.len() >= 3 && args[1] == "local" && args[2] == "monitor" {
                run_monitor(&args)
            } else {
                // Bare `katana start [OPT]`: provision the crew, bind the gateway
                // and show the dashboard in this console.
                run_start(&args[1..])
            }
        }
        "app" | "launch" | "open" | "gui" => match launch_gui() {
            Ok(_) => {
                println!("[katana] launched KATANA Studio desktop window.");
                0
            }
            Err(e) => {
                eprintln!("katana: {e}");
                1
            }
        },
        "do" | "control" => {
            let text = args[1..].join(" ");
            if text.trim().is_empty() {
                eprintln!("katana: `do` requires an instruction, e.g. katana do \"add claude haiku to Hybrid Architect swarm\"");
                return 2;
            }
            block_on(async move {
                match cli_do(&text).await {
                    Ok(msg) => {
                        println!("{msg}");
                        0
                    }
                    Err(e) => {
                        eprintln!("katana: {e}");
                        1
                    }
                }
            })
        }
        "crew" => block_on(crew_command(&args[1..])),
        "use" => {
            let name = args[1..].join(" ");
            if name.trim().is_empty() {
                eprintln!("katana: `use` requires a crew name (katana crew list)");
                return 2;
            }
            block_on(async move {
                match cli_crew_use(&name).await {
                    Ok(msg) => {
                        println!("{msg}");
                        0
                    }
                    Err(e) => {
                        eprintln!("katana: {e}");
                        1
                    }
                }
            })
        }
        "providers" => block_on(providers_command(&args[1..])),
        _ => {
            unknown_command(&args);
            2
        }
    }
}

fn unknown_command(args: &[String]) {
    // `args` may be empty or single-word; `join` avoids the panic on `args[0]` and
    // the stray trailing space the old `'{} {}'` format produced ("'monitor '").
    let cmd = args.join(" ");
    eprintln!(
        "katana: unknown command '{}' (try `katana --help`)",
        cmd.trim()
    );
    print_help();
}

fn block_on<F: std::future::Future<Output = i32>>(fut: F) -> i32 {
    match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt.block_on(fut),
        Err(e) => {
            eprintln!("katana: failed to start tokio runtime: {}", e);
            1
        }
    }
}

fn monitor_settings_defaults() -> (u16, Option<String>, String, bool) {
    let db = crate::db::init_db();
    let port = db
        .get_setting("monitor_port")
        .and_then(|v| v.trim().parse::<u16>().ok())
        .unwrap_or(DEFAULT_PORT);
    let local = db
        .get_setting("monitor_local_model")
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty());
    let cloud = db
        .get_setting("monitor_cloud_model")
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| DEFAULT_CLOUD_MODEL.to_string());
    let launch = db
        .get_setting("monitor_launch_strata")
        .map(|v| v == "true" || v == "1")
        .unwrap_or(false);
    (port, local, cloud, launch)
}

fn run_monitor(args: &[String]) -> i32 {
    // Studio-editable defaults live in katana.db (settings: monitor_*). Explicit CLI
    // flags below still take precedence, so headless users are never locked out.
    let (default_port, default_local, default_cloud, default_launch) = monitor_settings_defaults();
    let mut cfg = MonitorArgs {
        port: default_port,
        local_model: default_local,
        cloud_model: default_cloud,
        openrouter_key: None,
        launch_strata: default_launch,
        url: None,
        connection: None,
        credential_env: None,
        timeout_secs: 3.0,
        once: false,
        json: false,
        quiet: false,
        color: "auto".into(),
        glyphs: "auto".into(),
        theme: "auto".into(),
        interval_secs: 1.0,
        requests: 12,
        bootstrap: false,
        attach: true,
    };
    // The two spellings arrive with different leading tokens (`start local monitor`
    // vs the `monitor` alias), so start at the first `--flag` instead of a fixed
    // offset — otherwise `katana monitor --port 9000` would drop the flag.
    let mut i = args
        .iter()
        .position(|a| a.starts_with("--"))
        .unwrap_or(args.len());
    while i < args.len() {
        let value = |i: &mut usize| -> Option<String> {
            *i += 1;
            args.get(*i).cloned()
        };
        match args[i].as_str() {
            "--port" => match value(&mut i) {
                Some(p) => match p.parse::<u16>() {
                    Ok(n) => cfg.port = n,
                    Err(_) => {
                        eprintln!("katana: --port expects a number, got '{}'", p);
                        return 2;
                    }
                },
                None => {
                    eprintln!("katana: --port requires a value");
                    return 2;
                }
            },
            "--local-model" => match value(&mut i) {
                Some(v) => cfg.local_model = Some(v),
                None => {
                    eprintln!("katana: --local-model requires a value");
                    return 2;
                }
            },
            "--cloud-model" => match value(&mut i) {
                Some(v) => cfg.cloud_model = v,
                None => {
                    eprintln!("katana: --cloud-model requires a value");
                    return 2;
                }
            },
            "--openrouter-key" => match value(&mut i) {
                Some(v) => cfg.openrouter_key = Some(v),
                None => {
                    eprintln!("katana: --openrouter-key requires a value");
                    return 2;
                }
            },
            "--launch-strata" => cfg.launch_strata = true,
            // --- Strata-style client flags -----------------------------------
            "--url" => cfg.url = value(&mut i),
            "--connection" => cfg.connection = value(&mut i),
            "--credential-env" => cfg.credential_env = value(&mut i),
            "--once" => cfg.once = true,
            "--json" => cfg.json = true,
            "--quiet" => cfg.quiet = true,
            "--bootstrap" => cfg.bootstrap = true,
            "--timeout" => match value(&mut i) {
                Some(v) => match v.parse::<f64>() {
                    Ok(t) if t > 0.0 => cfg.timeout_secs = t,
                    _ => {
                        eprintln!("katana: --timeout expects seconds greater than 0, got '{v}'");
                        return 2;
                    }
                },
                None => {
                    eprintln!("katana: --timeout requires a value");
                    return 2;
                }
            },
            "--interval" => match value(&mut i) {
                Some(v) => match v.parse::<f64>() {
                    Ok(t) if t > 0.0 => cfg.interval_secs = t,
                    _ => {
                        eprintln!("katana: --interval expects seconds greater than 0, got '{v}'");
                        return 2;
                    }
                },
                None => {
                    eprintln!("katana: --interval requires a value");
                    return 2;
                }
            },
            "--requests" => match value(&mut i) {
                Some(v) => match v.parse::<usize>() {
                    Ok(n) => cfg.requests = n,
                    Err(_) => {
                        eprintln!("katana: --requests expects a whole number, got '{v}'");
                        return 2;
                    }
                },
                None => {
                    eprintln!("katana: --requests requires a value");
                    return 2;
                }
            },
            "--output" => match value(&mut i) {
                Some(v) if v.eq_ignore_ascii_case("json") => cfg.json = true,
                Some(v) if v.eq_ignore_ascii_case("human") => cfg.json = false,
                Some(v) => {
                    eprintln!("katana: --output expects human or json, got '{v}'");
                    return 2;
                }
                None => {
                    eprintln!("katana: --output requires a value");
                    return 2;
                }
            },
            "--theme" => match value(&mut i) {
                Some(v) => {
                    let lv = v.to_ascii_lowercase();
                    if ["auto", "dark", "light", "terminal"].contains(&lv.as_str()) {
                        cfg.theme = lv;
                    } else {
                        eprintln!("katana: --theme expects auto|dark|light|terminal, got '{v}'");
                        return 2;
                    }
                }
                None => {
                    eprintln!("katana: --theme requires a value");
                    return 2;
                }
            },
            "--color" => match value(&mut i) {
                Some(v) => {
                    let lv = v.to_ascii_lowercase();
                    if ["auto", "always", "never"].contains(&lv.as_str()) {
                        cfg.color = lv;
                    } else {
                        eprintln!("katana: --color expects auto|always|never, got '{v}'");
                        return 2;
                    }
                }
                None => {
                    eprintln!("katana: --color requires a value");
                    return 2;
                }
            },
            "--glyphs" => match value(&mut i) {
                Some(v) => {
                    let lv = v.to_ascii_lowercase();
                    if ["auto", "unicode", "braille", "ascii", "solid", "legacy"]
                        .contains(&lv.as_str())
                    {
                        cfg.glyphs = lv;
                    } else {
                        eprintln!("katana: --glyphs expects auto|unicode|braille|ascii, got '{v}'");
                        return 2;
                    }
                }
                None => {
                    eprintln!("katana: --glyphs requires a value");
                    return 2;
                }
            },
            other => {
                eprintln!("katana start local monitor: unknown flag '{other}'");
                return 2;
            }
        }
        i += 1;
    }

    block_on(async move { monitor(cfg).await })
}

// ---------------------------------------------------------------------------
// Daemon-first control CLI
// ---------------------------------------------------------------------------

pub fn gateway_port() -> u16 {
    std::env::var("KATANA_PORT")
        .ok()
        .and_then(|v| v.parse::<u16>().ok())
        .unwrap_or(DEFAULT_PORT)
}

fn server_alive_on(port: u16) -> bool {
    let Ok(addr) = format!("127.0.0.1:{port}").parse() else {
        return false;
    };
    std::net::TcpStream::connect_timeout(&addr, Duration::from_millis(300)).is_ok()
}

async fn http_json(
    method: &str,
    port: u16,
    path: &str,
    body: Option<Value>,
) -> Result<Value, String> {
    let client = reqwest::Client::new();
    let url = format!("http://127.0.0.1:{port}{path}");
    let mut req = match method {
        "GET" => client.get(&url),
        "DELETE" => client.delete(&url),
        _ => client.post(&url),
    };
    if let Some(b) = body {
        req = req.json(&b);
    }
    let resp = req
        .timeout(Duration::from_secs(8))
        .send()
        .await
        .map_err(|e| format!("gateway request failed: {e}"))?;
    let status = resp.status();
    let v: Value = resp
        .json()
        .await
        .map_err(|e| format!("gateway returned bad json: {e}"))?;
    if !status.is_success() {
        let msg = v
            .pointer("/error/message")
            .and_then(|m| m.as_str())
            .unwrap_or("gateway request failed");
        return Err(msg.to_string());
    }
    Ok(v)
}

fn flag_value(args: &[String], name: &str) -> Option<String> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1).cloned())
}

/// Execute a natural-language control command against a specific gateway port.
/// Daemon-first: a live Studio/daemon receives the mutation and broadcasts an event;
/// otherwise the mutation is written directly to `katana.db` for the next launch.
pub async fn cli_do_on(text: &str, port: u16) -> Result<String, String> {
    if server_alive_on(port) {
        let v = http_json(
            "POST",
            port,
            "/api/control",
            Some(json!({ "text": text })),
        )
        .await?;
        if v.get("handled").and_then(|h| h.as_bool()).unwrap_or(false) {
            return Ok(v
                .get("message")
                .and_then(|m| m.as_str())
                .unwrap_or("Control applied.")
                .to_string());
        }
        // Not a control mutation: hand it to the live pipeline instead of dropping it.
        http_json(
            "POST",
            port,
            "/api/pipeline/run",
            Some(json!({ "task": text })),
        )
        .await?;
        return Ok(format!("No control intent; pipeline started for: {text}"));
    }

    load_dotenv();
    let engine = crate::build_engine();
    let outcome = crate::control::handle(&engine, text).await;
    if outcome.handled {
        Ok(outcome.message)
    } else {
        Err("not a Studio control command (gateway is not running, so pipeline mode is unavailable)".into())
    }
}

pub async fn cli_do(text: &str) -> Result<String, String> {
    cli_do_on(text, gateway_port()).await
}

pub async fn cli_crew_use_on(name: &str, port: u16) -> Result<String, String> {
    cli_do_on(&format!("switch crew to {}", name), port).await
}

pub async fn cli_crew_use(name: &str) -> Result<String, String> {
    cli_crew_use_on(name, gateway_port()).await
}

pub async fn cli_crew_add_node_on(
    crew: &str,
    role: &str,
    model: &str,
    port: u16,
) -> Result<String, String> {
    let text = if role.eq_ignore_ascii_case("swarm") || role.is_empty() {
        format!("add {} to {} swarm", model, crew)
    } else {
        format!("add {} as {} to {}", model, role, crew)
    };
    cli_do_on(&text, port).await
}

pub async fn cli_crew_add_node(
    crew: &str,
    role: &str,
    model: &str,
) -> Result<String, String> {
    cli_crew_add_node_on(crew, role, model, gateway_port()).await
}

pub async fn cli_crew_list_on(port: u16) -> Result<Vec<String>, String> {
    if server_alive_on(port) {
        let v = http_json("GET", port, "/api/crews", None).await?;
        return Ok(v
            .get("crews")
            .and_then(|c| c.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|c| c.get("name").and_then(|n| n.as_str()).map(String::from))
                    .collect()
            })
            .unwrap_or_default());
    }
    let db = crate::db::init_db();
    Ok(db.list_crews().into_iter().map(|c| c.name).collect())
}

pub async fn cli_provider_add_on(
    name: &str,
    base_url: &str,
    api_key: &str,
    enabled: bool,
    port: u16,
) -> Result<String, String> {
    if server_alive_on(port) {
        http_json(
            "POST",
            port,
            "/api/providers",
            Some(json!({
                "name": name,
                "base_url": base_url,
                "api_key": api_key,
                "enabled": enabled
            })),
        )
        .await?;
        return Ok(format!("Provider {name} saved via live gateway."));
    }
    let db = crate::db::init_db();
    db.upsert_provider(name, base_url, api_key, enabled)
        .map_err(|e| e.to_string())?;
    Ok(format!("Provider {name} saved to katana.db."))
}

pub async fn cli_provider_list_on(port: u16) -> Result<Vec<String>, String> {
    if server_alive_on(port) {
        let v = http_json("GET", port, "/api/providers", None).await?;
        return Ok(v
            .get("providers")
            .and_then(|p| p.as_array())
            .map(|arr| {
                arr.iter()
                    .map(|p| {
                        format!(
                            "{} -> {} [{}]",
                            p.get("name").and_then(|n| n.as_str()).unwrap_or("?"),
                            p.get("base_url").and_then(|n| n.as_str()).unwrap_or("?"),
                            if p.get("enabled").and_then(|e| e.as_bool()).unwrap_or(false) {
                                "enabled"
                            } else {
                                "disabled"
                            }
                        )
                    })
                    .collect()
            })
            .unwrap_or_default());
    }
    let db = crate::db::init_db();
    Ok(db
        .list_providers()
        .into_iter()
        .map(|p| {
            format!(
                "{} -> {} [{}]",
                p.name,
                p.base_url,
                if p.enabled { "enabled" } else { "disabled" }
            )
        })
        .collect())
}

async fn crew_command(args: &[String]) -> i32 {
    let port = gateway_port();
    let sub = args.first().map(|s| s.as_str()).unwrap_or("list");
    match sub {
        "list" => match cli_crew_list_on(port).await {
            Ok(names) => {
                if names.is_empty() {
                    println!("(no crews)");
                }
                for n in names {
                    println!("{n}");
                }
                0
            }
            Err(e) => {
                eprintln!("katana: {e}");
                1
            }
        },
        "use" => {
            let name = args[1..].join(" ");
            if name.trim().is_empty() {
                eprintln!("katana: crew use <name>");
                return 2;
            }
            match cli_crew_use_on(&name, port).await {
                Ok(m) => {
                    println!("{m}");
                    0
                }
                Err(e) => {
                    eprintln!("katana: {e}");
                    1
                }
            }
        }
        "add-node" => {
            let crew = flag_value(args, "--crew").unwrap_or_default();
            let role = flag_value(args, "--role").unwrap_or_else(|| "swarm".into());
            let model = flag_value(args, "--model").unwrap_or_default();
            if crew.trim().is_empty() || model.trim().is_empty() {
                eprintln!("katana: crew add-node --crew <name> --role <role> --model <slug>");
                return 2;
            }
            match cli_crew_add_node_on(&crew, &role, &model, port).await {
                Ok(m) => {
                    println!("{m}");
                    0
                }
                Err(e) => {
                    eprintln!("katana: {e}");
                    1
                }
            }
        }
        other => {
            eprintln!("katana: unknown crew subcommand '{}' (list|use|add-node)", other);
            2
        }
    }
}

async fn providers_command(args: &[String]) -> i32 {
    let port = gateway_port();
    let sub = args.first().map(|s| s.as_str()).unwrap_or("list");
    match sub {
        "list" => match cli_provider_list_on(port).await {
            Ok(rows) => {
                for r in rows {
                    println!("{r}");
                }
                0
            }
            Err(e) => {
                eprintln!("katana: {e}");
                1
            }
        },
        "add" => {
            let name = flag_value(args, "--name").unwrap_or_default();
            let base_url = flag_value(args, "--base-url").unwrap_or_default();
            let api_key = flag_value(args, "--api-key").unwrap_or_default();
            let enabled = !args.iter().any(|a| a == "--disabled");
            if name.trim().is_empty() || base_url.trim().is_empty() {
                eprintln!("katana: providers add --name <n> --base-url <u> --api-key <k> [--disabled]");
                return 2;
            }
            match cli_provider_add_on(&name, &base_url, &api_key, enabled, port).await {
                Ok(m) => {
                    println!("{m}");
                    0
                }
                Err(e) => {
                    eprintln!("katana: {e}");
                    1
                }
            }
        }
        other => {
            eprintln!("katana: unknown providers subcommand '{}' (list|add)", other);
            2
        }
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Load `.env` from the cwd and every ancestor directory (covers `D:\experiments\.env`
/// when running from the repo), plus the exe directory and its ancestors.
fn load_dotenv() {
    let _ = dotenvy::dotenv();
    if let Ok(cwd) = std::env::current_dir() {
        for dir in cwd.ancestors().take(6) {
            let _ = dotenvy::from_filename(dir.join(".env"));
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            for ancestor in dir.ancestors().take(6) {
                let _ = dotenvy::from_filename(ancestor.join(".env"));
            }
        }
    }
    // An installed build has no repo ancestors to walk, so without this the
    // credential is simply invisible whenever `katana` runs outside the project.
    // Honour an explicit path plus the two conventional per-user locations.
    let mut candidates: Vec<std::path::PathBuf> = Vec::new();
    if let Ok(p) = std::env::var("KATANA_ENV_FILE") {
        candidates.push(std::path::PathBuf::from(p));
    }
    if let Ok(la) = std::env::var("LOCALAPPDATA") {
        candidates.push(std::path::PathBuf::from(la).join("katana").join(".env"));
    }
    if let Ok(up) = std::env::var("USERPROFILE") {
        candidates.push(
            std::path::PathBuf::from(up)
                .join(".katana")
                .join(".env"),
        );
    }
    for c in candidates {
        let _ = dotenvy::from_filename(c);
    }
}

/// Launch the KATANA Studio desktop window detached from this CLI process.
fn launch_gui() -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| format!("cannot locate katana.exe: {e}"))?;
    let mut cmd = std::process::Command::new(exe);
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        cmd.creation_flags(CREATE_NEW_PROCESS_GROUP);
    }
    cmd.spawn()
        .map(|_| ())
        .map_err(|e| format!("failed to launch KATANA Studio: {e}"))
}

/// Non-blocking (thread-backed) stdin line read for the post-monitor console.
async fn read_line_async() -> std::io::Result<String> {
    tokio::task::spawn_blocking(|| {
        let mut line = String::new();
        std::io::stdin().read_line(&mut line)?;
        Ok::<String, std::io::Error>(line)
    })
    .await
    .unwrap_or_else(|e| Err(std::io::Error::new(std::io::ErrorKind::Other, e.to_string())))
}

/// Find an executable on PATH (checks .exe / .cmd / .bat suffixes on Windows).
fn find_on_path(name: &str) -> Option<std::path::PathBuf> {
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        for suffix in ["", ".exe", ".cmd", ".bat"] {
            let cand = dir.join(format!("{}{}", name, suffix));
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    None
}

/// Spawn `strata serve` detached (no extra console window on Windows).
fn spawn_strata_serve() -> bool {
    let Some(bin) = find_on_path("strata") else {
        return false;
    };
    #[cfg(windows)]
    let mut cmd = {
        let mut c = std::process::Command::new("cmd");
        c.args(["/C", bin.to_str().unwrap_or("strata"), "serve"]);
        c
    };
    #[cfg(not(windows))]
    let mut cmd = {
        let mut c = std::process::Command::new(bin);
        c.arg("serve");
        c
    };
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .is_ok()
}

/// Ensure a (provider, model) pair is registered in the roster for each role.
/// Stale rows for the same provider+role but a different slug are disabled so the
/// requested model wins routing.
fn ensure_roster(db: &Db, provider_name: &str, slug: &str, roles: &[&str]) {
    let Some(p) = db.provider_by_name(provider_name) else {
        return;
    };
    let existing = db.all_roster();
    for role in roles {
        let has = existing
            .iter()
            .any(|r| r.provider_id == p.id && r.role_tag == *role && r.model_slug == slug && r.enabled);
        if !has {
            for r in existing.iter().filter(|r| {
                r.provider_id == p.id && r.role_tag == *role && r.model_slug != slug && r.enabled
            }) {
                db.set_roster_enabled(r.id, false);
            }
            let _ = db.add_roster_model(p.id, slug, role);
        }
    }
}

/// UTC HH:MM:SS timestamp (no chrono dependency in this crate).
fn utc_hms() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() % 86_400)
        .unwrap_or(0);
    format!("{:02}:{:02}:{:02}", secs / 3600, (secs % 3600) / 60, secs % 60)
}

#[derive(Default)]
struct MonState {
    routes: VecDeque<String>,
    /// Active dashboard tab: 0=Overview 1=Routes 2=Models 3=Config 4=Help.
    tab: u8,
    /// Scroll offset for the route stream, counted in lines back from newest.
    scroll: usize,
    /// Where the cloud credential actually came from: "command line",
    /// "environment", "katana.db" or "missing". Populated once at startup.
    key_source: String,
    requests: usize,
    local_tokens: i64,
    cloud_tokens: i64,
    strata_ok: bool,
    openrouter_ok: bool,
    /// Per-model attribution for the CURRENT request: "provider/model" ->
    /// (hops, tokens, latency_ms sum, cost sum). Cleared on each
    /// externalRequestStarted so the breakdown summarizes one request.
    model_agg: std::collections::BTreeMap<String, (usize, i64, i64, f64)>,
    /// One-line feedback for the action keys (`l` local engine, `v` Studio),
    /// rendered under the overview header and above every page footer.
    note: String,
    /// True while a pressed `l` is waiting for Strata to answer; prevents a
    /// second keypress from spawning a duplicate `strata serve`.
    local_booting: bool,
}

// ---------------------------------------------------------------------------
// Dashboard rendering
// ---------------------------------------------------------------------------

fn health_tag(ok: bool) -> &'static str {
    if ok {
        "\x1b[1;32m● ONLINE \x1b[0m"
    } else {
        "\x1b[1;31m● OFFLINE\x1b[0m"
    }
}

// ---------------------------------------------------------------------------
// Dashboard pages (keys 1-5). Tab 0 is the classic overview, drawn by `render`.
// ---------------------------------------------------------------------------

/// Tab strip labels; the index is `MonState::tab`.
const TABS: [&str; 5] = ["OVERVIEW", "ROUTES", "MODELS", "CONFIG", "HELP"];

/// Renders the tab strip, highlighting the active tab.
fn tab_bar(active: u8) -> String {
    let mut out = String::new();
    for (i, name) in TABS.iter().enumerate() {
        if i as u8 == active {
            out.push_str(&format!("\x1b[1;30;46m {} {} \x1b[0m", i + 1, name));
        } else {
            out.push_str(&format!("\x1b[1;37;100m {} {} \x1b[0m", i + 1, name));
        }
        out.push(' ');
    }
    out.push_str("\x1b[2;37m (1-5 switch · \u{2191}\u{2193} scroll · l local · v studio · q quit · x KILL SERVER)\x1b[0m");
    out
}

/// Shared footer for the non-overview pages.
fn page_footer(out: &mut String, total: usize, scroll: usize) {
    out.push_str("\x1b[2;37m\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\x1b[0m\n");
    out.push_str(&format!(
        "\x1b[2;37m  [1]Overview [2]Routes [3]Models [4]Config [5]Help   {} event(s) · {} from newest\x1b[0m\n",
        total, scroll
    ));
}

/// Renders tabs 1-4 (tab 0 is handled by `render`).
fn render_alt_page(state: &StdMutex<MonState>, cfg: &MonitorArgs) {
    let s = state.lock().unwrap();
    let mut out = String::new();
    out.push_str("\x1b[2J\x1b[H");
    out.push_str(&tab_bar(s.tab));
    out.push_str("\n\n");
    match s.tab {
        1 => page_routes(&s, &mut out),
        2 => page_models(&s, &mut out),
        3 => page_config(&s, cfg, &mut out),
        4 => page_help(cfg, &mut out),
        _ => {}
    }
    if !s.note.is_empty() {
        out.push_str(&format!("\n  \x1b[1;33m\u{25b6} {}\x1b[0m\n", s.note));
    }
    page_footer(&mut out, s.routes.len(), s.scroll);
    print!("{out}");
    let _ = std::io::Write::flush(&mut std::io::stdout());
}

/// Page 2 — every routing event of the session, newest at the bottom.
fn page_routes(s: &MonState, out: &mut String) {
    const PAGE: usize = 18;
    let total = s.routes.len();
    let scroll = s.scroll.min(total.saturating_sub(1));
    let end = total.saturating_sub(scroll);
    let start = end.saturating_sub(PAGE);
    out.push_str(&format!(
        "  \x1b[1;37mROUTE STREAM\x1b[0m  {} event(s) this session \u{2014} showing {}-{} ({} newer hidden)\n",
        total,
        if total == 0 { 0 } else { start + 1 },
        end,
        scroll
    ));
    out.push_str("  \u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\n");
    if total == 0 {
        out.push_str("  (no routed requests yet \u{2014} POST /v1/chat/completions to see live routing)\n");
        return;
    }
    for line in s.routes.iter().skip(start).take(end - start) {
        out.push_str("  ");
        out.push_str(line);
        out.push('\n');
    }
}

/// Page 3 — per-model attribution for the current request.
fn page_models(s: &MonState, out: &mut String) {
    out.push_str("  \x1b[1;37mPER-MODEL BREAKDOWN\x1b[0m (current request)\n");
    out.push_str("  MODEL / PROVIDER                | HOPS | TOKENS | AVG LATENCY | COST\n");
    out.push_str("  \u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\n");
    if s.model_agg.is_empty() {
        out.push_str("  (awaiting next request \u{2014} the breakdown resets on every external request)\n");
        return;
    }
    let mut tokens_total: i64 = 0;
    for (key, (hops, tokens, lat_ms, cost)) in s.model_agg.iter() {
        let avg = if *hops > 0 { lat_ms / *hops as i64 } else { 0 };
        tokens_total += *tokens;
        out.push_str(&format!(
            "  {:<32} | {:>4} | {:>6} | {:>9} ms | ${:.4}\n",
            key, hops, tokens, avg, cost
        ));
    }
    out.push_str(&format!("\n  total tokens this request: {}\n", tokens_total));
}

/// Page 4 — the runtime configuration the gateway is bound to.
fn page_config(s: &MonState, cfg: &MonitorArgs, out: &mut String) {
    out.push_str("  \x1b[1;37mRUNTIME CONFIG\x1b[0m\n");
    out.push_str("  \u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\n");
    out.push_str(&format!(
        "  Gateway endpoint : http://localhost:{}/v1  (OpenAI-compatible)\n",
        cfg.port
    ));
    out.push_str("  Endpoints        : /v1/chat/completions, /v1/models, /v1/health, /v1/session/status, /api/ws\n");
    out.push_str(&format!(
        "  Local engine     : {} (Strata) model={}\n",
        health_tag(s.strata_ok),
        cfg.local_model.as_deref().unwrap_or("(auto-detect)")
    ));
    out.push_str(&format!(
        "  Cloud provider   : {} (OpenRouter) model={}\n",
        health_tag(s.openrouter_ok),
        cfg.cloud_model
    ));
    out.push_str(&format!("  OpenRouter key   : {}\n", s.key_source));
    out.push_str(&format!("  Launch Strata    : {}\n", cfg.launch_strata));
    out.push_str(&format!(
        "  Traffic          : {} request(s) \u{b7} {} local tok \u{b7} {} cloud tok\n",
        s.requests, s.local_tokens, s.cloud_tokens
    ));
}

/// Page 5 — keys, endpoints and the swarm recipe.
fn page_help(cfg: &MonitorArgs, out: &mut String) {
    out.push_str("  \x1b[1;37mKEYS\x1b[0m\n");
    out.push_str("   1..5          switch tab            \u{2191} / \u{2193}      scroll one line\n");
    out.push_str("   PgUp / PgDn   scroll one page       q            quit the monitor\n");
    out.push_str("   \x1b[1;32ml\x1b[0m             start local Qwen (strata) + register it for swarm / architect / reviewer\n");
    out.push_str("   \x1b[1;32mv\x1b[0m             open the KATANA Studio desktop app\n");
    out.push_str("   \x1b[1;31mx\x1b[0m             \x1b[1;31mKILL SERVER\x1b[0m (stop the gateway)\n");
    out.push_str("   Ctrl+C        stop the gateway\n\n");
    out.push_str("  \x1b[1;37mENDPOINTS\x1b[0m\n");
    out.push_str(&format!("   POST http://localhost:{}/v1/chat/completions\n", cfg.port));
    out.push_str(&format!("   GET  http://localhost:{}/v1/models\n", cfg.port));
    out.push_str(&format!("   GET  http://localhost:{}/v1/health\n", cfg.port));
    out.push_str(&format!("   WS   ws://localhost:{}/api/ws  (live events)\n\n", cfg.port));
    out.push_str("  \x1b[1;37mSTART\x1b[0m  one command: crew + server + this dashboard\n");
    out.push_str("   katana start                    qwen4 orchestrator/swarm + deepseek architect\n");
    out.push_str("   katana start --local            use Strata and the local qwen4 slug\n");
    out.push_str("   katana start --swarm-count 3 --reviewer google/gemini-2.5-pro\n");
    out.push_str("   katana start --qwen4 qwen/qwen4-max --deepseek deepseek/deepseek-v3.2-exp\n");
}

/// Awaits the next keystroke. Never resolves when raw mode is unavailable.
async fn recv_key(rx: &mut Option<tokio::sync::mpsc::UnboundedReceiver<u8>>) -> Option<u8> {
    match rx {
        Some(r) => r.recv().await,
        None => std::future::pending().await,
    }
}

/// Applies one keystroke (tab switch or scroll) and repaints immediately.
fn handle_key(state: &StdMutex<MonState>, key: u8, cfg: &MonitorArgs) {
    const PAGE: usize = 18;
    {
        let mut s = state.lock().unwrap();
        match key {
            1..=5 => {
                s.tab = key - 1;
                s.scroll = 0;
            }
            10 => s.scroll = s.scroll.saturating_add(1),
            11 => s.scroll = s.scroll.saturating_sub(1),
            12 => s.scroll = s.scroll.saturating_add(PAGE),
            13 => s.scroll = s.scroll.saturating_sub(PAGE),
            _ => {}
        }
    }
    render(state, cfg);
}

/// Dashboard key `l` — bring the local Qwen engine online and register it for
/// orchestration so the pipeline can route to it (and fail over to it) at once.
///
/// The roster is what the orchestrator + swarm consult when they resolve a
/// node's model, so registering there is what actually "adds it to" the crew.
/// The registration is immediate; health detection and the real model slug are
/// resolved by a background task so the dashboard never freezes while Strata
/// loads its weights.
async fn activate_local_engine(
    engine: &Arc<crate::Engine>,
    cfg: &MonitorArgs,
    state: &Arc<StdMutex<MonState>>,
) {
    let base = engine
        .db
        .provider_by_name("strata")
        .map(|p| p.base_url)
        .unwrap_or_else(|| "http://localhost:8080/v1".to_string());
    // Health, model listing and the roster all key off a provider row.
    if engine.db.provider_by_name("strata").is_none() {
        let _ = engine.db.upsert_provider("strata", &base, "", true);
    }

    let online = match engine.db.provider_by_name("strata") {
        Some(p) => engine.providers.health(&p).await,
        None => false,
    };
    if !online {
        // A previous `l` may still be booting the engine — don't spawn twins.
        if state.lock().unwrap().local_booting {
            set_note(state, "local engine is already booting — it flips ONLINE once strata answers");
            render(state, cfg);
            return;
        }
        if find_on_path("strata").is_none() {
            set_note(
                state,
                "local engine: `strata` not found on PATH — install Strata/Qwen, then press l again",
            );
            println!("[katana] local engine: `strata` not found on PATH");
            render(state, cfg);
            return;
        }
        println!("[katana] l → spawning `strata serve` ({base})");
        if !spawn_strata_serve() {
            set_note(state, "local engine: failed to spawn `strata serve`");
            println!("[katana] local engine: failed to spawn `strata serve`");
            render(state, cfg);
            return;
        }
    }

    // Best slug known right now; it is re-resolved once the engine answers.
    let mut slug = cfg.local_model.clone();
    if slug.is_none() || online {
        if let Some(p) = engine.db.provider_by_name("strata") {
            if let Ok(models) = engine.providers.list_models(&p).await {
                if let Some(first) = models.into_iter().next() {
                    slug = Some(first);
                }
            }
        }
    }
    let slug = slug.unwrap_or_else(|| DEFAULT_LOCAL_MODEL.to_string());

    // Add it to the orchestrator + swarm (and the reviewer failover lane).
    ensure_roster(&engine.db, "strata", &slug, &["swarm", "architect", "reviewer"]);
    // Persist so the next `katana start` / monitor boots it without a keypress.
    let _ = engine.db.set_setting("monitor_local_model", &slug);
    let _ = engine.db.set_setting("monitor_launch_strata", "true");

    let note = if online {
        format!("local engine ONLINE at {base} · {slug} registered → swarm + architect + reviewer")
    } else {
        format!("local engine booting · {slug} registered → swarm + architect + reviewer (ONLINE when strata answers)")
    };
    {
        let mut s = state.lock().unwrap();
        s.strata_ok = online;
        s.local_booting = !online;
        s.note = note.clone();
    }
    println!("[katana] {note}");
    render(state, cfg);
    if online {
        return;
    }

    // Background: wait for the engine to answer (weights can take ~a minute),
    // then pin the roster to the slug it actually serves.
    let engine = engine.clone();
    let state = state.clone();
    let cfg = cfg.clone();
    tokio::spawn(async move {
        for _ in 0..30 {
            tokio::time::sleep(Duration::from_secs(2)).await;
            let Some(p) = engine.db.provider_by_name("strata") else {
                continue;
            };
            if !engine.providers.health(&p).await {
                continue;
            }
            let mut slug = None;
            if let Ok(models) = engine.providers.list_models(&p).await {
                slug = models.into_iter().next();
            }
            let slug = slug.unwrap_or_else(|| DEFAULT_LOCAL_MODEL.to_string());
            ensure_roster(&engine.db, "strata", &slug, &["swarm", "architect", "reviewer"]);
            let _ = engine.db.set_setting("monitor_local_model", &slug);
            {
                let mut s = state.lock().unwrap();
                s.strata_ok = true;
                s.local_booting = false;
                s.note = format!(
                    "local engine ONLINE at {} · {slug} registered → swarm + architect + reviewer",
                    p.base_url
                );
            }
            render(&state, &cfg);
            return;
        }
        {
            let mut s = state.lock().unwrap();
            s.local_booting = false;
            s.strata_ok = false;
        }
        set_note(
            &state,
            "local engine did not answer within 60s — press l to retry or run `strata serve` manually",
        );
        render(&state, &cfg);
    });
}

/// Dashboard key `v` — open the KATANA Studio desktop window.
fn open_studio(state: &StdMutex<MonState>, cfg: &MonitorArgs) {
    let note = match launch_gui() {
        Ok(()) => "KATANA Studio desktop window launched".to_string(),
        Err(e) => format!("cannot open KATANA Studio: {e}"),
    };
    println!("[katana] v → {note}");
    set_note(state, &note);
    render(state, cfg);
}

/// Replaces the one-line action feedback shown on the dashboard.
fn set_note(state: &StdMutex<MonState>, note: &str) {
    state.lock().unwrap().note = note.to_string();
}

fn render(state: &StdMutex<MonState>, cfg: &MonitorArgs) {
    let s = state.lock().unwrap();
    if s.tab != 0 {
        drop(s);
        render_alt_page(state, cfg);
        return;
    }
    let total = s.local_tokens + s.cloud_tokens;
    let local_pct = if total > 0 {
        (s.local_tokens as f64 / total as f64 * 100.0).round() as u32
    } else {
        0
    };
    let bar_filled = ((local_pct as usize) * 20) / 100;
    let bar = format!("{}{}", "█".repeat(bar_filled), "░".repeat(20usize.saturating_sub(bar_filled)));

    let mut out = String::new();
    out.push_str("\x1b[2J\x1b[H"); // clear screen + cursor home
    out.push_str(&tab_bar(s.tab));
    out.push('\n');
    out.push_str("┌────────────────────────────────────────────────────────────────────────────┐\n");
    out.push_str("│  KATANA STUDIO — LOCAL ⇄ CLOUD ROUTING MONITOR                            │\n");
    out.push_str("└────────────────────────────────────────────────────────────────────────────┘\n");
    out.push_str(&format!(
        "  Endpoint    : \x1b[1;36mhttp://localhost:{}/v1\x1b[0m  (OpenAI-compatible)\n",
        cfg.port
    ));
    out.push_str(&format!(
        "  Strata      : {} local={}\n",
        health_tag(s.strata_ok),
        cfg.local_model.as_deref().unwrap_or("(auto-detect)")
    ));
    out.push_str(&format!(
        "  OpenRouter  : {} cloud={}\n",
        health_tag(s.openrouter_ok),
        cfg.cloud_model
    ));
    out.push_str(&format!("  Requests    : {}\n", s.requests));
    out.push_str(&format!(
        "  Local vs Cloud: {}% / {}%  [{}]  Tokens Saved: {}\n",
        local_pct,
        100u32.saturating_sub(local_pct),
        bar,
        s.local_tokens
    ));
    if !s.note.is_empty() {
        out.push_str(&format!("  \x1b[1;33m\u{25b6} {}\x1b[0m\n", s.note));
    }
    out.push_str("──────────────────────────────────────────────────────────────────────────────\n");
    out.push_str("  [TIME]     ROLE       | PROVIDER  | MODEL                          | TASK / TICKET                     | TOKENS | LATENCY | COST\n");
    let start = s.routes.len().saturating_sub(16);
    for line in s.routes.iter().skip(start) {
        out.push_str(&format!("  {line}\n"));
    }
    if s.routes.is_empty() {
        out.push_str("  (no routed requests yet — POST /v1/chat/completions to see live routing)\n");
    }
    if !s.model_agg.is_empty() {
        out.push_str("  ── PER-MODEL BREAKDOWN (current request) ────────────────────────────\n");
        out.push_str("  MODEL / PROVIDER                | HOPS | TOKENS | AVG LATENCY | COST\n");
        for (key, (hops, tokens, lat_ms, cost)) in s.model_agg.iter() {
            let avg = if *hops > 0 { lat_ms / *hops as i64 } else { 0 };
            out.push_str(&format!(
                "  {:<32} | {:>4} | {:>6} | {:>9} ms | ${:.4}\n",
                key, hops, tokens, avg, cost
            ));
        }
    }
    out.push_str("  [l] start local Qwen (strata) · [v] open Studio · [x] KILL SERVER · q quit · Ctrl+C stops the gateway; the CLI console stays open (open | local | status | quit).\n");
    print!("{out}");
    let _ = std::io::stdout().flush();
}

// ---------------------------------------------------------------------------
// `katana start` — provision the crew, then serve and show the dashboard
// ---------------------------------------------------------------------------

/// Everything `katana start` needs to build a crew graph.
struct StartSpec {
    crew: String,
    /// Model for the orchestrator node and every swarm worker (qwen4).
    qwen4: String,
    /// Model for the architect node (deepseek).
    deepseek: String,
    /// Provider row name both models route through (`openrouter` or `strata`).
    provider: String,
    /// Optional reviewer model; omitted means no reviewer node.
    reviewer: Option<String>,
    /// Number of swarm workers (the request asks for exactly one).
    swarm_count: usize,
}

fn graph_node(
    id: &str,
    kind: &str,
    title: &str,
    model: &str,
    provider: &str,
    accent: &str,
    tag: &str,
    x: i32,
    y: i32,
) -> Value {
    json!({
        "id": id,
        "position": { "x": x, "y": y },
        "data": {
            "accent": accent,
            "kind": kind,
            "model": model,
            "models": [model],
            "provider": provider,
            "status": "Idle",
            "statusState": "idle",
            "tag": tag,
            "title": title,
        }
    })
}

fn graph_edge(id: &str, source: &str, target: &str, sh: &str, th: &str, wire: &str) -> Value {
    json!({
        "id": id,
        "source": source,
        "sourceHandle": sh,
        "target": target,
        "targetHandle": th,
        "wire": wire,
    })
}

/// Build and persist the crew `katana start` runs, then make it active.
/// Node-declared model+provider win at execution time whenever that provider
/// row exists and is enabled (see pipeline::resolve_node_model), so writing
/// the graph is enough — the roster only supplies failover targets.
fn ensure_start_crew(db: &Db, s: &StartSpec) -> Result<Value, String> {
    let mut nodes = vec![
        graph_node(
            "orchestrator",
            "orchestrator",
            "ORCHESTRATOR",
            &s.qwen4,
            &s.provider,
            "cyan",
            "#0",
            120,
            300,
        ),
        graph_node(
            "architect-1",
            "architect",
            "ARCHITECT",
            &s.deepseek,
            &s.provider,
            "cyan",
            "#1",
            480,
            300,
        ),
    ];
    let mut edges = vec![graph_edge(
        "e-orch-arch",
        "orchestrator",
        "architect-1",
        "orch-out-mid",
        "architect-in",
        "cyan",
    )];

    let n = s.swarm_count.max(1);
    for i in 0..n {
        let id = format!("swarm-{}", i + 1);
        nodes.push(graph_node(
            &id,
            "swarm",
            "DEV SWARM",
            &s.qwen4,
            &s.provider,
            "emerald",
            &format!("#{}", i + 2),
            840 + i32::try_from(i * 90).unwrap_or(0),
            300,
        ));
        edges.push(graph_edge(
            &format!("e-arch-{id}"),
            "architect-1",
            &id,
            "orch-out-mid",
            "swarm-in",
            "emerald",
        ));
    }

    if let Some(rev) = s.reviewer.as_deref().map(str::trim).filter(|r| !r.is_empty()) {
        let last = format!("swarm-{n}");
        nodes.push(graph_node(
            "reviewer-1",
            "reviewer",
            "REVIEWER",
            rev,
            &s.provider,
            "amber",
            "#R",
            1200,
            300,
        ));
        edges.push(graph_edge(
            "e-swarm-rev",
            &last,
            "reviewer-1",
            "orch-out-mid",
            "reviewer-in",
            "amber",
        ));
    }

    let graph = json!({ "nodes": nodes, "edges": edges });
    db.upsert_crew(&s.crew, &graph.to_string());
    db.set_setting("active_crew", &s.crew);
    Ok(graph)
}

/// `katana start [OPT]` — provision the qwen4/deepseek crew, bind the gateway,
/// and render the tabbed dashboard in this same console.
fn run_start(args: &[String]) -> i32 {
    let mut spec = StartSpec {
        crew: "katana-start".to_string(),
        qwen4: "qwen/qwen4-35b-a3b".to_string(),
        deepseek: "deepseek/deepseek-chat".to_string(),
        provider: "openrouter".to_string(),
        // Step 13 (autonomy): ship a reviewer by default so runs verify their
        // own output and iterate until approved (bounded by max_rounds)
        // instead of declaring success unchecked. `--reviewer ""` disables it.
        reviewer: Some("deepseek/deepseek-chat".to_string()),
        swarm_count: 1,
    };
    let mut port = DEFAULT_PORT;
    let mut local = false;
    let mut launch_strata = false;
    let mut openrouter_key = None;
    let mut reviewer_explicit = false;

    // Flags may follow either spelling (`katana start --port X` or a bare
    // subcommand token), so start at the first `--` like run_monitor does.
    let mut i = args
        .iter()
        .position(|a| a.starts_with("--"))
        .unwrap_or(args.len());
    while i < args.len() {
        let val = |i: &mut usize| -> Option<String> {
            *i += 1;
            args.get(*i).cloned()
        };
        match args[i].as_str() {
            "--port" => match val(&mut i).and_then(|v| v.parse::<u16>().ok()) {
                Some(p) => port = p,
                None => {
                    eprintln!("katana start: --port expects a number");
                    return 2;
                }
            },
            "--crew" => match val(&mut i) {
                Some(v) => spec.crew = v,
                None => {
                    eprintln!("katana start: --crew requires a value");
                    return 2;
                }
            },
            "--qwen4" => match val(&mut i) {
                Some(v) => spec.qwen4 = v,
                None => {
                    eprintln!("katana start: --qwen4 requires a value");
                    return 2;
                }
            },
            "--deepseek" => match val(&mut i) {
                Some(v) => spec.deepseek = v,
                None => {
                    eprintln!("katana start: --deepseek requires a value");
                    return 2;
                }
            },
            "--provider" => match val(&mut i) {
                Some(v) => spec.provider = v.to_ascii_lowercase(),
                None => {
                    eprintln!("katana start: --provider requires a value");
                    return 2;
                }
            },
            "--reviewer" => {
                spec.reviewer = val(&mut i);
                reviewer_explicit = true;
            }
            "--swarm-count" => match val(&mut i).and_then(|v| v.parse::<usize>().ok()) {
                Some(n) => spec.swarm_count = n,
                None => {
                    eprintln!("katana start: --swarm-count expects a whole number");
                    return 2;
                }
            },
            "--local" => local = true,
            "--launch-strata" => launch_strata = true,
            "--openrouter-key" => openrouter_key = val(&mut i),
            other => {
                eprintln!("katana start: unknown flag '{other}'");
                return 2;
            }
        }
        i += 1;
    }

    if local {
        spec.provider = "strata".to_string();
        if spec.qwen4 == "qwen/qwen4-35b-a3b" {
            spec.qwen4 = DEFAULT_LOCAL_MODEL.to_string();
        }
        // Local mode keeps everything on Strata — reviewer included, unless the
        // user pinned one explicitly.
        if !reviewer_explicit {
            spec.reviewer = Some(DEFAULT_LOCAL_MODEL.to_string());
        }
    }

    println!("[katana] start: crew '{}' on port {}", spec.crew, port);
    println!(
        "[katana]   orchestrator : {} ({})",
        spec.qwen4, spec.provider
    );
    println!(
        "[katana]   architect    : {} ({})",
        spec.deepseek, spec.provider
    );
    println!(
        "[katana]   swarm        : {} x {} ({})",
        spec.swarm_count.max(1),
        spec.qwen4,
        spec.provider
    );
    match spec.reviewer.as_deref().map(str::trim).filter(|r| !r.is_empty()) {
        Some(r) => println!("[katana]   reviewer     : {} ({})", r, spec.provider),
        None => println!("[katana]   reviewer     : (disabled via --reviewer \"\"; runs will not self-verify)"),
    }

    block_on(async move {
        load_dotenv();
        let db = crate::db::init_db();
        if let Err(e) = ensure_start_crew(&db, &spec) {
            eprintln!("katana start: crew setup failed: {e}");
            return 1;
        }
        drop(db);
        // bootstrap: this command exists to write config; attach: we must bind.
        let cfg = MonitorArgs {
            port,
            local_model: Some(spec.qwen4.clone()),
            cloud_model: spec.deepseek.clone(),
            openrouter_key,
            launch_strata,
            url: None,
            connection: None,
            credential_env: None,
            timeout_secs: 3.0,
            once: false,
            json: false,
            quiet: false,
            color: "auto".to_string(),
            glyphs: "auto".to_string(),
            theme: "auto".to_string(),
            interval_secs: 1.0,
            requests: 12,
            bootstrap: true,
            attach: false,
        };
        monitor(cfg).await
    })
}

// ---------------------------------------------------------------------------
// Read-only client plumbing (Strata-parity): attach ladder + credentials
// ---------------------------------------------------------------------------

/// Bearer credential comes from an environment-variable *name* and is never
/// stored — same contract as `strata monitor --credential-env`.
fn credential(cfg: &MonitorArgs) -> Option<String> {
    let name = cfg.credential_env.as_deref()?.trim();
    if name.is_empty() {
        return None;
    }
    std::env::var(name)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

/// Where to attach: `--url`, else KATANA_URL, else the local gateway port.
fn resolve_base(cfg: &MonitorArgs) -> String {
    if let Some(u) = cfg.url.as_deref().map(str::trim).filter(|u| !u.is_empty()) {
        return u.trim_end_matches('/').to_string();
    }
    if let Ok(u) = std::env::var("KATANA_URL") {
        let u = u.trim();
        if !u.is_empty() {
            return u.trim_end_matches('/').to_string();
        }
    }
    format!("http://127.0.0.1:{}", cfg.port)
}

async fn fetch_json(url: &str, timeout: Duration, token: Option<&str>) -> Result<Value, String> {
    let client = reqwest::Client::builder()
        .timeout(timeout)
        .build()
        .map_err(|e| format!("client error: {e}"))?;
    let mut req = client.get(url);
    if let Some(t) = token {
        req = req.bearer_auth(t);
    }
    let resp = req.send().await.map_err(|e| format!("request failed: {e}"))?;
    let status = resp.status();
    let body: Value = resp
        .json()
        .await
        .map_err(|e| format!("bad json from {url}: {e}"))?;
    if !status.is_success() {
        return Err(format!("HTTP {} from {url}", status.as_u16()));
    }
    Ok(body)
}

/// True for the classic Windows console (conhost), which cannot draw
/// eighth-block, rounded-corner or bullet glyphs. Mirrors
/// `strata_cli/consoleinfo.py`: detect Windows Terminal / VS Code / ConEmu /
/// tmux, otherwise degrade instead of showing empty boxes.
fn legacy_console(cfg: &MonitorArgs) -> bool {
    #[cfg(windows)]
    {
        match cfg.glyphs.as_str() {
            "ascii" | "legacy" | "solid" => return true,
            "unicode" => return false,
            _ => {}
        }
        let has = |k: &str| !std::env::var(k).unwrap_or_default().is_empty();
        let term = std::env::var("TERM").unwrap_or_default();
        let modern = has("WT_SESSION")
            || has("TERM_PROGRAM")
            || has("ConEmuANSI")
            || has("ANSICON")
            || term.starts_with("xterm")
            || term.starts_with("screen")
            || term.starts_with("tmux")
            || term.starts_with("vt");
        return !modern;
    }
    #[cfg(not(windows))]
    {
        let _ = cfg;
        false
    }
}

/// Colour policy: explicit flag wins, then NO_COLOR, then assume colour.
fn color_enabled(cfg: &MonitorArgs) -> bool {
    match cfg.color.as_str() {
        "always" => true,
        "never" => false,
        _ => std::env::var_os("NO_COLOR").is_none(),
    }
}

/// Visible width of the console *window* (not its buffer); None when unknown.
fn console_columns() -> Option<u16> {
    #[cfg(windows)]
    {
        #[repr(C)]
        #[derive(Default)]
        struct Coord {
            x: i16,
            y: i16,
        }
        #[repr(C)]
        #[derive(Default)]
        struct SmallRect {
            left: i32,
            top: i32,
            right: i32,
            bottom: i32,
        }
        #[repr(C)]
        #[derive(Default)]
        struct ScreenInfo {
            size: Coord,
            cursor: Coord,
            attributes: u16,
            window: SmallRect,
            max_size: Coord,
        }
        unsafe extern "system" {
            fn GetStdHandle(which: u32) -> *mut std::ffi::c_void;
            fn GetConsoleScreenBufferInfo(h: *mut std::ffi::c_void, info: *mut ScreenInfo) -> i32;
        }
        unsafe {
            let mut info = ScreenInfo::default();
            if GetConsoleScreenBufferInfo(GetStdHandle(-11i32 as u32), &mut info) == 0 {
                return None;
            }
            let cols = i32::from(info.window.right) - i32::from(info.window.left) + 1;
            if cols <= 0 {
                return None;
            }
            Some(cols.min(i32::from(u16::MAX)) as u16)
        }
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// The characters this console can actually render.
#[derive(Clone, Copy)]
struct Glyphs {
    rule: char,
    dot: char,
    bar_full: char,
    bar_empty: char,
}

fn glyph_set(cfg: &MonitorArgs) -> Glyphs {
    if cfg.glyphs == "braille" {
        return Glyphs {
            rule: '\u{2500}',
            dot: '\u{2800}',
            bar_full: '\u{2880}',
            bar_empty: '\u{2800}',
        };
    }
    if legacy_console(cfg) || cfg.glyphs == "ascii" {
        Glyphs {
            rule: '-',
            dot: '*',
            bar_full: '#',
            bar_empty: '.',
        }
    } else {
        Glyphs {
            rule: '\u{2500}',
            dot: '\u{2022}',
            bar_full: '\u{2588}',
            bar_empty: '\u{2591}',
        }
    }
}

fn hline(g: Glyphs, width: Option<u16>) -> String {
    let w = width.unwrap_or(72).clamp(24, 240) as usize;
    g.rule.to_string().repeat(w)
}

/// Error contract shared with `strata monitor`: human text on stderr, or a
/// machine-readable envelope when --json / --output json is active.
fn emit_error(message: &str, json_mode: bool, code: i32) -> i32 {
    if json_mode {
        println!(
            "{}",
            json!({ "schema_version": 1, "ok": false,
                   "error": { "code": code, "message": message } })
        );
    } else {
        eprintln!("katana: {message}");
    }
    code
}

fn field(v: &Value, ptr: &str) -> String {
    match v.pointer(ptr) {
        None | Some(Value::Null) => "?".to_string(),
        Some(Value::String(s)) => s.clone(),
        Some(other) => other.to_string(),
    }
}

/// One read-only snapshot of a running gateway. Fields are absent when the
/// server did not report them — never an invented zero (strata's discipline).
async fn build_snapshot(base: &str, timeout: Duration, token: Option<&str>) -> Value {
    // A nested helper keeps the URL owned for the whole await (a closure
    // borrowing `&format!(..)` would not outlive the request).
    async fn snap_get(
        base: &str,
        path: &str,
        timeout: Duration,
        token: Option<&str>,
    ) -> Option<Value> {
        let url = format!("{base}{path}");
        fetch_json(&url, timeout, token).await.ok()
    }
    let health = snap_get(base, "/v1/health", timeout, token).await;
    let session = snap_get(base, "/v1/session/status", timeout, token).await;
    let crews = snap_get(base, "/api/crews", timeout, token).await;
    let pipeline = snap_get(base, "/api/pipeline/status", timeout, token).await;
    let crew_count = crews.as_ref().map(|c| match c.pointer("/crews") {
        Some(Value::Array(a)) => a.len(),
        _ => 0,
    });
    json!({
        "schema_version": 1,
        "ok": health.is_some() || session.is_some(),
        "endpoint": base,
        "fetched_at": utc_hms(),
        "reachable": health.is_some() || session.is_some(),
        "health": health,
        "session": session,
        "crew_count": crew_count,
        "pipeline": pipeline,
    })
}

fn print_snapshot_human(snap: &Value, quiet: bool) {
    if !quiet {
        println!("KATANA STUDIO - attached monitor (read-only)");
        println!("{}", field(snap, "/endpoint"));
    }
    println!("fetched    : {}", field(snap, "/fetched_at"));
    println!(
        "reachable  : {}",
        if snap.get("reachable").and_then(|v| v.as_bool()) == Some(true) {
            "yes"
        } else {
            "no"
        }
    );
    println!("health     : {}", if snap.get("health").is_some() { "reported" } else { "unavailable" });
    println!("crew       : {}", field(snap, "/session/crew"));
    println!("local split: {}%", field(snap, "/session/local_split"));
    println!("tokens     : saved {} | live {}", field(snap, "/session/saved_tokens"), field(snap, "/session/session_live"));
    println!("cost       : {}", field(snap, "/session/session_cost"));
    println!("crews      : {}", field(snap, "/crew_count"));
    println!(
        "pipeline   : running={} rounds={}",
        field(snap, "/pipeline/running"),
        field(snap, "/pipeline/max_rounds")
    );
}

/// Frame renderer for the attached view. Honours the negotiated glyph set,
/// colour policy and real console width.
fn render_attached(snap: &Value, cfg: &MonitorArgs) {
    let g = glyph_set(cfg);
    let width = console_columns();
    let color = color_enabled(cfg);
    let accent = |s: &str| {
        if color {
            format!("\x1b[1;36m{s}\x1b[0m")
        } else {
            s.to_string()
        }
    };
    let mut out = String::new();
    if color {
        out.push_str("\x1b[2J\x1b[H");
    }
    out.push_str(&format!("  {}\n", accent("KATANA STUDIO - ATTACHED MONITOR (read-only)")));
    out.push_str(&hline(g, width));
    out.push('\n');
    out.push_str(&format!("  endpoint   : {}\n", field(snap, "/endpoint")));
    out.push_str(&format!("  fetched    : {}\n", field(snap, "/fetched_at")));
    out.push_str(&format!(
        "  health     : {}\n",
        if snap.get("health").is_some() { "reported" } else { "unavailable" }
    ));
    out.push_str(&format!("  crew       : {}\n", field(snap, "/session/crew")));
    out.push_str(&format!(
        "  split      : {}{} local / {} cloud\n",
        g.bar_full,
        field(snap, "/session/local_split"),
        field(snap, "/session/session_cost")
    ));
    out.push_str(&format!("  tokens     : saved {}\n", field(snap, "/session/saved_tokens")));
    out.push_str(&format!("  crews      : {}\n", field(snap, "/crew_count")));
    out.push_str(&format!(
        "  pipeline   : running={} max_rounds={}\n",
        field(snap, "/pipeline/running"),
        field(snap, "/pipeline/max_rounds")
    ));
    out.push_str(&hline(g, width));
    out.push('\n');
    out.push_str("  x  KILL SERVER (stops the remote gateway) · q / Ctrl+C detaches (gateway keeps running).\n");
    print!("{out}");
    let _ = std::io::Write::flush(&mut std::io::stdout());
}

/// Step 13: fire the gateway kill switch on a (possibly remote) base URL.
/// Used by the attached monitor's `x` key so KILL SERVER actually stops the
/// remote gateway instead of only detaching the dashboard.
async fn post_remote_shutdown(base: &str, token: Option<&str>) -> Result<String, String> {
    let client = reqwest::Client::new();
    let mut req = client
        .post(format!("{base}/api/server/shutdown"))
        .json(&json!({}));
    if let Some(t) = token {
        req = req.bearer_auth(t);
    }
    let resp = req
        .timeout(Duration::from_secs(8))
        .send()
        .await
        .map_err(|e| format!("shutdown request failed: {e}"))?;
    let v: Value = resp.json().await.unwrap_or_else(|_| json!({}));
    Ok(v
        .get("message")
        .and_then(|m| m.as_str())
        .unwrap_or("shutdown signal sent — the gateway is stopping")
        .to_string())
}

/// Attach to a reachable gateway: `--once` prints a snapshot and exits,
/// otherwise poll at `--interval` and redraw. Never writes anything
/// (except the explicit `x` KILL SERVER shutdown switch).
async fn attach_mode(cfg: MonitorArgs, base: String, token: Option<String>) -> i32 {
    let timeout = Duration::from_secs_f64(cfg.timeout_secs.clamp(0.1, 120.0));
    if cfg.once {
        let snap = build_snapshot(&base, timeout, token.as_deref()).await;
        if snap.get("reachable").and_then(|v| v.as_bool()) != Some(true) {
            return emit_error(&format!("cannot reach gateway at {base}"), cfg.json, 1);
        }
        if cfg.json {
            println!(
                "{}",
                serde_json::to_string_pretty(&snap).unwrap_or_else(|_| "{}".to_string())
            );
        } else {
            print_snapshot_human(&snap, cfg.quiet);
        }
        return 0;
    }
    if !cfg.quiet {
        println!(
            "[katana] attached to {base} (read-only) — refreshing every {}s · x KILLs the remote server, q detaches",
            cfg.interval_secs
        );
    }
    // Step 13: KILL SERVER key even in attached (read-only) mode — it POSTs
    // /api/server/shutdown to the remote gateway so the button actually kills
    // the server instead of only detaching the dashboard.
    let mut keys_rx: Option<tokio::sync::mpsc::UnboundedReceiver<u8>> = None;
    let mut raw_mode = false;
    if crossterm::terminal::enable_raw_mode().is_ok() {
        raw_mode = true;
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<u8>();
        keys_rx = Some(rx);
        std::thread::spawn(move || {
            use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
            loop {
                match event::poll(std::time::Duration::from_millis(150)) {
                    Ok(true) => {}
                    Ok(false) => continue,
                    Err(_) => break,
                }
                let ev = match event::read() {
                    Ok(e) => e,
                    Err(_) => break,
                };
                if let Event::Key(k) = ev {
                    if k.kind == KeyEventKind::Release {
                        continue;
                    }
                    let code: u8 = match k.code {
                        KeyCode::Char('x') => 254,
                        KeyCode::Char('q') => 255,
                        KeyCode::Char('c') if k.modifiers.contains(KeyModifiers::CONTROL) => 255,
                        _ => continue,
                    };
                    if tx.send(code).is_err() {
                        break;
                    }
                }
            }
        });
    }
    let mut ticker = tokio::time::interval(Duration::from_secs_f64(cfg.interval_secs.max(0.05)));
    let mut killed: Option<String> = None;
    loop {
        tokio::select! {
            _ = ticker.tick() => {
                let snap = build_snapshot(&base, timeout, token.as_deref()).await;
                render_attached(&snap, &cfg);
            }
            _ = tokio::signal::ctrl_c() => break,
            key = recv_key(&mut keys_rx) => match key {
                Some(254) => {
                    // KILL SERVER: fire the shutdown switch on the remote gateway.
                    match post_remote_shutdown(&base, token.as_deref()).await {
                        Ok(m) => {
                            killed = Some(m);
                            break;
                        }
                        Err(e) => {
                            println!("[katana] could not kill the remote gateway: {e}");
                        }
                    }
                }
                Some(255) => break,
                _ => {}
            },
        }
    }
    if raw_mode {
        let _ = crossterm::terminal::disable_raw_mode();
    }
    if let Some(m) = killed {
        println!("[katana] {m}");
    }
    0
}

// ---------------------------------------------------------------------------
// Monitor: the `katana start local monitor` command itself
// ---------------------------------------------------------------------------

async fn monitor(cfg: MonitorArgs) -> i32 {
    // 0) Attach first. A reachable gateway is monitored read-only, exactly like
    //    `strata monitor` attaching to a running server: nothing is written.
    let base = resolve_base(&cfg);
    let token = credential(&cfg);
    let probe = Duration::from_secs_f64(cfg.timeout_secs.clamp(0.1, 120.0));
    if cfg.attach
        && fetch_json(&format!("{base}/v1/health"), probe, token.as_deref())
            .await
            .is_ok()
    {
        return attach_mode(cfg, base, token).await;
    }
    if cfg.once || cfg.json {
        return emit_error(&format!("cannot reach gateway at {base}"), cfg.json, 1);
    }
    if !cfg.bootstrap {
        println!("[katana] no gateway at {base}; starting one locally in read-only mode");
        println!("[katana]   (OpenRouter key upsert + roster seeding skipped; pass --bootstrap to enable)");
    }

    // 1) Load .env; only --bootstrap persists the OpenRouter key into katana.db.
    load_dotenv();
    let engine = crate::build_engine();
    let key = cfg
        .openrouter_key
        .clone()
        .or_else(|| std::env::var("OPENROUTER_API_KEY").ok())
        .map(|k| k.trim().to_string())
        .filter(|k| !k.is_empty());
    if cfg.bootstrap {
        if let Some(k) = &key {
            let _ = engine
                .db
                .upsert_provider("openrouter", OPENROUTER_BASE, k, true);
            println!("[katana] OpenRouter key upserted into katana.db — cloud routing ENABLED");
        } else {
            let stored = engine
                .db
                .provider_by_name("openrouter")
                .map(|p| !p.api_key.trim().is_empty())
                .unwrap_or(false);
            if stored {
                println!("[katana] no --openrouter-key passed; using the key already stored in katana.db");
            } else {
                eprintln!("[katana] WARNING: no OpenRouter credential found (command line, environment or katana.db) - cloud models will fail until one is saved, e.g. `katana providers add --name openrouter --base-url https://openrouter.ai/api/v1 --api-key <key>`");
            }
        }
    } else {
        println!("[katana] read-only startup: providers and roster left untouched");
    }

    // 2) Strata reachability + startup diagnostics + optional launch.
    let strata_base = engine
        .db
        .provider_by_name("strata")
        .map(|p| p.base_url)
        .unwrap_or_else(|| "http://localhost:8080/v1".to_string());
    let mut strata_ok = match engine.db.provider_by_name("strata") {
        Some(p) => engine.providers.health(&p).await,
        None => false,
    };
    if strata_ok {
        println!("[katana] Strata reachable at {strata_base}");
    } else {
        let on_path = find_on_path("strata").is_some();
        println!("[katana] ┌──────────────────── STARTUP DIAGNOSTICS ────────────────────");
        println!("[katana] │ Strata is NOT reachable at {strata_base}");
        println!("[katana] │   · start the local engine with:  strata serve");
        println!("[katana] │   · verify with:                  curl {strata_base}/models");
        println!("[katana] │   · strata on PATH:               {}", if on_path { "yes" } else { "no" });
        println!("[katana] └─────────────────────────────────────────────────────────────");
        if cfg.launch_strata && on_path {
            println!("[katana] --launch-strata: spawning `strata serve` ...");
            if spawn_strata_serve() {
                for _ in 0..30 {
                    tokio::time::sleep(Duration::from_secs(2)).await;
                    if let Some(p) = engine.db.provider_by_name("strata") {
                        if engine.providers.health(&p).await {
                            strata_ok = true;
                            break;
                        }
                    }
                }
                println!(
                    "[katana] Strata {}",
                    if strata_ok { "came up." } else { "still down after 60s — continuing in cloud-only mode." }
                );
            } else {
                println!("[katana] failed to spawn `strata serve`.");
            }
        } else if cfg.launch_strata {
            println!("[katana] --launch-strata requested but `strata` was not found on PATH");
        } else {
            println!("[katana] hint: pass --launch-strata to auto-start `strata serve` when it is on PATH");
        }
    }

    // 3) Resolve local + cloud models and register them in the session roster.
    let mut local_model = cfg.local_model.clone();
    if local_model.is_none() {
        if let Some(p) = engine.db.provider_by_name("strata") {
            if let Ok(models) = engine.providers.list_models(&p).await {
                local_model = models.into_iter().next();
            }
        }
        if local_model.is_none() {
            local_model = Some(DEFAULT_LOCAL_MODEL.to_string());
            println!("[katana] could not list Strata models — defaulting to {DEFAULT_LOCAL_MODEL}");
        }
    }
    let local_model = local_model.unwrap();
    if cfg.bootstrap {
        ensure_roster(&engine.db, "strata", &local_model, &["swarm", "architect", "reviewer"]);
    }
    let cloud_enabled = engine
        .db
        .provider_by_name("openrouter")
        .map(|p| p.enabled)
        .unwrap_or(false);
    if cloud_enabled && cfg.bootstrap {
        ensure_roster(&engine.db, "openrouter", &cfg.cloud_model, &["architect", "reviewer"]);
    }
    println!(
        "[katana] roster: local={local_model} (strata) · cloud={} (openrouter{})",
        cfg.cloud_model,
        if cloud_enabled { ", enabled" } else { ", DISABLED" }
    );

    // 4) Start the OpenAI-compatible gateway.
    let listener = match tokio::net::TcpListener::bind(("127.0.0.1", cfg.port)).await {
        Ok(l) => l,
        Err(e) => {
            eprintln!("[katana] cannot bind 127.0.0.1:{}: {e} (is another session already running?)", cfg.port);
            return 1;
        }
    };
    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();
    let server_engine = engine.clone();
    // Step 13: the /api/server/shutdown kill switch (monitor `x` key, Studio
    // button, curl) also stops this serve loop.
    let kill_notify = engine.shutdown_notify.clone();
    let server_task = tokio::spawn(async move {
        let _ = axum::serve(listener, crate::server::router(server_engine))
            .with_graceful_shutdown(async move {
                tokio::select! {
                    _ = shutdown_rx => {},
                    _ = kill_notify.notified() => {},
                }
            })
            .await;
    });

    // 5) Dashboard: bus subscriber + health pinger + refreshing render loop.
    // `KATANA_MONITOR_TAB=1..5` opens the dashboard on that tab (handy for
    // screenshots and headless checks); defaults to the overview.
    let mut initial = MonState::default();
    if let Ok(t) = std::env::var("KATANA_MONITOR_TAB") {
        initial.tab = t.parse::<u8>().unwrap_or(1).clamp(1, 5) - 1;
    }
    // Report where the cloud credential really came from. The old Config row only
    // inspected --openrouter-key, so it claimed "missing" while routing worked off
    // .env or a key already stored in katana.db.
    initial.key_source = if cfg.openrouter_key.is_some() {
        "command line".to_string()
    } else if std::env::var("OPENROUTER_API_KEY")
        .map(|v| !v.trim().is_empty())
        .unwrap_or(false)
    {
        "environment".to_string()
    } else if engine
        .db
        .provider_by_name("openrouter")
        .map(|p| !p.api_key.trim().is_empty())
        .unwrap_or(false)
    {
        "katana.db".to_string()
    } else {
        "missing".to_string()
    };
    let state = Arc::new(StdMutex::new(initial));

    // Real-time routed-request stream subscribed to the internal EventBus.
    let mut rx = engine.bus.subscribe();
    let route_state = state.clone();
    let route_task = tokio::spawn(async move {
        loop {
            match rx.recv().await {
                Ok(OrchEvent::RouteCompleted {
                    role,
                    provider,
                    model,
                    tokens,
                    latency_ms,
                    cost_usd,
                    task,
                }) => {
                    let line = format!(
                        "[{}] {:<10} | {:<9} | {:<30} | {:<40} | {:>6} tok | {:>6} ms | ${:.4}",
                        utc_hms(),
                        role,
                        provider,
                        model,
                        task.as_deref().unwrap_or("-"),
                        tokens,
                        latency_ms,
                        cost_usd
                    );
                    let mut s = route_state.lock().unwrap();
                    s.routes.push_back(line);
                    if s.routes.len() > 5_000 {
                        s.routes.pop_front();
                    }
                    s.requests += 1;
                    if provider == "strata" {
                        s.local_tokens += tokens;
                    } else {
                        s.cloud_tokens += tokens;
                    }
                    let e = s
                        .model_agg
                        .entry(format!("{provider}/{model}"))
                        .or_insert((0, 0, 0, 0.0));
                    e.0 += 1;
                    e.1 += tokens;
                    e.2 += latency_ms;
                    e.3 += cost_usd;
                }
                // Per-model breakdown summarizes the CURRENT request only.
                Ok(OrchEvent::ExternalRequestStarted { .. }) => {
                    route_state.lock().unwrap().model_agg.clear();
                }
                Ok(_) => {}
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
            }
        }
    });

    // Strata / OpenRouter health pinger (every 5s).
    let ping_state = state.clone();
    let ping_engine = engine.clone();
    let ping_task = tokio::spawn(async move {
        loop {
            let s_ok = match ping_engine.db.provider_by_name("strata") {
                Some(p) => ping_engine.providers.health(&p).await,
                None => false,
            };
            let or_ok = match ping_engine.db.provider_by_name("openrouter") {
                Some(p) if p.enabled => ping_engine.providers.health(&p).await,
                _ => false,
            };
            {
                let mut s = ping_state.lock().unwrap();
                s.strata_ok = s_ok;
                s.openrouter_ok = or_ok;
            }
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
    });

    println!(
        "[katana] gateway live on http://localhost:{}/v1/chat/completions — Ctrl+C stops the gateway (console stays open)",
        cfg.port
    );
    // Hide the cursor while the dashboard redraws.
    print!("\x1b[?25l");
    let _ = std::io::stdout().flush();

    // --- Keyboard: single-keypress tab switching (1-5) --------------------
    // Degrades gracefully: when stdin is not an interactive console (piped or
    // redirected) raw mode fails and the dashboard stays Ctrl+C-only.
    let mut keys_rx: Option<tokio::sync::mpsc::UnboundedReceiver<u8>> = None;
    let mut raw_mode = false;
    if crossterm::terminal::enable_raw_mode().is_ok() {
        raw_mode = true;
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<u8>();
        keys_rx = Some(rx);
        std::thread::spawn(move || {
            use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
            loop {
                match event::poll(std::time::Duration::from_millis(150)) {
                    Ok(true) => {}
                    Ok(false) => continue,
                    Err(_) => break,
                }
                let ev = match event::read() {
                    Ok(e) => e,
                    Err(_) => break,
                };
                if let Event::Key(k) = ev {
                    if k.kind == KeyEventKind::Release {
                        continue;
                    }
                    let code: u8 = match k.code {
                        KeyCode::Char('1') => 1,
                        KeyCode::Char('2') => 2,
                        KeyCode::Char('3') => 3,
                        KeyCode::Char('4') => 4,
                        KeyCode::Char('5') => 5,
                        KeyCode::Up => 10,
                        KeyCode::Down => 11,
                        KeyCode::PageUp => 12,
                        KeyCode::PageDown => 13,
                        KeyCode::Char('x') => 254,
                        // Action keys: `l` = start local Qwen (strata) and
                        // register it for the swarm; `v` = open Studio.
                        KeyCode::Char('l') => 253,
                        KeyCode::Char('v') => 252,
                        KeyCode::Char('q') => 255,
                        KeyCode::Char('c') if k.modifiers.contains(KeyModifiers::CONTROL) => 255,
                        _ => continue,
                    };
                    if tx.send(code).is_err() {
                        break;
                    }
                }
            }
        });
    }

    let mut ticker = tokio::time::interval(Duration::from_millis(400));
    loop {
        tokio::select! {
            _ = ticker.tick() => render(&state, &cfg),
            _ = tokio::signal::ctrl_c() => break,
            key = recv_key(&mut keys_rx) => match key {
                // Step 13: KILL SERVER button — same graceful stop as `q`,
                // announced explicitly so the user sees the gateway dying.
                Some(254) => {
                    println!("[katana] KILL SERVER — stopping the gateway...");
                    break;
                }
                Some(253) => activate_local_engine(&engine, &cfg, &state).await,
                Some(252) => open_studio(&state, &cfg),
                Some(255) => break,
                Some(k) => handle_key(&state, k, &cfg),
                None => {}
            },
        }
    }

    // 6) Graceful shutdown + session summary, then keep the console open.
    let _ = shutdown_tx.send(());
    let _ = tokio::time::timeout(Duration::from_secs(3), server_task).await;
    route_task.abort();
    ping_task.abort();
    if raw_mode {
        let _ = crossterm::terminal::disable_raw_mode();
    }
    print!("\x1b[?25h"); // restore cursor
    let summary = {
        let s = state.lock().unwrap();
        let total = s.local_tokens + s.cloud_tokens;
        let local_pct = if total > 0 {
            (s.local_tokens as f64 / total as f64 * 100.0).round() as u32
        } else {
            0
        };
        format!(
            "{} routed request(s) · local {}% / cloud {}% · tokens saved (local): {}",
            s.requests,
            local_pct,
            100u32.saturating_sub(local_pct),
            s.local_tokens
        )
    };
    println!("[katana] session summary: {summary} · gateway stopped");
    println!("[katana] CLI console stays open — commands: open | status | quit (Ctrl+C again exits)");
    let _ = std::io::stdout().flush();

    loop {
        print!("katana> ");
        let _ = std::io::stdout().flush();
        let line = tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                println!("\n[katana] monitor console closed.");
                break;
            }
            line = read_line_async() => match line {
                Ok(l) => l,
                Err(_) => break,
            },
        };
        match line.trim().to_lowercase().as_str() {
            "" => continue,
            "open" | "app" | "launch" | "gui" | "o" | "v" => match launch_gui() {
                Ok(_) => println!("[katana] launched KATANA Studio desktop window."),
                Err(e) => println!("[katana] {e}"),
            },
            "local" | "l" => activate_local_engine(&engine, &cfg, &state).await,
            "status" | "s" => println!("[katana] {summary}"),
            "quit" | "exit" | "q" => {
                println!("[katana] bye.");
                break;
            }
            other => println!("[katana] unknown command '{other}': try open (v), local (l), status, quit"),
        }
    }
    0
}

#[cfg(test)]
mod local_engine_tests {
    use super::*;

    fn args_for(port: u16) -> MonitorArgs {
        MonitorArgs {
            port,
            local_model: None,
            cloud_model: "test/cloud".into(),
            openrouter_key: None,
            launch_strata: false,
            url: None,
            connection: None,
            credential_env: None,
            timeout_secs: 3.0,
            once: false,
            json: false,
            quiet: true,
            color: "never".into(),
            glyphs: "ascii".into(),
            theme: "dark".into(),
            interval_secs: 1.0,
            requests: 12,
            bootstrap: false,
            attach: false,
        }
    }

    /// Pressing `l` against a reachable Strata must (1) detect the slug the
    /// engine really serves, (2) register it for the orchestrator/swarm roles
    /// so the pipeline can route to it (and fail over to it), and (3) persist
    /// the choice so the next run boots it without a keypress.
    #[tokio::test]
    async fn l_registers_served_model_for_swarm_architect_reviewer() {
        // Mock Strata: the same /v1/models surface the real engine exposes.
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("bind mock strata");
        let addr = listener.local_addr().expect("mock addr");
        let app = axum::Router::new().route(
            "/v1/models",
            axum::routing::get(|| async {
                axum::Json(serde_json::json!({
                    "object": "list",
                    "data": [{ "id": "qwen-local-test", "object": "model", "owned_by": "strata" }]
                }))
            }),
        );
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let dir = std::env::temp_dir().join(format!(
            "katana-cli-l-{}-{}",
            std::process::id(),
            addr.port()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let engine = crate::build_engine_at(&dir);
        engine
            .db
            .upsert_provider(
                "strata",
                &format!("http://127.0.0.1:{}/v1", addr.port()),
                "",
                true,
            )
            .expect("seed strata provider");

        let cfg = args_for(0);
        let state = Arc::new(StdMutex::new(MonState::default()));
        activate_local_engine(&engine, &cfg, &state).await;

        for role in ["swarm", "architect", "reviewer"] {
            let rows = engine.db.roster_for_role(role);
            assert!(
                rows.iter()
                    .any(|r| r.enabled && r.model_slug == "qwen-local-test"),
                "role {role} was not registered for the local engine: {rows:?}"
            );
        }
        assert_eq!(
            engine.db.get_setting("monitor_local_model").as_deref(),
            Some("qwen-local-test"),
            "the served slug must be persisted for the next run"
        );
        assert_eq!(
            engine.db.get_setting("monitor_launch_strata").as_deref(),
            Some("true")
        );
        {
            let s = state.lock().unwrap();
            assert!(s.strata_ok, "dashboard must flip the local engine ONLINE");
            assert!(s.note.contains("ONLINE"), "note was: {}", s.note);
        }

        server.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
