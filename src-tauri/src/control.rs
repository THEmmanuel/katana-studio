//! Natural-language Studio Control Plane.
//!
//! A prompt arriving through the Studio `PromptBar`, `POST /v1/chat/completions`, or
//! `katana do "<instruction>"` is first checked against a fast deterministic intent
//! grammar. Anything that looks like a Studio mutation but does not match falls back to
//! an LLM JSON intent produced by the active Orchestrator model. Recognized intents are
//! applied to `katana.db` and broadcast over `/api/ws` so the canvas is always live.

use crate::db::{CrewRow, Db};
use crate::events::OrchEvent;
use crate::providers::Providers;
use crate::Engine;
use serde::Serialize;
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;

pub const DEFAULT_CREW: &str = "Hybrid Architect + Local Strata Swarm";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ControlIntent {
    AddNode {
        crew: Option<String>,
        role: String,
        model: String,
    },
    SetRoleModel {
        crew: Option<String>,
        role: String,
        node: Option<String>,
        model: String,
    },
    RemoveNode {
        crew: Option<String>,
        node: String,
    },
    ScaleSwarm {
        crew: Option<String>,
        count: usize,
        model: Option<String>,
    },
    ToggleBreakpoint {
        crew: Option<String>,
        target: Option<String>,
        enable: bool,
    },
    SetWorkspace {
        path: String,
    },
    SetAutoApprove {
        enabled: bool,
    },
    SetVerify {
        commands: String,
    },
    SetMaxRounds {
        rounds: u32,
    },
    SwitchCrew {
        name: String,
    },
    CycleCrew,
    Stats,
}

impl ControlIntent {
    pub fn name(&self) -> &'static str {
        match self {
            ControlIntent::AddNode { .. } => "add_node",
            ControlIntent::SetRoleModel { .. } => "set_role_model",
            ControlIntent::RemoveNode { .. } => "remove_node",
            ControlIntent::ScaleSwarm { .. } => "scale_swarm",
            ControlIntent::ToggleBreakpoint { .. } => "toggle_breakpoint",
            ControlIntent::SetWorkspace { .. } => "set_workspace",
            ControlIntent::SetAutoApprove { .. } => "set_auto_approve",
            ControlIntent::SetVerify { .. } => "set_verify",
            ControlIntent::SetMaxRounds { .. } => "set_max_rounds",
            ControlIntent::SwitchCrew { .. } => "switch_crew",
            ControlIntent::CycleCrew => "cycle_crew",
            ControlIntent::Stats => "stats",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ControlOutcome {
    pub handled: bool,
    pub intent: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub crew: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub graph: Option<Value>,
}

impl ControlOutcome {
    pub fn not_control() -> Self {
        Self {
            handled: false,
            intent: "none".into(),
            message: String::new(),
            crew: None,
            graph: None,
        }
    }

    pub fn to_json(&self) -> Value {
        serde_json::to_value(self).unwrap_or_else(|_| json!({ "handled": false }))
    }
}

// ---------------------------------------------------------------------------
// Public helpers
// ---------------------------------------------------------------------------

pub fn active_crew(db: &Db) -> String {
    db.get_setting("active_crew")
        .unwrap_or_else(|| DEFAULT_CREW.to_string())
}

pub fn fuzzy_crew(crews: &[CrewRow], query: &str) -> Option<CrewRow> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return None;
    }
    if let Some(c) = crews.iter().find(|c| c.name.eq_ignore_ascii_case(&q)) {
        return Some(c.clone());
    }
    if let Some(c) = crews
        .iter()
        .find(|c| c.name.to_lowercase().contains(&q) || q.contains(&c.name.to_lowercase()))
    {
        return Some(c.clone());
    }
    let tokens: Vec<&str> = q.split_whitespace().collect();
    let mut best: Option<(usize, CrewRow)> = None;
    for c in crews {
        let name = c.name.to_lowercase();
        let score = tokens.iter().filter(|t| name.contains(**t)).count();
        if score > 0 && best.as_ref().map(|(s, _)| score > *s).unwrap_or(true) {
            best = Some((score, c.clone()));
        }
    }
    best.map(|(_, c)| c)
}

/// Conservative detector: true only for utterances that clearly target Studio state.
/// Ordinary build requests such as "add authentication to the app" are rejected so they
/// flow to the normal orchestrator/pipeline path.
pub fn looks_like_control(text: &str) -> bool {
    let t = text.trim().to_lowercase();
    if t.is_empty() {
        return false;
    }
    if t.starts_with("add-node") {
        return true;
    }
    if looks_like_crew_builder(&t) {
        return true;
    }
    if t.starts_with("/stats") || t == "stats" || t.starts_with("show stats") {
        return true;
    }
    if t.starts_with("/cycle") || t == "cycle" || t.starts_with("cycle crew") {
        return true;
    }
    if t.contains("breakpoint") || t.contains("pause before") {
        return true;
    }
    if t.contains("auto approve") || t.contains("auto-approve") {
        return true;
    }
    if t.contains("verify command")
        || t.contains("verification command")
        || t.contains("test command")
        || t.starts_with("verify with ")
        || t.starts_with("set verify")
        || t.starts_with("clear verify")
        || t.starts_with("disable verify")
    {
        return true;
    }
    if t.contains("workspace")
        && (t.starts_with("set ") || t.starts_with("change ") || t.starts_with("use "))
    {
        return true;
    }
    if t.starts_with("switch crew") || t.starts_with("use crew") || t.starts_with("activate crew") {
        return true;
    }
    if t.contains("max rounds") || t.contains("max_rounds") || t.contains("review rounds") {
        return true;
    }
    if t.starts_with("scale ") && (t.contains("swarm") || t.contains("worker")) {
        return true;
    }
    let mutation_verb = [
        "add ", "append ", "insert ", "remove ", "delete ", "drop ", "set ", "swap ", "switch ",
        "assign ", "change ", "move ", "use ",
    ]
    .iter()
    .any(|v| t.starts_with(v));
    if !mutation_verb {
        return false;
    }
    let role_words = [
        "swarm",
        "worker",
        "crew",
        "architect",
        "reviewer",
        "node",
        "orchestrator",
    ];
    let model_words = [
        "claude",
        "haiku",
        "sonnet",
        "opus",
        "gemini",
        "deepseek",
        "qwen",
        "local",
        "strata",
        "openrouter",
        "venice",
        "gpt",
    ];
    role_words.iter().any(|r| t.contains(r)) || model_words.iter().any(|m| t.contains(m))
}

/// Parse and execute a control utterance. Returns `handled: false` for normal tasks.
pub async fn handle(engine: &Arc<Engine>, text: &str) -> ControlOutcome {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return ControlOutcome::not_control();
    }
    // Step 12: natural-language multi-stage crew builder (deterministic).
    if looks_like_crew_builder(trimmed) {
        return build_crew_nl(engine, trimmed).await;
    }
    let intent = match parse_deterministic(trimmed) {
        Some(i) => i,
        None => {
            if !looks_like_control(trimmed) {
                return ControlOutcome::not_control();
            }
            match parse_with_llm(engine, trimmed).await {
                Some(i) => i,
                None => return ControlOutcome::not_control(),
            }
        }
    };

    let name = intent.name();
    match execute(engine, intent).await {
        Ok(mut outcome) => {
            outcome.intent = name.into();
            outcome
        }
        Err(e) => ControlOutcome {
            handled: true,
            intent: name.into(),
            message: format!("Control error: {}", e),
            crew: None,
            graph: None,
        },
    }
}

// ---------------------------------------------------------------------------
// Deterministic parsing
// ---------------------------------------------------------------------------

fn clean(s: &str) -> String {
    s.trim()
        .trim_matches(|c| {
            matches!(
                c,
                '"' | '\'' | '.' | ',' | '!' | '?' | ':' | ';' | ')' | '(' | '`'
            )
        })
        .trim()
        .to_string()
}

fn after_ci<'a>(text: &'a str, marker: &str) -> Option<&'a str> {
    let lower = text.to_lowercase();
    let idx = lower.find(&marker.to_lowercase())?;
    Some(&text[idx + marker.len()..])
}

fn strip_prefix_ci(text: &str, prefix: &str) -> String {
    if text.to_lowercase().starts_with(&prefix.to_lowercase()) {
        text[prefix.len()..].to_string()
    } else {
        text.to_string()
    }
}

fn strip_suffix_ci(text: &str, suffix: &str) -> String {
    let lower = text.to_lowercase();
    let sl = suffix.to_lowercase();
    if lower.ends_with(&sl) {
        text[..text.len() - suffix.len()].to_string()
    } else {
        text.to_string()
    }
}

fn first_number(text: &str) -> Option<u32> {
    for tok in text.split(|c: char| !c.is_ascii_digit()) {
        if !tok.is_empty() {
            if let Ok(n) = tok.parse::<u32>() {
                return Some(n);
            }
        }
    }
    None
}

fn detect_role(lower: &str) -> Option<&'static str> {
    if lower.contains("reviewer") {
        Some("reviewer")
    } else if lower.contains("orchestrator") {
        Some("orchestrator")
    } else if lower.contains("architect") {
        Some("architect")
    } else if lower.contains("image studio") || lower.contains("image") {
        Some("image")
    } else if lower.contains("swarm") || lower.contains("worker") {
        Some("swarm")
    } else {
        None
    }
}

fn add_role(lower: &str) -> &'static str {
    if lower.contains("reviewer") {
        "reviewer"
    } else if lower.contains("swarm") || lower.contains("worker") {
        "swarm"
    } else if lower.contains("architect") {
        "architect"
    } else if lower.contains("image") {
        "image"
    } else if lower.contains("orchestrator") {
        "orchestrator"
    } else {
        "swarm"
    }
}

fn normalize_model_phrase(raw: &str) -> String {
    let mut s = clean(raw);
    for p in [
        "please ", "the ", "a ", "an ", "new ", "another ", "extra ", "some ", "one ",
    ] {
        s = strip_prefix_ci(&s, p);
    }
    for p in [
        " worker",
        " node",
        " model",
        " agent",
        " please",
        " into",
        " crew",
        " swarm",
    ] {
        s = strip_suffix_ci(&s, p);
    }
    clean(&s)
}

fn extract_crew(raw: &str) -> Option<String> {
    let mut s = clean(raw);
    for p in ["the current ", "current ", "the ", "a ", "an ", "my ", "our "] {
        s = strip_prefix_ci(&s, p);
    }
    for p in [" please", " swarm", " worker", " node", " crew"] {
        s = strip_suffix_ci(&s, p);
    }
    let lower = s.trim().to_lowercase();
    if lower.is_empty()
        || matches!(
            lower.as_str(),
            "swarm" | "worker" | "crew" | "node" | "current" | "local swarm" | "this"
        )
    {
        None
    } else {
        Some(s.trim().to_string())
    }
}

pub fn parse_deterministic(text: &str) -> Option<ControlIntent> {
    let lower = text.trim().to_lowercase();

    if lower == "/stats" || lower == "stats" || lower.starts_with("show stats") {
        return Some(ControlIntent::Stats);
    }
    if lower == "/cycle" || lower == "cycle" || lower.starts_with("cycle crew") {
        return Some(ControlIntent::CycleCrew);
    }

    // Structured CLI form: add-node crew=... role=... model=...
    if lower.starts_with("add-node") {
        let mut crew = None;
        let mut role = "swarm".to_string();
        let mut model = None;
        for tok in text.split_whitespace().skip(1) {
            if let Some(v) = tok.strip_prefix("crew=") {
                crew = Some(clean(v));
            } else if let Some(v) = tok.strip_prefix("role=") {
                role = clean(v).to_lowercase();
            } else if let Some(v) = tok.strip_prefix("model=") {
                model = Some(clean(v));
            }
        }
        if let Some(m) = model {
            if !m.is_empty() {
                return Some(ControlIntent::AddNode { crew, role, model: m });
            }
        }
        return None;
    }

    // Workspace path.
    if lower.contains("workspace") {
        if let Some(rest) = after_ci(text, "workspace") {
            let raw_rest = rest;
            let path = if let Some(idx) = raw_rest.to_lowercase().find(" to ") {
                &raw_rest[idx + 4..]
            } else if let Some(idx) = raw_rest.find('=') {
                &raw_rest[idx + 1..]
            } else {
                raw_rest
            };
            let path = clean(path);
            if !path.is_empty() {
                return Some(ControlIntent::SetWorkspace { path });
            }
        }
    }

    // Verification gate (completion oracle: tests / linters).
    if lower.contains("verify command")
        || lower.contains("verification command")
        || lower.contains("test command")
        || lower.starts_with("verify with ")
        || lower.contains("set verify")
        || lower.contains("clear verify")
        || lower.contains("disable verify")
    {
        let off = ["disable", "clear", "remove", "turn off"]
            .iter()
            .any(|w| lower.contains(w));
        if off {
            return Some(ControlIntent::SetVerify {
                commands: String::new(),
            });
        }
        let raw = after_ci(text, "verify command to")
            .or_else(|| after_ci(text, "verification command to"))
            .or_else(|| after_ci(text, "test command to"))
            .or_else(|| after_ci(text, "verify with"))
            .or_else(|| after_ci(text, "set verify"))
            .map(|s| {
                let s = s.trim().trim_matches('"').trim_matches('\'').trim();
                s.strip_prefix("to ").unwrap_or(s).trim().to_string()
            })
            .filter(|s| !s.is_empty());
        if let Some(c) = raw {
            return Some(ControlIntent::SetVerify { commands: c });
        }
    }

    // Auto-approve writes.
    if lower.contains("auto approve") || lower.contains("auto-approve") {
        let off = ["disable", "turn off", " off", "false", "stop"]
            .iter()
            .any(|w| lower.contains(w));
        return Some(ControlIntent::SetAutoApprove { enabled: !off });
    }

    // Review round cap.
    if lower.contains("max rounds")
        || lower.contains("max_rounds")
        || lower.contains("review rounds")
    {
        if let Some(n) = first_number(text) {
            return Some(ControlIntent::SetMaxRounds { rounds: n.max(1) });
        }
    }

    // Breakpoints.
    if lower.contains("breakpoint") || lower.contains("pause before") {
        let off = ["disable", "turn off", "remove", "clear", " off"]
            .iter()
            .any(|w| lower.contains(w));
        let target = after_ci(text, "pause before")
            .map(|r| clean(r.split_whitespace().next().unwrap_or("")))
            .filter(|s| !s.is_empty());
        let target = if !off && target.is_none() {
            Some("swarm".to_string())
        } else {
            target
        };
        return Some(ControlIntent::ToggleBreakpoint {
            crew: None,
            target,
            enable: !off,
        });
    }

    // Switch active crew.
    for marker in [
        "switch crew to ",
        "switch to crew ",
        "use crew ",
        "activate crew ",
        "set active crew to ",
    ] {
        if let Some(rest) = after_ci(text, marker) {
            let name = clean(rest);
            if !name.is_empty() {
                return Some(ControlIntent::SwitchCrew { name });
            }
        }
    }

    // Scale the swarm.
    if lower.starts_with("scale ") {
        if let Some(n) = first_number(text) {
            let model = if lower.contains("deepseek") {
                Some("deepseek-v3.2-moe".to_string())
            } else if lower.contains("claude") || lower.contains("haiku") {
                Some("claude haiku".to_string())
            } else {
                None
            };
            return Some(ControlIntent::ScaleSwarm {
                crew: None,
                count: n as usize,
                model,
            });
        }
    }

    // Remove a node / worker.
    if lower.starts_with("remove ") || lower.starts_with("delete ") || lower.starts_with("drop ") {
        for tok in text.split_whitespace().skip(1) {
            let c = clean(tok);
            let cl = c.to_lowercase();
            if cl == "worker" || cl == "node" || cl == "the" {
                continue;
            }
            if cl.starts_with("swarm")
                || cl.starts_with("architect")
                || cl.starts_with("reviewer")
                || cl.starts_with("orchestrator")
            {
                return Some(ControlIntent::RemoveNode {
                    crew: None,
                    node: c,
                });
            }
        }
        if lower.contains("last") && (lower.contains("swarm") || lower.contains("worker")) {
            return Some(ControlIntent::RemoveNode {
                crew: None,
                node: "last-swarm".into(),
            });
        }
    }

    // Set / swap / assign a role's model.
    let assign_verb = ["set ", "swap ", "assign ", "change ", "update ", "switch "]
        .iter()
        .any(|v| lower.starts_with(v));
    if assign_verb {
        if let Some(role) = detect_role(&lower) {
            let model = after_ci(text, " to ")
                .map(clean)
                .or_else(|| after_ci(text, " model ").map(clean))
                .or_else(|| after_ci(text, "=").map(clean))
                .unwrap_or_default();
            if !model.is_empty()
                && !model.to_lowercase().contains("breakpoint")
                && !model.to_lowercase().contains("workspace")
            {
                // Keep an explicit node hint like "swarm-b" so per-node swaps
                // ("switch swarm-b to qwen3 coder") don't silently fall back to
                // the first node of the role.
                let node_hint = text.split_whitespace().map(clean).find(|w| {
                    let wl = w.to_lowercase();
                    (wl.starts_with("swarm")
                        || wl.starts_with("architect")
                        || wl.starts_with("reviewer")
                        || wl.starts_with("orchestrator"))
                        && wl.contains('-')
                });
                return Some(ControlIntent::SetRoleModel {
                    crew: None,
                    role: role.to_string(),
                    node: node_hint,
                    model,
                });
            }
        }
    }

    // Add a worker/node/model.
    if lower.starts_with("add ")
        || lower.starts_with("append ")
        || lower.starts_with("insert ")
    {
        let body = text
            .split_once(char::is_whitespace)
            .map(|(_, rest)| rest)
            .unwrap_or("");
        let (model_raw, crew_raw) = if let Some(idx) = body.to_lowercase().find(" to ") {
            (&body[..idx], &body[idx + 4..])
        } else {
            (body, "")
        };
        let role = if let Some(rest) = after_ci(body, " as ") {
            let lower_rest = rest.to_lowercase();
            if lower_rest.contains("architect") {
                "architect"
            } else if lower_rest.contains("reviewer") {
                "reviewer"
            } else if lower_rest.contains("image") {
                "image"
            } else if lower_rest.contains("orchestrator") {
                "orchestrator"
            } else {
                "swarm"
            }
        } else {
            add_role(&lower)
        };
        let model = normalize_model_phrase(model_raw);
        if !model.is_empty() {
            return Some(ControlIntent::AddNode {
                crew: extract_crew(crew_raw),
                role: role.to_string(),
                model,
            });
        }
    }

    None
}

// ---------------------------------------------------------------------------
// LLM fallback
// ---------------------------------------------------------------------------

async fn parse_with_llm(engine: &Arc<Engine>, text: &str) -> Option<ControlIntent> {
    let messages = json!([{ "role": "user", "content": text }]);
    let plan = engine.db.resolve_route("orchestrator", &messages)?;

    let prompt = json!([
        {
            "role": "system",
            "content": "You translate KATANA Studio natural-language control commands into ONE JSON object.\n\
                        Actions: add_node, set_role_model, remove_node, scale_swarm, toggle_breakpoint, \
                        set_workspace, set_auto_approve, set_max_rounds, switch_crew.\n\
                        Fields: action, crew (optional), role, node (optional), model, count, enabled, path, rounds.\n\
                        Reply with JSON only — no prose, no fences."
        },
        { "role": "user", "content": text }
    ]);
    let body = Providers::build_body(&plan.model, prompt, false, &json!({ "temperature": 0 }));
    let fut = engine.providers.chat(&plan.provider, &body);
    let v = tokio::time::timeout(Duration::from_secs(12), fut)
        .await
        .ok()?
        .ok()?;
    let content = v
        .pointer("/choices/0/message/content")
        .and_then(|c| c.as_str())?;
    let start = content.find('{')?;
    let end = content.rfind('}')?;
    if end <= start {
        return None;
    }
    let obj: Value = serde_json::from_str(&content[start..=end]).ok()?;
    intent_from_json(&obj)
}

fn intent_from_json(v: &Value) -> Option<ControlIntent> {
    let action = v
        .get("action")
        .or_else(|| v.get("intent"))
        .and_then(|a| a.as_str())?
        .trim()
        .to_lowercase()
        .replace('-', "_");
    let crew = v
        .get("crew")
        .and_then(|c| c.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let role = v
        .get("role")
        .and_then(|r| r.as_str())
        .unwrap_or("swarm")
        .to_lowercase();
    let model = v
        .get("model")
        .and_then(|m| m.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    let node = v
        .get("node")
        .and_then(|n| n.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let count = v.get("count").and_then(|c| c.as_u64()).unwrap_or(0) as usize;
    let enabled = v.get("enabled").and_then(|e| e.as_bool()).unwrap_or(true);
    let path = v
        .get("path")
        .and_then(|p| p.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    let rounds = v.get("rounds").and_then(|r| r.as_u64()).unwrap_or(0) as u32;

    match action.as_str() {
        "add_node" | "add_worker" | "add_model" => {
            if model.is_empty() {
                None
            } else {
                Some(ControlIntent::AddNode { crew, role, model })
            }
        }
        "set_role_model" | "swap_model" | "assign_model" | "set_model" => {
            if model.is_empty() {
                None
            } else {
                Some(ControlIntent::SetRoleModel {
                    crew,
                    role,
                    node,
                    model,
                })
            }
        }
        "remove_node" | "remove_worker" | "delete_node" => Some(ControlIntent::RemoveNode {
            crew,
            node: node.unwrap_or_default(),
        }),
        "scale_swarm" | "scale" => Some(ControlIntent::ScaleSwarm {
            crew,
            count,
            model: if model.is_empty() { None } else { Some(model) },
        }),
        "toggle_breakpoint" | "breakpoint" => Some(ControlIntent::ToggleBreakpoint {
            crew,
            target: node,
            enable: enabled,
        }),
        "set_workspace" | "workspace" => {
            if path.is_empty() {
                None
            } else {
                Some(ControlIntent::SetWorkspace { path })
            }
        }
        "set_auto_approve" | "auto_approve" => Some(ControlIntent::SetAutoApprove { enabled }),
        "set_max_rounds" | "max_rounds" => Some(ControlIntent::SetMaxRounds {
            rounds: rounds.max(1),
        }),
        "switch_crew" | "use_crew" => crew.map(|name| ControlIntent::SwitchCrew { name }),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Execution
// ---------------------------------------------------------------------------

async fn execute(engine: &Arc<Engine>, intent: ControlIntent) -> Result<ControlOutcome, String> {
    match intent {
        ControlIntent::AddNode {
            crew,
            role,
            model,
        } => add_node(engine, crew, &role, &model).await,
        ControlIntent::SetRoleModel {
            crew,
            role,
            node,
            model,
        } => set_role_model(engine, crew, &role, node, &model).await,
        ControlIntent::RemoveNode { crew, node } => remove_node(engine, crew, &node).await,
        ControlIntent::ScaleSwarm {
            crew,
            count,
            model,
        } => scale_swarm(engine, crew, count, model).await,
        ControlIntent::ToggleBreakpoint {
            crew,
            target,
            enable,
        } => toggle_breakpoint(engine, crew, target, enable).await,
        ControlIntent::SetWorkspace { path } => {
            engine.db.set_setting("workspace_dir", &path);
            // Step 13: staged proposals are workspace-relative — flushing them
            // into a DIFFERENT workspace would write the wrong project's files.
            engine.db.clear_proposed_files(&engine.current_session.lock().await.clone());
            let summary = format!("Workspace set to {}", path);
            emit_config(engine, "workspace_dir", json!(path), summary.clone());
            Ok(outcome(
                "set_workspace",
                summary,
                None,
                None,
            ))
        }
        ControlIntent::SetAutoApprove { enabled } => {
            engine
                .db
                .set_setting("auto_approve_writes", if enabled { "true" } else { "false" });
            // Step 13 (autopilot): switching ON must finish the pending work,
            // not just ack — immediately write every file the interrupted run
            // staged for approval, then report exactly what landed.
            let mut suffix = String::new();
            if enabled {
                let (written, failed) = crate::pipeline::apply_pending_proposals(engine).await;
                if written > 0 || failed > 0 {
                    suffix = format!(
                        " Autopilot applied {written} staged file(s) from the pending run{}.",
                        if failed > 0 {
                            format!(" — {failed} could not be written (check merge conflicts)")
                        } else {
                            String::new()
                        }
                    );
                    let sid = engine.current_session.lock().await.clone();
                    let board = engine.db.list_board(&sid);
                    engine.bus.emit(OrchEvent::BoardUpdated {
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
                        " No staged files were pending — every future run writes straight to the workspace."
                            .into();
                }
            }
            let summary = format!(
                "Auto-approve writes {}.{suffix}",
                if enabled { "enabled" } else { "disabled" }
            );
            emit_config(
                engine,
                "auto_approve_writes",
                json!(enabled),
                summary.clone(),
            );
            Ok(outcome("set_auto_approve", summary, None, None))
        }
        ControlIntent::SetVerify { commands } => {
            let cleared = commands.trim().is_empty();
            engine
                .db
                .set_setting("verify_commands", if cleared { "" } else { &commands });
            let summary = if cleared {
                "Verification gate cleared — runs no longer self-verify with tests/linters."
                    .to_string()
            } else {
                format!(
                    "Verification gate set: every run now executes `{commands}` after writing files and is not done until it passes (bounded by max_rounds)."
                )
            };
            emit_config(engine, "verify_commands", json!(commands), summary.clone());
            Ok(outcome("set_verify", summary, None, None))
        }
        ControlIntent::SetMaxRounds { rounds } => {
            engine.pipeline.lock().await.max_rounds = rounds;
            engine.db.set_setting("max_rounds", &rounds.to_string());
            let summary = format!("Review loop capped at {} round(s).", rounds);
            emit_config(engine, "max_rounds", json!(rounds), summary.clone());
            Ok(outcome("set_max_rounds", summary, None, None))
        }
        ControlIntent::SwitchCrew { name } => switch_crew(engine, &name).await,
        ControlIntent::CycleCrew => cycle_crew(engine).await,
        ControlIntent::Stats => stats(engine).await,
    }
}

fn outcome(
    intent: &str,
    message: String,
    crew: Option<String>,
    graph: Option<Value>,
) -> ControlOutcome {
    ControlOutcome {
        handled: true,
        intent: intent.into(),
        message,
        crew,
        graph,
    }
}

// ---- Step 12: natural-language multi-stage crew builder ---------------------

pub fn looks_like_crew_builder(text: &str) -> bool {
    let l = text.to_lowercase();
    l.contains("create crew")
        || l.contains("build crew")
        || l.contains("new crew")
        || l.contains("create workflow")
        || l.contains("build workflow")
        || l.contains("named workflow")
}

/// Parse prompts like:
/// `create crew katana-swarm1: stage 1 indexer openrouter/qwen/qwen3-coder
///  assistant strata/qwen; stage 2 taskmaster anthropic/claude-haiku-4.5
///  assistant strata/qwen; stage 3 swarm deepseek/deepseek-chat,
///  openrouter/qwen/qwen3-coder, strata/qwen; stage 4 reviewer
///  google/gemini-2.5-pro` into a saved crew graph + broadcast.
async fn build_crew_nl(engine: &Arc<Engine>, text: &str) -> ControlOutcome {
    let mut name = String::new();
    for marker in [
        "create crew",
        "build crew",
        "new crew",
        "create workflow",
        "build workflow",
        "named workflow",
    ] {
        if let Some(idx) = text.to_lowercase().find(marker) {
            let rest = &text[idx + marker.len()..];
            name = rest
                .split(':')
                .next()
                .unwrap_or("")
                .trim()
                .trim_start_matches("named")
                .trim()
                .to_string();
            break;
        }
    }
    if name.is_empty() {
        name = "katana-swarm1".to_string();
    }
    let body = text.splitn(2, ':').nth(1).unwrap_or(text);
    let mut stages: Vec<(String, Vec<String>, Option<String>)> = Vec::new();
    for seg in body.split(';') {
        let seg = seg.trim();
        if seg.is_empty() {
            continue;
        }
        let lower = seg.to_lowercase();
        let role = if lower.contains("indexer") || lower.contains("context") || lower.contains("reducer") {
            "indexer"
        } else if lower.contains("taskmaster") || lower.contains("architect") {
            "architect"
        } else if lower.contains("reviewer") || lower.contains("final") {
            "reviewer"
        } else {
            "swarm"
        };
        let mut models = Vec::new();
        let mut assistant = None;
        let mut cur_is_assistant = false;
        for tok in seg.split([',', ' ', '+']).filter(|t| !t.is_empty()) {
            let tl = tok.to_lowercase();
            if tl == "assistant" || tl == "paired" || tl == "pair" {
                cur_is_assistant = true;
                continue;
            }
            if tl.contains("indexer")
                || tl.contains("taskmaster")
                || tl.contains("architect")
                || tl.contains("reviewer")
                || tl.contains("swarm")
                || tl == "dev"
                || tl.starts_with("stage")
            {
                cur_is_assistant = false;
                continue;
            }
            let is_model = tl.contains('/')
                || matches!(
                    tl.as_str(),
                    "strata" | "qwen" | "openrouter" | "anthropic" | "google" | "venice" | "deepseek" | "local"
                );
            if !is_model {
                continue;
            }
            if cur_is_assistant {
                assistant = Some(tok.to_string());
                cur_is_assistant = false;
            } else {
                models.push(tok.to_string());
            }
        }
        if !models.is_empty() {
            stages.push((role.to_string(), models, assistant));
        }
    }
    if stages.is_empty() {
        return ControlOutcome::not_control();
    }
    let mut nodes = vec![json!({
        "id": "orchestrator", "position": { "x": 20, "y": 210 },
        "data": { "kind": "orchestrator", "title": "ORCHESTRATOR", "accent": "violet",
                  "toolIcon": "hub", "status": "Routing", "model": "Rule-Based Engine",
                  "models": ["Rule-Based Engine"] }
    })];
    let mut edges: Vec<Value> = Vec::new();
    let mut prev = "orchestrator".to_string();
    let mut y = 60;
    let mut stage_count = 0usize;
    for (role, models, assistant) in stages {
        stage_count += 1;
        let kind = match role.as_str() {
            "indexer" | "architect" => "architect",
            "reviewer" => "reviewer",
            _ => "swarm",
        };
        let title = match role.as_str() {
            "indexer" => "INDEXER / CONTEXT REDUCER",
            "architect" => "TASKMASTER / ARCHITECT",
            "reviewer" => "FINAL REVIEWER",
            _ => "DEV SWARM",
        };
        let accent = match kind {
            "swarm" => "emerald",
            "reviewer" => "amber",
            _ => "cyan",
        };
        let mut stage_ids: Vec<String> = Vec::new();
        for (mi, m) in models.iter().enumerate() {
            let id = format!(
                "{kind}-{stage_count}{}",
                if mi == 0 { String::new() } else { (mi + 1).to_string() }
            );
            let mut data = json!({
                "kind": kind, "title": title, "tag": format!("#{stage_count}"),
                "accent": accent,
                "provider": provider_display(m.split('/').next().unwrap_or("")),
                "model": m, "models": [m], "status": "Idle", "statusState": "idle",
            });
            if let Some(a) = &assistant {
                data["assistant"] = json!(a);
            }
            nodes.push(json!({
                "id": id,
                "position": { "x": 300 + stage_count as i32 * 180, "y": y + mi as i32 * 90 },
                "data": data,
            }));
            stage_ids.push(id);
        }
        for sid in &stage_ids {
            edges.push(json!({
                "id": format!("e-{prev}-{sid}"), "source": prev, "target": sid,
                "sourceHandle": "orch-out-mid", "targetHandle": format!("{kind}-in"),
                "wire": accent,
            }));
        }
        prev = stage_ids.last().cloned().unwrap_or(prev);
        y += 120;
    }
    let graph = json!({ "nodes": nodes, "edges": edges });
    engine.db.upsert_crew(&name, &graph.to_string());
    let slug = crate::server::crew_slug(&name);
    engine.bus.emit(OrchEvent::CrewGraphUpdated {
        crew: name.clone(),
        graph: graph.clone(),
        summary: Some(format!(
            "crew '{name}' built from natural language ({stage_count} stages); slug '{slug}' on /v1/models"
        )),
    });
    outcome(
        "build_crew",
        format!(
            "Built crew '{name}' with {stage_count} stage(s); model slug '{slug}' exposed on /v1/models."
        ),
        Some(name),
        Some(graph),
    )
}

fn emit_config(engine: &Arc<Engine>, key: &str, value: Value, summary: String) {
    engine.bus.emit(OrchEvent::ConfigUpdated {
        key: key.into(),
        value,
        summary: Some(summary),
    });
}

fn resolve_crew(db: &Db, requested: Option<&str>) -> Result<CrewRow, String> {
    let crews = db.list_crews();
    if crews.is_empty() {
        return Err("no crews exist in katana.db".into());
    }
    if let Some(q) = requested {
        let q = q.trim();
        if !q.is_empty() && !matches!(q.to_lowercase().as_str(), "current" | "current crew") {
            if let Some(c) = fuzzy_crew(&crews, q) {
                return Ok(c);
            }
        }
    }
    let active = active_crew(db);
    fuzzy_crew(&crews, &active).ok_or_else(|| format!("active crew '{}' not found", active))
}

fn load_graph(crew: &CrewRow) -> Value {
    serde_json::from_str(&crew.graph_json).unwrap_or_else(|_| json!({"nodes":[],"edges":[]}))
}

fn save_graph(
    engine: &Arc<Engine>,
    crew: &str,
    graph: &Value,
    summary: String,
) -> ControlOutcome {
    engine.db.upsert_crew(crew, &graph.to_string());
    engine.bus.emit(OrchEvent::CrewGraphUpdated {
        crew: crew.to_string(),
        graph: graph.clone(),
        summary: Some(summary.clone()),
    });
    outcome("crew_graph_updated", summary, Some(crew.to_string()), Some(graph.clone()))
}

struct ResolvedModel {
    provider_name: String,
    slug: String,
    label: String,
}

fn provider_display(name: &str) -> &'static str {
    match name {
        "strata" => "Strata Local",
        "openrouter" => "OpenRouter",
        "venice" => "Venice AI",
        "exa" => "Exa Search",
        _ => "Custom",
    }
}

fn resolve_model(db: &Db, phrase: &str) -> ResolvedModel {
    let strata_id = db.provider_by_name("strata").map(|p| p.id);
    let strata_slug = db
        .roster_for_role("swarm")
        .iter()
        .find(|r| Some(r.provider_id) == strata_id)
        .map(|r| r.model_slug.clone())
        .or_else(|| std::env::var("STRATA_MODEL").ok())
        .unwrap_or_else(|| "qwen4-35b-a3b-ud-iq4_xs".to_string());

    let p = phrase.trim().to_lowercase();
    let (provider_name, slug): (&str, String) = if p.contains("haiku") {
        ("openrouter", "~anthropic/claude-haiku-latest".into())
    } else if p.contains("opus") {
        ("openrouter", "~anthropic/claude-opus-latest".into())
    } else if p.contains("sonnet") || p.contains("claude") {
        ("openrouter", "~anthropic/claude-sonnet-latest".into())
    } else if p.contains("gemini") {
        ("openrouter", "google/gemini-2.5-flash".into())
    } else if p.contains("gpt") || p.contains("openai") {
        ("openrouter", "openai/gpt-5-sol".into())
    } else if p.contains("deepseek") {
        if p.contains("v3") || p.contains("moe") || p.contains("local") || p.contains("strata") {
            ("strata", "deepseek-v3.2-moe".into())
        } else {
            ("openrouter", "deepseek/deepseek-chat".into())
        }
    } else if p.contains("qwen") {
        if p.contains("local") || p.contains("strata") || p.contains("qwen4") {
            ("strata", strata_slug.clone())
        } else {
            ("openrouter", "qwen/qwen3-coder".into())
        }
    } else if p.contains('/') || p.starts_with('~') {
        ("openrouter", phrase.trim().to_string())
    } else if p.contains("local")
        || p.contains("strata")
        || p.trim() == "worker"
        || p.trim() == "node"
        || p.trim().is_empty()
    {
        ("strata", strata_slug.clone())
    } else {
        ("openrouter", "~anthropic/claude-sonnet-latest".into())
    };

    ResolvedModel {
        provider_name: provider_name.to_string(),
        slug,
        label: provider_display(provider_name).to_string(),
    }
}

fn model_from_graph(graph: &Value) -> Option<ResolvedModel> {
    let node = graph
        .get("nodes")?
        .as_array()?
        .iter()
        .find(|n| n.pointer("/data/kind").and_then(|k| k.as_str()) == Some("swarm"))?;
    let slug = node.pointer("/data/model")?.as_str()?.to_string();
    let label = node
        .pointer("/data/provider")
        .and_then(|p| p.as_str())
        .unwrap_or("Strata Local")
        .to_string();
    let provider_name = if label.to_lowercase().contains("openrouter") {
        "openrouter"
    } else if label.to_lowercase().contains("venice") {
        "venice"
    } else {
        "strata"
    };
    Some(ResolvedModel {
        provider_name: provider_name.into(),
        slug,
        label,
    })
}

fn assign_roster(db: &Db, model: &ResolvedModel, role: &str, replace: bool) {
    let Some(provider) = db.provider_by_name(&model.provider_name) else {
        return;
    };
    let rows = db.all_roster();
    if replace {
        for r in rows
            .iter()
            .filter(|r| r.role_tag == role && r.model_slug != model.slug && r.enabled)
        {
            db.set_roster_enabled(r.id, false);
        }
    }
    let exists = rows.iter().any(|r| {
        r.provider_id == provider.id
            && r.model_slug == model.slug
            && r.role_tag == role
            && r.enabled
    });
    if !exists {
        let _ = db.add_roster_model(provider.id, &model.slug, role);
    }
}

fn role_to_kind(role: &str) -> &'static str {
    match role {
        "architect" => "architect",
        "reviewer" => "reviewer",
        "image" => "image",
        "orchestrator" => "orchestrator",
        _ => "swarm",
    }
}

fn node_kind(graph: &Value, id: &str) -> Option<String> {
    graph
        .get("nodes")?
        .as_array()?
        .iter()
        .find(|n| n.get("id").and_then(|i| i.as_str()) == Some(id))?
        .pointer("/data/kind")?
        .as_str()
        .map(String::from)
}

fn first_id(graph: &Value, kind: &str) -> Option<String> {
    graph
        .get("nodes")?
        .as_array()?
        .iter()
        .find(|n| n.pointer("/data/kind").and_then(|k| k.as_str()) == Some(kind))?
        .get("id")?
        .as_str()
        .map(String::from)
}

fn ids_of_kind(graph: &Value, kind: &str) -> Vec<String> {
    graph
        .get("nodes")
        .and_then(|n| n.as_array())
        .map(|nodes| {
            nodes
                .iter()
                .filter(|n| n.pointer("/data/kind").and_then(|k| k.as_str()) == Some(kind))
                .filter_map(|n| n.get("id").and_then(|i| i.as_str()).map(String::from))
                .collect()
        })
        .unwrap_or_default()
}

fn next_node_id(graph: &Value, prefix: &str) -> String {
    let mut i = 1;
    loop {
        let id = format!("{}-{}", prefix, i);
        let exists = graph
            .get("nodes")
            .and_then(|n| n.as_array())
            .map(|nodes| {
                nodes
                    .iter()
                    .any(|n| n.get("id").and_then(|x| x.as_str()) == Some(id.as_str()))
            })
            .unwrap_or(false);
        if !exists {
            return id;
        }
        i += 1;
    }
}

fn add_edge(graph: &mut Value, id: String, source: String, target: String, wire: &str) {
    let edges_has_id = graph
        .get("edges")
        .and_then(|e| e.as_array())
        .map(|edges| {
            edges
                .iter()
                .any(|e| e.get("id").and_then(|x| x.as_str()) == Some(id.as_str()))
        })
        .unwrap_or(false);
    if edges_has_id {
        return;
    }
    if let Some(edges) = graph.get_mut("edges").and_then(|e| e.as_array_mut()) {
        edges.push(json!({
            "id": id,
            "source": source,
            "target": target,
            "wire": wire
        }));
    }
}

fn make_node(
    id: &str,
    role: &str,
    model: &ResolvedModel,
    position: Value,
    index: usize,
) -> Value {
    let (kind, title, accent) = match role {
        "architect" => ("architect", "ARCHITECT", "cyan"),
        "reviewer" => ("reviewer", "REVIEWER", "amber"),
        "image" => ("image", "IMAGE STUDIO", "magenta"),
        "orchestrator" => ("orchestrator", "ORCHESTRATOR", "violet"),
        _ => ("swarm", "DEV SWARM", "emerald"),
    };
    let mut data = json!({
        "kind": kind,
        "title": title,
        "accent": accent,
        "provider": model.label,
        "model": model.slug,
        "models": [model.slug.clone()],
        "status": "Idle",
        "statusState": "idle",
        "spec": [format!("Added via control plane ({})", model.slug)]
    });
    if kind == "swarm" {
        data["tag"] = json!(format!("#{}", index));
    }
    json!({
        "id": id,
        "position": position,
        "data": data
    })
}

fn push_node(graph: &mut Value, node: Value) {
    if graph.get("nodes").map(|n| n.is_array()).unwrap_or(false) != true {
        graph["nodes"] = json!([]);
    }
    if let Some(nodes) = graph.get_mut("nodes").and_then(|n| n.as_array_mut()) {
        nodes.push(node);
    }
}

fn position_for(graph: &Value, role: &str) -> Value {
    match role {
        "architect" => json!({"x": 330, "y": 250 + ids_of_kind(graph, "architect").len() * 140}),
        "reviewer" => json!({"x": 990, "y": 110 + ids_of_kind(graph, "reviewer").len() * 140}),
        "image" => json!({"x": 990, "y": 330 + ids_of_kind(graph, "image").len() * 140}),
        _ => json!({"x": 660, "y": 70 + ids_of_kind(graph, "swarm").len() * 155}),
    }
}

async fn add_node(
    engine: &Arc<Engine>,
    crew_req: Option<String>,
    role: &str,
    model_phrase: &str,
) -> Result<ControlOutcome, String> {
    let crew = resolve_crew(&engine.db, crew_req.as_deref())?;
    let mut graph = load_graph(&crew);
    let model = resolve_model(&engine.db, model_phrase);
    let role = if role.is_empty() { "swarm" } else { role };
    let kind = role_to_kind(role);

    let prefix = match kind {
        "architect" => "architect",
        "reviewer" => "reviewer",
        "image" => "image",
        "orchestrator" => "orchestrator",
        _ => "swarm",
    };
    let id = next_node_id(&graph, prefix);
    let index = ids_of_kind(&graph, "swarm").len() + 1;
    let position = position_for(&graph, role);
    let node = make_node(&id, role, &model, position, index);
    push_node(&mut graph, node);

    match kind {
        "swarm" => {
            if let Some(arch) = first_id(&graph, "architect") {
                add_edge(
                    &mut graph,
                    format!("e-{}-{}", arch, id),
                    arch,
                    id.clone(),
                    "emerald",
                );
            }
            if let Some(rev) = first_id(&graph, "reviewer") {
                add_edge(
                    &mut graph,
                    format!("e-{}-rev", id),
                    id.clone(),
                    rev,
                    "amber",
                );
            }
        }
        "architect" => {
            if let Some(orch) = first_id(&graph, "orchestrator") {
                add_edge(
                    &mut graph,
                    format!("e-{}-{}", orch, id),
                    orch,
                    id.clone(),
                    "violet",
                );
            }
            for swarm in ids_of_kind(&graph, "swarm") {
                add_edge(
                    &mut graph,
                    format!("e-{}-{}", id, swarm),
                    id.clone(),
                    swarm,
                    "cyan",
                );
            }
        }
        "reviewer" => {
            for swarm in ids_of_kind(&graph, "swarm") {
                add_edge(
                    &mut graph,
                    format!("e-{}-{}", swarm, id),
                    swarm,
                    id.clone(),
                    "amber",
                );
            }
        }
        "orchestrator" => {
            if let Some(arch) = first_id(&graph, "architect") {
                add_edge(
                    &mut graph,
                    format!("e-{}-{}", id, arch),
                    id.clone(),
                    arch,
                    "violet",
                );
            }
        }
        _ => {}
    }

    assign_roster(&engine.db, &model, role, false);
    let summary = format!(
        "Added {} ({}) to {} as {}.",
        model.slug, model.label, crew.name, id
    );
    Ok(save_graph(engine, &crew.name, &graph, summary))
}

async fn set_role_model(
    engine: &Arc<Engine>,
    crew_req: Option<String>,
    role: &str,
    node_hint: Option<String>,
    model_phrase: &str,
) -> Result<ControlOutcome, String> {
    let crew = resolve_crew(&engine.db, crew_req.as_deref())?;
    let mut graph = load_graph(&crew);
    let model = resolve_model(&engine.db, model_phrase);
    let kind = role_to_kind(role);

    let node_id = {
        let nodes = graph
            .get("nodes")
            .and_then(|n| n.as_array())
            .ok_or_else(|| "crew graph has no nodes".to_string())?;
        let found = if let Some(hint) = node_hint.as_deref() {
            let hint = hint.to_lowercase();
            nodes
                .iter()
                .find(|n| {
                    let id = n.get("id").and_then(|i| i.as_str()).unwrap_or("").to_lowercase();
                    id == hint || id.contains(&hint)
                })
                .or_else(|| {
                    nodes.iter().find(|n| {
                        n.pointer("/data/kind").and_then(|k| k.as_str()) == Some(kind)
                    })
                })
        } else {
            nodes.iter().find(|n| {
                n.pointer("/data/kind").and_then(|k| k.as_str()) == Some(kind)
            })
        }
        .ok_or_else(|| format!("no {} node found in {}", role, crew.name))?;
        found
            .get("id")
            .and_then(|i| i.as_str())
            .unwrap_or("")
            .to_string()
    };

    if let Some(nodes) = graph.get_mut("nodes").and_then(|n| n.as_array_mut()) {
        if let Some(n) = nodes
            .iter_mut()
            .find(|n| n.get("id").and_then(|i| i.as_str()) == Some(node_id.as_str()))
        {
            n["data"]["model"] = json!(model.slug);
            n["data"]["provider"] = json!(model.label);
            let already = n
                .pointer("/data/models")
                .and_then(|m| m.as_array())
                .map(|arr| arr.iter().any(|v| v.as_str() == Some(model.slug.as_str())))
                .unwrap_or(false);
            if !already {
                if let Some(models) = n.pointer_mut("/data/models").and_then(|m| m.as_array_mut()) {
                    models.push(json!(model.slug));
                } else {
                    n["data"]["models"] = json!([model.slug.clone()]);
                }
            }
            n["data"]["status"] = json!("Idle");
            n["data"]["statusState"] = json!("idle");
        }
    }

    assign_roster(&engine.db, &model, role, true);
    let summary = format!(
        "Set {} model to {} ({}) in {}.",
        role.to_uppercase(),
        model.slug,
        model.label,
        crew.name
    );
    Ok(save_graph(engine, &crew.name, &graph, summary))
}

async fn remove_node(
    engine: &Arc<Engine>,
    crew_req: Option<String>,
    node_query: &str,
) -> Result<ControlOutcome, String> {
    let crew = resolve_crew(&engine.db, crew_req.as_deref())?;
    let mut graph = load_graph(&crew);
    let query = node_query.trim().to_lowercase();
    let target = if query == "last-swarm" {
        ids_of_kind(&graph, "swarm").pop()
    } else {
        let nodes = graph
            .get("nodes")
            .and_then(|n| n.as_array())
            .ok_or_else(|| "crew graph has no nodes".to_string())?;
        nodes
            .iter()
            .find(|n| {
                let id = n.get("id").and_then(|i| i.as_str()).unwrap_or("").to_lowercase();
                let kind = n
                    .pointer("/data/kind")
                    .and_then(|k| k.as_str())
                    .unwrap_or("")
                    .to_lowercase();
                id == query || id.contains(&query) || kind == query
            })
            .and_then(|n| n.get("id").and_then(|i| i.as_str()).map(String::from))
    }
    .ok_or_else(|| format!("node '{}' not found in {}", node_query, crew.name))?;

    if let Some(nodes) = graph.get_mut("nodes").and_then(|n| n.as_array_mut()) {
        let before = nodes.len();
        nodes.retain(|n| n.get("id").and_then(|i| i.as_str()) != Some(target.as_str()));
        if nodes.len() == before {
            return Err(format!("node '{}' not found in {}", node_query, crew.name));
        }
    }
    if let Some(edges) = graph.get_mut("edges").and_then(|e| e.as_array_mut()) {
        edges.retain(|e| {
            e.get("source").and_then(|s| s.as_str()) != Some(target.as_str())
                && e.get("target").and_then(|t| t.as_str()) != Some(target.as_str())
        });
    }

    let summary = format!("Removed {} from {}.", target, crew.name);
    Ok(save_graph(engine, &crew.name, &graph, summary))
}

async fn scale_swarm(
    engine: &Arc<Engine>,
    crew_req: Option<String>,
    count: usize,
    model_phrase: Option<String>,
) -> Result<ControlOutcome, String> {
    let crew = resolve_crew(&engine.db, crew_req.as_deref())?;
    let mut graph = load_graph(&crew);
    let target = count.max(1);
    let swarm_model = match model_phrase {
        Some(p) if !p.trim().is_empty() => resolve_model(&engine.db, &p),
        _ => model_from_graph(&graph).unwrap_or_else(|| resolve_model(&engine.db, "local")),
    };

    let mut current = ids_of_kind(&graph, "swarm").len();
    let mut added = 0usize;
    while current < target {
        let id = next_node_id(&graph, "swarm");
        let index = current + 1;
        let position = position_for(&graph, "swarm");
        let node = make_node(&id, "swarm", &swarm_model, position, index);
        push_node(&mut graph, node);
        if let Some(arch) = first_id(&graph, "architect") {
            add_edge(
                &mut graph,
                format!("e-{}-{}", arch, id),
                arch,
                id.clone(),
                "emerald",
            );
        }
        if let Some(rev) = first_id(&graph, "reviewer") {
            add_edge(
                &mut graph,
                format!("e-{}-rev", id),
                id.clone(),
                rev,
                "amber",
            );
        }
        current += 1;
        added += 1;
    }

    let mut removed = 0usize;
    while current > target {
        let Some(id) = ids_of_kind(&graph, "swarm").pop() else {
            break;
        };
        if let Some(nodes) = graph.get_mut("nodes").and_then(|n| n.as_array_mut()) {
            nodes.retain(|n| n.get("id").and_then(|i| i.as_str()) != Some(id.as_str()));
        }
        if let Some(edges) = graph.get_mut("edges").and_then(|e| e.as_array_mut()) {
            edges.retain(|e| {
                e.get("source").and_then(|s| s.as_str()) != Some(id.as_str())
                    && e.get("target").and_then(|t| t.as_str()) != Some(id.as_str())
            });
        }
        current -= 1;
        removed += 1;
    }

    assign_roster(&engine.db, &swarm_model, "swarm", false);
    let summary = format!(
        "Scaled {} swarm to {} workers (added {}, removed {}).",
        crew.name,
        ids_of_kind(&graph, "swarm").len(),
        added,
        removed
    );
    Ok(save_graph(engine, &crew.name, &graph, summary))
}

async fn toggle_breakpoint(
    engine: &Arc<Engine>,
    crew_req: Option<String>,
    target: Option<String>,
    enable: bool,
) -> Result<ControlOutcome, String> {
    let crew = resolve_crew(&engine.db, crew_req.as_deref())?;
    let mut graph = load_graph(&crew);
    let target = target.unwrap_or_default().to_lowercase();
    let mut changed = 0usize;

    let edges_snapshot = graph
        .get("edges")
        .and_then(|e| e.as_array())
        .cloned()
        .unwrap_or_default();
    for edge in edges_snapshot {
        let Some(edge_id) = edge.get("id").and_then(|i| i.as_str()) else {
            continue;
        };
        let source = edge.get("source").and_then(|s| s.as_str()).unwrap_or("");
        let dst = edge.get("target").and_then(|t| t.as_str()).unwrap_or("");
        let dst_kind = node_kind(&graph, dst).unwrap_or_default();
        let src_kind = node_kind(&graph, source).unwrap_or_default();

        let matches = if target.is_empty() {
            true
        } else if target == "swarm" || target == "worker" {
            dst_kind == "swarm"
        } else {
            dst.to_lowercase().contains(&target)
                || source.to_lowercase().contains(&target)
                || dst_kind == target
                || src_kind == target
        };
        if !matches {
            continue;
        }

        if let Some(edges) = graph.get_mut("edges").and_then(|e| e.as_array_mut()) {
            if let Some(e) = edges
                .iter_mut()
                .find(|e| e.get("id").and_then(|i| i.as_str()) == Some(edge_id))
            {
                if enable {
                    if e.get("meta").map(|m| m.is_object()).unwrap_or(false) {
                        e["meta"]["breakpoint"] = json!(true);
                    } else {
                        e["meta"] = json!({ "breakpoint": true });
                    }
                } else if let Some(meta) = e.get_mut("meta").and_then(|m| m.as_object_mut()) {
                    meta.remove("breakpoint");
                }
                changed += 1;
            }
        }
    }

    let summary = if enable {
        if target.is_empty() {
            format!("Enabled breakpoints on {} edge(s) in {}.", changed, crew.name)
        } else {
            format!(
                "Paused before {} ({} edge(s) gated) in {}.",
                target, changed, crew.name
            )
        }
    } else {
        format!("Disabled breakpoints ({} edge(s)) in {}.", changed, crew.name)
    };
    Ok(save_graph(engine, &crew.name, &graph, summary))
}

async fn switch_crew(engine: &Arc<Engine>, name: &str) -> Result<ControlOutcome, String> {
    let crews = engine.db.list_crews();
    let crew = fuzzy_crew(&crews, name)
        .ok_or_else(|| format!("crew '{}' not found (try `katana crew list`)", name))?;
    engine.db.set_setting("active_crew", &crew.name);
    let graph = load_graph(&crew);
    let sid = engine.current_session.lock().await.clone();
    let summary = format!("Switched active crew to {}.", crew.name);
    engine.bus.emit(OrchEvent::SessionStateChanged {
        session_id: sid,
        crew: crew.name.clone(),
        summary: Some(summary.clone()),
    });
    engine.bus.emit(OrchEvent::CrewGraphUpdated {
        crew: crew.name.clone(),
        graph: graph.clone(),
        summary: Some(summary.clone()),
    });
    Ok(outcome(
        "switch_crew",
        summary,
        Some(crew.name),
        Some(graph),
    ))
}

async fn cycle_crew(engine: &Arc<Engine>) -> Result<ControlOutcome, String> {
    let crews = engine.db.list_crews();
    if crews.is_empty() {
        return Err("no crews exist in katana.db".into());
    }
    let current = active_crew(&engine.db);
    let idx = crews
        .iter()
        .position(|c| c.name.eq_ignore_ascii_case(&current))
        .unwrap_or(0);
    let next = &crews[(idx + 1) % crews.len()];
    engine.db.set_setting("active_crew", &next.name);
    let graph = load_graph(next);
    let sid = engine.current_session.lock().await.clone();
    let summary = format!("Cycled active crew to {}.", next.name);
    engine.bus.emit(OrchEvent::SessionStateChanged {
        session_id: sid,
        crew: next.name.clone(),
        summary: Some(summary.clone()),
    });
    engine.bus.emit(OrchEvent::CrewGraphUpdated {
        crew: next.name.clone(),
        graph: graph.clone(),
        summary: Some(summary.clone()),
    });
    Ok(outcome(
        "cycle_crew",
        summary,
        Some(next.name.clone()),
        Some(graph),
    ))
}

async fn stats(engine: &Arc<Engine>) -> Result<ControlOutcome, String> {
    let sid = engine.current_session.lock().await.clone();
    let (prompt, completion, saved, cost) = engine.db.usage_totals(&sid);
    let (local, total) = engine.db.token_split(&sid);
    let local_split = if total > 0 {
        ((local as f64 / total as f64) * 100.0).round() as u32
    } else {
        0
    };
    let message = format!(
        "Katana stats — session {}: {} prompt + {} completion tokens · local {}% / cloud {}% · tokens saved {} · cost ${:.4} · MCP calls {} · crews {} · active crew {}.",
        sid,
        prompt,
        completion,
        local_split,
        100u32.saturating_sub(local_split),
        saved,
        cost,
        engine.db.mcp_call_count(),
        engine.db.list_crews().len(),
        active_crew(&engine.db)
    );
    Ok(outcome("stats", message, None, None))
}
