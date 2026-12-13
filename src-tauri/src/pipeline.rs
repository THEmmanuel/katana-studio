use crate::context_engine;
use crate::db::{ProviderRow, UsageRow};
use crate::events::{EventBus, OrchEvent};
use crate::git_tracker;
use crate::harness;
use crate::providers::Providers;
use crate::tools;
use crate::Engine;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::oneshot;
use tokio::task::JoinSet;

// ---- Graph model ----

#[derive(Clone)]
pub struct GraphNode {
    pub id: String,
    pub kind: String,
    pub data: Value,
}

#[derive(Clone)]
pub struct GraphEdge {
    pub id: String,
    pub source: String,
    pub target: String,
    pub breakpoint: bool,
}

pub struct PipelineGraph {
    pub nodes: Vec<GraphNode>,
    pub edges: Vec<GraphEdge>,
}

impl PipelineGraph {
    pub fn from_value(v: &Value) -> Self {
        let nodes = v
            .get("nodes")
            .and_then(|n| n.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|n| {
                        let id = n.get("id")?.as_str()?.to_string();
                        let data = n.get("data").cloned().unwrap_or(Value::Null);
                        let kind = data
                            .get("kind")
                            .and_then(|k| k.as_str())
                            .unwrap_or("tool")
                            .to_string();
                        Some(GraphNode { id, kind, data })
                    })
                    .collect()
            })
            .unwrap_or_default();
        let edges = v
            .get("edges")
            .and_then(|e| e.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|e| {
                        let id = e.get("id")?.as_str()?.to_string();
                        let source = e.get("source")?.as_str()?.to_string();
                        let target = e.get("target")?.as_str()?.to_string();
                        let breakpoint = e
                            .pointer("/meta/breakpoint")
                            .and_then(|b| b.as_bool())
                            .unwrap_or(false)
                            || e.get("breakpoint").and_then(|b| b.as_bool()).unwrap_or(false);
                        Some(GraphEdge { id, source, target, breakpoint })
                    })
                    .collect()
            })
            .unwrap_or_default();
        Self { nodes, edges }
    }

    pub fn find_by_kind(&self, kind: &str) -> Vec<&GraphNode> {
        self.nodes.iter().filter(|n| n.kind == kind).collect()
    }
    pub fn node(&self, id: &str) -> Option<&GraphNode> {
        self.nodes.iter().find(|n| n.id == id)
    }
    pub fn edges_from(&self, id: &str) -> Vec<&GraphEdge> {
        self.edges.iter().filter(|e| e.source == id).collect()
    }
}

fn role_for_kind(kind: &str) -> &'static str {
    match kind {
        "architect" => "architect",
        "swarm" => "swarm",
        "reviewer" => "reviewer",
        "image" => "image",
        "orchestrator" => "orchestrator",
        _ => "swarm",
    }
}

// ---- Run summary (Step 13) ----
//
// Every orchestrated run ends with a deterministic, plain-language `# Run
// Summary` block appended to the user-facing answer (rule 9 in
// docs/KATANA_SPEC.md §4): what happened, which agents ran and what each did,
// plus a one-line gist of what each agent was thinking. Telemetry is never
// removed — it is summarized.

/// One hop recorded during a pipeline run; feeds `build_run_summary`.
struct AgentHop {
    /// Node id / logical agent name, e.g. "orchestrator", "swarm-1".
    agent: String,
    /// Short role label for display, e.g. "rule engine", "dev-swarm worker".
    role: String,
    provider: String,
    model: String,
    /// Plain-language clause: what this agent did ("drafted the blueprint…").
    did: String,
    /// Gist of the agent's own reasoning/output — its "thinking" in one line.
    thought: String,
}

/// Trim a candidate gist to a single short line (whitespace-collapsed).
fn truncate_gist(s: &str) -> String {
    const MAX: usize = 220;
    let cleaned = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if cleaned.chars().count() <= MAX {
        return cleaned;
    }
    let mut out: String = cleaned.chars().take(MAX).collect();
    out.push('…');
    out
}

/// One-line gist of an agent output: prefers an explicit `Concluded:` line
/// (agents are prompted to end with one), otherwise the first prose line
/// (skipping code fences, headers, bullets, tables, quotes).
fn output_gist(text: &str) -> String {
    for line in text.lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("Concluded:") {
            let g = truncate_gist(rest);
            if !g.is_empty() {
                return g;
            }
        }
    }
    for line in text.lines() {
        let t = line.trim();
        if t.is_empty()
            || t.starts_with("```")
            || t.starts_with('#')
            || t.starts_with('-')
            || t.starts_with('*')
            || t.starts_with('|')
            || t.starts_with('>')
        {
            continue;
        }
        let g = truncate_gist(t);
        if !g.is_empty() {
            return g;
        }
    }
    String::new()
}

/// Build the deterministic plain-language RUN SUMMARY appended to every
/// orchestrated final answer.
fn build_run_summary(
    task: &str,
    rounds: u32,
    hops: &[AgentHop],
    written_paths: &[String],
    proposed_paths: &[String],
    conflicts: usize,
    code_run: bool,
    verify: &[VerifyResult],
) -> String {
    let task_line = truncate_gist(task);
    let mut out = String::new();
    out.push_str("# Run Summary\n\n");
    out.push_str("## What happened, in plain language\n\n");
    out.push_str(&format!(
        "The run handled \"{task_line}\" across {rounds} swarm/review round(s). "
    ));
    for h in hops {
        if h.did.is_empty() {
            continue;
        }
        out.push_str(&format!("{} {}. ", h.agent, h.did));
    }
    if !written_paths.is_empty() || !proposed_paths.is_empty() || conflicts > 0 {
        let mut files = Vec::new();
        if !written_paths.is_empty() {
            files.push(format!("{} file(s) written to the workspace", written_paths.len()));
        }
        if !proposed_paths.is_empty() {
            files.push(format!(
                "{} file(s) proposed for approval",
                proposed_paths.len()
            ));
        }
        if conflicts > 0 {
            files.push(format!("{conflicts} merge conflict(s) held for review"));
        }
        out.push_str(&format!("Files: {}.", files.join(", ")));
    }
    out.push_str("\n\n## Agents & what they did\n\n");
    for h in hops {
        let attr = match (h.provider.is_empty(), h.model.is_empty()) {
            (false, false) => format!("{} · {}", h.provider, h.model),
            (false, true) => h.provider.clone(),
            _ => h.role.clone(),
        };
        out.push_str(&format!("- **{}** ({}) — {}\n", h.agent, attr, h.did));
    }
    let thoughts: Vec<&AgentHop> = hops
        .iter()
        .filter(|h| !h.thought.is_empty())
        .collect();
    if !thoughts.is_empty() {
        out.push_str("\n## What each agent was thinking\n\n");
        for h in thoughts {
            out.push_str(&format!("- **{}**: {}\n", h.agent, h.thought));
        }
    }
    // Step 13: actionable outcome — what the user can do next, whatever the
    // run's real result was. "Completed" never hides a no-op any more.
    out.push_str("\n## Outcome & next steps\n\n");
    let list = |paths: &[String]| -> String {
        let shown: Vec<&str> = paths.iter().take(8).map(|s| s.as_str()).collect();
        let mut s = shown.join(", ");
        if paths.len() > 8 {
            s.push_str(&format!(" (+{} more)", paths.len() - 8));
        }
        s
    };
    if !written_paths.is_empty() {
        out.push_str(&format!(
            "- **{} file(s) written to disk** — {}. They are saved now; nothing else to do.\n",
            written_paths.len(),
            list(written_paths)
        ));
    }
    if !proposed_paths.is_empty() {
        out.push_str(&format!(
            "- **{} file(s) staged for approval** (auto-approve is off) — {}. Approve them in Studio (Project Board / Context & Files) or `POST /api/board/apply-files`, or `katana do \"turn on auto approve writes\"` so the next run writes directly.\n",
            proposed_paths.len(),
            list(proposed_paths)
        ));
    }
    if conflicts > 0 {
        out.push_str(&format!(
            "- **{conflicts} merge conflict(s)** held for review — resolve them manually or let the Reviewer re-run.\n"
        ));
    }
    if !verify.is_empty() {
        let failed: Vec<&VerifyResult> = verify.iter().filter(|v| !v.ok).collect();
        if failed.is_empty() {
            out.push_str(&format!(
                "- **Verification passed** — {}. Completion is proven by real tools, not the model's word.\n",
                verify
                    .iter()
                    .map(|v| format!("`{}`", v.command))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        } else {
            out.push_str(&format!(
                "- **Verification FAILED** — {} did not pass after {rounds} round(s). The run is NOT done: fix the failures or adjust `verify_commands` and re-run.{}",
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
                    .join(", "),
                failed
                    .iter()
                    .map(|v| format!(
                        "\n  ```\n  {}\n  ```",
                        v.output_tail
                            .lines()
                            .take(8)
                            .collect::<Vec<_>>()
                            .join("\n  ")
                    ))
                    .collect::<Vec<_>>()
                    .join("")
            ));
        }
    } else if code_run {
        out.push_str("- No verify command configured — set one (`katana do \"set verify command to npm test\"`) so every run proves completion by running real tests/linters.\n");
    }
    if written_paths.is_empty() && proposed_paths.is_empty() && conflicts == 0 {
        if code_run {
            out.push_str("- **No files were changed by this run.** The workers' replies contained no parseable file blocks, so ProjectFolder had nothing to write. To fix: have the swarm emit fenced blocks tagged with their path (```rust:src/main.rs), a `// filepath: ...` line, or a \"**New file:** `path`\" announcement above the fence — and/or assign a stronger coder model to the swarm role. The per-agent lines above show which worker produced no file blocks.\n");
        } else {
            out.push_str("- No workspace files were changed by this run.\n");
        }
    }
    out
}

fn normalize_provider(display: &str) -> String {
    let lower = display.to_lowercase();
    if lower.contains("strata") {
        "strata".into()
    } else if lower.contains("openrouter") {
        "openrouter".into()
    } else if lower.contains("venice") {
        "venice".into()
    } else if lower.contains("exa") {
        "exa".into()
    } else {
        lower.chars().filter(|c| c.is_alphanumeric()).collect()
    }
}

/// Resolve a node's (provider, model) from its data. If the declared cloud provider has
/// no key (disabled), fall back to the enabled local Strata model for that role and emit
/// a FailoverTriggered notice instead of failing with an empty blueprint.
fn resolve_node_model(engine: &Engine, node: &GraphNode) -> Option<(ProviderRow, String)> {
    let role = role_for_kind(&node.kind);
    let model = node
        .data
        .get("model")
        .and_then(|m| m.as_str())
        .unwrap_or("")
        .to_string();
    let prov_name = normalize_provider(
        node.data
            .get("provider")
            .and_then(|p| p.as_str())
            .unwrap_or(""),
    );
    let declared_cloud = matches!(prov_name.as_str(), "openrouter" | "venice");
    let node_title = node
        .data
        .get("title")
        .and_then(|t| t.as_str())
        .unwrap_or("node")
        .to_string();

    if !model.is_empty() && !prov_name.is_empty() {
        if let Some(p) = engine.db.provider_by_name(&prov_name) {
            if p.enabled {
                return Some((p, model));
            }
        }
    }
    let providers = engine.db.list_providers();
    let resolved = engine.db.roster_for_role(role).iter().find_map(|r| {
        providers
            .iter()
            .find(|p| p.id == r.provider_id && p.enabled)
            .map(|p| (p.clone(), r.model_slug.clone()))
    });
    if let Some((p, m)) = resolved {
        if declared_cloud && p.name != prov_name {
            engine.bus.emit(OrchEvent::FailoverTriggered {
                from: prov_name.clone(),
                to: p.name.clone(),
                reason: format!(
                    "{}: '{}' has no API key configured — using local {}",
                    node_title, prov_name, p.name
                ),
            });
        }
        return Some((p, m));
    }
    None
}

/// Classify a node-call error for cheap failover:
/// - `"retry"`: transient throttle/stall (429/529, timeout, connection drop) — worth one
///   backoff retry on the same provider.
/// - `"fallback"`: provider can't serve this request (402 credits, 404 delisted model) —
///   skip the retry and jump straight to the free local model.
/// - `None`: hard error (400 etc.) — fail the ticket as before.
fn failover_class(err: &str) -> Option<&'static str> {
    let e = err.to_lowercase();
    if e.contains("429")
        || e.contains("529")
        || e.contains("too many requests")
        || e.contains("timed out")
        || e.contains("timeout")
        || e.contains("stall")
        || e.contains("error sending request")
        || e.contains("connection")
    {
        return Some("retry");
    }
    if e.contains("402")
        || e.contains("404")
        || e.contains("more credits")
        || e.contains("no longer available")
    {
        return Some("fallback");
    }
    None
}

/// The enabled local Strata model for a role — the cheapest possible failover target (~$0).
fn local_fallback(engine: &Engine, role: &str) -> Option<(ProviderRow, String)> {
    let providers = engine.db.list_providers();
    engine.db.roster_for_role(role).iter().find_map(|r| {
        providers
            .iter()
            .find(|p| p.id == r.provider_id && p.enabled && p.name == "strata")
            .map(|p| (p.clone(), r.model_slug.clone()))
    })
}

/// One node attempt (streaming workers / non-streaming architect+reviewer).
async fn node_attempt(
    engine: &Engine,
    p: &ProviderRow,
    m: &str,
    messages: &Value,
    role: &str,
    session_id: &str,
    node_id: &str,
    bus: &EventBus,
    streaming: bool,
    task: Option<String>,
) -> Result<String, String> {
    if streaming {
        stream_node(
            engine,
            p,
            m,
            messages.clone(),
            node_id,
            bus,
            session_id,
            task,
            crate::optimize::role_max_tokens(role),
        )
        .await
        .map(|t| t.text)
    } else {
        call_node(engine, p, m, messages.clone(), role, session_id, bus, task).await
    }
}

/// Run a node call with cheap-failover semantics: transient 429/stall errors get one
/// backoff retry (ORCH_FAILOVER_BACKOFF_SECS, default 3s); if the provider still fails —
/// or can't serve at all (402/404) — fall back to the enabled local Strata model and emit
/// `failoverTriggered`, so a throttled free model never fails the ticket and cost stays
/// near zero instead of escalating to a pricier provider.
async fn call_node_resilient(
    engine: &Engine,
    provider: &ProviderRow,
    model: &str,
    messages: Value,
    role: &str,
    session_id: &str,
    node_id: &str,
    bus: &EventBus,
    streaming: bool,
    task: Option<String>,
) -> Result<String, String> {
    let err = match node_attempt(
        engine, provider, model, &messages, role, session_id, node_id, bus, streaming, task.clone(),
    )
    .await
    {
        Ok(t) => return Ok(t),
        Err(e) => e,
    };
    let class = failover_class(&err);
    if class.is_none() {
        return Err(err); // hard error: fail the ticket as before
    }
    if class == Some("retry") {
        let backoff = std::env::var("ORCH_FAILOVER_BACKOFF_SECS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(3u64);
        if backoff > 0 {
            tokio::time::sleep(std::time::Duration::from_secs(backoff)).await;
        }
        if let Ok(t) = node_attempt(
            engine, provider, model, &messages, role, session_id, node_id, bus, streaming, task.clone(),
        )
        .await
        {
            return Ok(t);
        }
    }
    // Cheap local fallback keeps the ticket alive at ~$0.
    match local_fallback(engine, role) {
        Some((lp, lm)) => {
            bus.emit(OrchEvent::FailoverTriggered {
                from: provider.name.clone(),
                to: lp.name.clone(),
                reason: format!("node {} falling back to local {}: {}", node_id, lm, err),
            });
            node_attempt(engine, &lp, &lm, &messages, role, session_id, node_id, bus, streaming, task).await
        }
        None => Err(err),
    }
}

/// True when `s` looks like a repo-relative file path. `safe_path` still
/// guards the actual write, so this is a heuristic gate, not a security one.
fn looks_like_rel_path(s: &str) -> bool {
    if s.is_empty() || s.chars().count() > 200 {
        return false;
    }
    if s.contains(' ') || s.contains("http://") || s.contains("https://") {
        return false;
    }
    if s.starts_with('/') || s.starts_with('\\') || s.chars().nth(1) == Some(':') {
        return false; // absolute / drive-qualified
    }
    if s.split(['/', '\\']).any(|c| c == "..") {
        return false; // traversal
    }
    let last = s.rsplit(['/', '\\']).next().unwrap_or("");
    if !last.contains('.') || last.ends_with('.') {
        return false; // need a file extension
    }
    // Require a directory component or a well-known extension so prose
    // tokens like `v1.2` never become phantom file writes.
    if s.contains('/') || s.contains('\\') {
        return true;
    }
    matches!(
        last.rsplit('.').next().unwrap_or("").to_lowercase().as_str(),
        "rs" | "py" | "ts" | "tsx" | "js" | "jsx" | "json" | "md" | "toml" | "yaml" | "yml"
            | "css" | "html" | "go" | "c" | "cpp" | "h" | "hpp" | "java" | "sh" | "ps1" | "sql"
            | "txt" | "xml" | "vue" | "svelte"
    )
}

/// Extract a backticked repo-relative path from a prose line, e.g.
/// `**New file:** `tests/test_edit_capability.py`` -> Some("tests/test_edit_capability.py").
fn path_in_backticks(line: &str) -> Option<String> {
    line.split('`')
        .enumerate()
        .filter(|(i, _)| i % 2 == 1) // odd segments sit inside backticks
        .map(|(_, seg)| seg.trim())
        .find(|seg| looks_like_rel_path(seg))
        .map(|s| s.to_string())
}

/// Parse fenced code blocks that carry a file path.
/// Supported forms (Step 13: the parser no longer silently drops fences):
/// 1. A lang:path fence info string — a triple-backtick fence opened with
///    `rust:src/main.rs`.
/// 2. A preceding `// filepath: src/main.rs` (or `# filepath:` / `filepath:`) line.
/// 3. The fence info itself being a path — opened with `tests/x.py`.
/// 4. A path named in the prose up to 5 non-empty lines above the fence
///    ("**New file:** `tests/x.py`") — but only when that line actually talks
///    about a file/path, so schema bullets and code comments never qualify.
fn parse_code_files(text: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let lines: Vec<&str> = text.lines().collect();
    let mut pending_path: Option<String> = None;
    let mut i = 0;
    while i < lines.len() {
        let trimmed = lines[i].trim();
        let mut matched_fp = false;
        for prefix in ["// filepath:", "# filepath:", "filepath:"] {
            if let Some(fp) = trimmed.strip_prefix(prefix) {
                let p = fp.trim().to_string();
                if !p.is_empty() {
                    pending_path = Some(p);
                }
                matched_fp = true;
                break;
            }
        }
        if matched_fp {
            i += 1;
            continue;
        }
        if trimmed.starts_with("```") && trimmed.len() > 3 {
            let info = trimmed[3..].trim();
            let mut path = pending_path.take();
            if let Some((_, p)) = info.split_once(':') {
                let pp = p.trim();
                if !pp.is_empty() {
                    path = Some(pp.to_string());
                }
            } else if looks_like_rel_path(info) {
                // ```tests/x.py form — the info string itself is the path.
                path = Some(info.to_string());
            }
            if path.is_none() {
                // Step 13: scan up to 5 preceding non-empty lines for a
                // backticked path in a file/path announcement.
                let mut j = i;
                let mut scanned = 0;
                while j > 0 && scanned < 5 {
                    j -= 1;
                    let prev = lines[j].trim();
                    if prev.is_empty() {
                        continue;
                    }
                    scanned += 1;
                    let lower = prev.to_lowercase();
                    if lower.contains("file") || lower.contains("path") {
                        if let Some(p) = path_in_backticks(prev) {
                            path = Some(p);
                            break;
                        }
                    }
                }
            }
            let mut content = String::new();
            i += 1;
            while i < lines.len() && !lines[i].trim().starts_with("```") {
                content.push_str(lines[i]);
                content.push('\n');
                i += 1;
            }
            i += 1; // skip closing fence
            if let Some(p) = path {
                if !content.trim().is_empty() {
                    out.push((p, content));
                }
            }
            continue;
        }
        i += 1;
    }
    out
}

/// Join a relative path onto the workspace, rejecting traversal / absolute escapes.
fn safe_path(workspace: &Path, rel: &str) -> Option<PathBuf> {
    let rel = rel.trim().replace('\\', "/");
    if rel.is_empty() {
        return None;
    }
    if rel.starts_with('/') || rel.chars().nth(1) == Some(':') {
        return None; // absolute
    }
    if rel.split('/').any(|c| c == "..") {
        return None; // traversal
    }
    Some(workspace.join(rel))
}

const EDIT_CTX_FILE_CAP: usize = 24_000;
const EDIT_CTX_TOTAL_CAP: usize = 60_000;
const EDIT_CTX_MAX_LINES: usize = 800;

/// Read-before-edit: the exact current content of every existing file the
/// ticket names, line-numbered and hashed. This is the text the worker must
/// anchor its SEARCH blocks against — the "read" half of Cline's edit loop.
fn edit_context(ws: &Path, ticket: &Value) -> (String, Vec<String>) {
    let mut out = String::new();
    let mut included = Vec::new();
    let mut budget = EDIT_CTX_TOTAL_CAP;
    for path in ticket_files(ticket) {
        let Some(full) = safe_path(ws, &path) else {
            continue;
        };
        if !full.is_file() {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&full) else {
            continue;
        };
        if text.trim().is_empty() {
            continue;
        }
        let total_lines = text.lines().count();
        let sha = git_tracker::sha256_hex(&full);
        let short: String = sha.chars().take(8).collect();
        let shown: Vec<&str> = text.lines().take(EDIT_CTX_MAX_LINES).collect();
        let mut body = String::new();
        for (i, line) in shown.iter().enumerate() {
            body.push_str(&format!("{:>4}| {}\n", i + 1, line));
        }
        if total_lines > shown.len() {
            body.push_str("  ... [truncated — anchor only on the lines shown]\n");
        }
        if body.len() > EDIT_CTX_FILE_CAP {
            body = body.chars().take(EDIT_CTX_FILE_CAP).collect();
            body.push_str("\n  ... [truncated — anchor only on the lines shown]\n");
        }
        if body.len() > budget {
            break;
        }
        budget -= body.len();
        out.push_str(&format!(
            "--- {} (sha256:{}, {} lines) ---\n{}",
            path, short, total_lines, body
        ));
        included.push(path);
    }
    (out, included)
}

/// Persist the exact patch a worker produced so every edit is inspectable
/// (`.katana/patches/r<N>-<file>.diff`) — the on-disk equivalent of Cline's
/// diff view, and the evidence used when a patch had to be corrected.
fn save_patch_artifact(ws: &Path, round: usize, path: &str, patch: &str) {
    let slug: String = path
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '.' || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let dir = context_engine::katana_dir(ws).join("patches");
    let _ = std::fs::create_dir_all(&dir);
    let _ = std::fs::write(dir.join(format!("r{round}-{slug}.diff")), patch.as_bytes());
}

fn extract_tickets(text: &str) -> Vec<Value> {
    if let Some(start) = text.find("```json") {
        let body_start = start + 7;
        if let Some(rel) = text[body_start..].find("```") {
            let block = text[body_start..body_start + rel].trim();
            if let Ok(v) = serde_json::from_str::<Value>(block) {
                if let Some(arr) = v.as_array() {
                    return arr.clone();
                }
                if let Some(t) = v.get("tickets").and_then(|t| t.as_array()) {
                    return t.clone();
                }
            }
        }
    }
    if let Some(start) = text.find('[') {
        if let Some(end) = text.rfind(']') {
            if let Ok(v) = serde_json::from_str::<Value>(&text[start..=end]) {
                if let Some(arr) = v.as_array() {
                    return arr.clone();
                }
            }
        }
    }
    Vec::new()
}

/// One streamed assistant turn: visible text plus any tool calls the model
/// requested, with server-reported usage for attribution.
#[derive(Debug, Clone, Default)]
pub struct StreamedTurn {
    pub text: String,
    pub tool_calls: Vec<NativeToolCall>,
    pub finish_reason: Option<String>,
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
    pub cached_tokens: i64,
}

/// A tool call parsed out of a stream — either from `delta.tool_calls`
/// (native OpenAI shape) or a `<tool_call>
/// served without native tool support).
#[derive(Debug, Clone)]
pub struct NativeToolCall {
    pub id: String,
    pub name: String,
    pub arguments: Value,
}

/// Accumulates `delta.tool_calls` fragments by index until the stream ends.
#[derive(Default)]
struct ToolCallAccum {
    slots: std::collections::BTreeMap<i64, (Option<String>, Option<String>, String)>,
}

impl ToolCallAccum {
    fn push(
        &mut self,
        index: i64,
        call_id: Option<String>,
        name: Option<String>,
        arguments: String,
    ) {
        let slot = self.slots.entry(index).or_default();
        if slot.0.is_none() {
            slot.0 = call_id;
        }
        if slot.1.is_none() {
            slot.1 = name;
        }
        slot.2.push_str(&arguments);
    }

    fn finalize(self, turn: &mut StreamedTurn) {
        for (id, name, args) in self.slots.into_values() {
            let Some(name) = name.filter(|n| !n.is_empty()) else { continue };
            let arguments = if args.trim().is_empty() {
                json!({})
            } else {
                serde_json::from_str(&args).unwrap_or_else(|_| Value::String(args))
            };
            let call_id = id.unwrap_or_else(|| format!("call_{}", turn.tool_calls.len()));
            turn.tool_calls.push(NativeToolCall { id: call_id, name, arguments });
        }
    }
}

/// Classify one reasoning-parser revision into bus events / turn state.
fn route_reasoning(
    rev: crate::reasoning::ReasoningEvent,
    turn: &mut StreamedTurn,
    bus: &EventBus,
    node_id: &str,
    tokens: &mut i64,
    start: &Instant,
) {
    use crate::reasoning::ReasoningEvent;
    match rev {
        ReasoningEvent::Thought(t) => {
            bus.emit(OrchEvent::Thought { node_id: node_id.to_string(), delta: t });
        }
        ReasoningEvent::Content(v) => {
            turn.text.push_str(&v);
            *tokens += 1;
            let elapsed = start.elapsed().as_secs_f64().max(0.001);
            bus.emit(OrchEvent::ContentDelta { node_id: node_id.to_string(), delta: v.clone() });
            bus.emit(OrchEvent::TokenDelta {
                node_id: node_id.to_string(),
                delta: v,
                tok_s: *tokens as f64 / elapsed,
                total_tokens: *tokens,
            });
        }
        ReasoningEvent::ToolCall(raw) => {
            if let Some(parsed) = crate::reasoning::parse_xml_tool_call(&raw) {
                let name = parsed["name"].as_str().unwrap_or("").to_string();
                if !name.is_empty() {
                    turn.tool_calls.push(NativeToolCall {
                        id: format!("xml_{}_{}", node_id, turn.tool_calls.len()),
                        name,
                        arguments: parsed["arguments"].clone(),
                    });
                }
            }
        }
    }
}

/// Route one parsed SSE event into the turn accumulator + live bus events.
/// Shared by every streaming path so `thought` / `contentDelta` / `tokenDelta`
/// behaviour is identical across architect, reviewer, and swarm workers.
fn route_upstream(
    ev: crate::sse::UpstreamEvent,
    turn: &mut StreamedTurn,
    rp: &mut crate::reasoning::ReasoningStreamParser,
    acc: &mut ToolCallAccum,
    bus: &EventBus,
    node_id: &str,
    tokens: &mut i64,
    start: &Instant,
) {
    use crate::sse::UpstreamEvent;
    match ev {
        UpstreamEvent::Reasoning(r) => {
            bus.emit(OrchEvent::Thought { node_id: node_id.to_string(), delta: r });
        }
        UpstreamEvent::Content(c) => {
            for rev in rp.push(&c) {
                route_reasoning(rev, turn, bus, node_id, tokens, start);
            }
        }
        UpstreamEvent::ToolDelta { index, call_id, name, arguments } => {
            acc.push(index, call_id, name, arguments);
        }
        UpstreamEvent::Usage { prompt_tokens, completion_tokens, cached_tokens } => {
            turn.prompt_tokens = prompt_tokens;
            turn.completion_tokens = completion_tokens;
            turn.cached_tokens = cached_tokens;
        }
        UpstreamEvent::Finish(fr) => turn.finish_reason = Some(fr),
        UpstreamEvent::Done => {}
    }
}
/// Core streaming loop shared by every streamed call: POST the chat body,
/// parse SSE with `SseParser`, classify text with `ReasoningStreamParser`,
/// emit live bus events, and return the accumulated turn (visible text +
/// native tool calls). `extra` carries `max_tokens` and/or the `tools`
/// schema array.
async fn stream_turn(
    engine: &Engine,
    provider: &ProviderRow,
    model: &str,
    messages: Value,
    node_id: &str,
    bus: &EventBus,
    session_id: &str,
    task: Option<String>,
    extra: &Value,
) -> Result<StreamedTurn, String> {
    let body = Providers::build_body(model, messages, true, extra);
    let resp = engine.providers.chat_raw(provider, &body).await?;
    let status = resp.status();
    if !status.is_success() {
        return Err(format!("{}: HTTP {}", provider.name, status));
    }
    let mut byte_stream = resp.bytes_stream();
    let mut sse = crate::sse::SseParser::new();
    let mut rp = crate::reasoning::ReasoningStreamParser::new();
    let mut acc = ToolCallAccum::default();
    let mut turn = StreamedTurn::default();
    let start = Instant::now();
    let mut tokens = 0i64;

    use futures::StreamExt;
    let stall = Providers::chunk_stall_for(&provider.name);
    let mut aborted = false;
    loop {
        let chunk = match tokio::time::timeout(stall, byte_stream.next()).await {
            Err(_elapsed) => {
                bus.emit(OrchEvent::FailoverTriggered {
                    from: provider.name.clone(),
                    to: "aborted".into(),
                    reason: format!("node {} mid-stream stall ({}s)", node_id, stall.as_secs()),
                });
                aborted = true;
                break;
            }
            Ok(opt) => opt,
        };
        let bytes = match chunk {
            Some(Ok(b)) => b,
            Some(Err(_)) => {
                aborted = true;
                break;
            }
            None => break,
        };
        let text = String::from_utf8_lossy(&bytes);
        for ev in sse.push(&text) {
            route_upstream(ev, &mut turn, &mut rp, &mut acc, bus, node_id, &mut tokens, &start);
        }
    }
    // Flush a trailing block that lacked its blank-line terminator, then the
    // parser tails (an unclosed <think> flushes as thought; <tool_call>
    // degrades to visible content so malformed blocks are never executed).
    for ev in sse.finish() {
        route_upstream(ev, &mut turn, &mut rp, &mut acc, bus, node_id, &mut tokens, &start);
    }
    for rev in rp.finish() {
        route_reasoning(rev, &mut turn, bus, node_id, &mut tokens, &start);
    }
    acc.finalize(&mut turn);

    let latency = start.elapsed().as_millis() as i64;
    if aborted && turn.text.trim().is_empty() && turn.tool_calls.is_empty() {
        // A stall that produced nothing is a failure the caller can fail over
        // from, not a silently-empty "completed" ticket.
        return Err(format!(
            "{}: mid-stream stall with no output (node {})",
            provider.name, node_id
        ));
    }
    let prompt_tokens = if turn.prompt_tokens > 0 {
        turn.prompt_tokens
    } else {
        crate::optimize::estimate_tokens(&turn.text) / 4
    };
    let completion = if turn.completion_tokens > 0 {
        turn.completion_tokens
    } else {
        tokens
    };
    engine.db.log_usage(&UsageRow {
        id: 0,
        session_id: session_id.to_string(),
        provider: provider.name.clone(),
        model: model.to_string(),
        role: "swarm".into(),
        prompt_tokens,
        completion_tokens: completion,
        cached_tokens: turn.cached_tokens,
        tokens_saved: 0,
        cost_usd: 0.0,
        latency_ms: latency,
        created_at: String::new(),
    });
    bus.emit(OrchEvent::RouteCompleted {
        role: "swarm".into(),
        provider: provider.name.clone(),
        model: model.to_string(),
        tokens: completion,
        latency_ms: latency,
        cost_usd: 0.0,
        task,
    });
    Ok(turn)
}

/// Stream a node call, emitting thought/content/token events as chunks
/// arrive; returns the accumulated turn (visible text + any tool calls).
/// Emits a RouteCompleted hop record (provider/model/tokens/latency + task
/// title) so the monitor and IDE streams attribute every hop to an exact model.
async fn stream_node(
    engine: &Engine,
    provider: &ProviderRow,
    model: &str,
    messages: Value,
    node_id: &str,
    bus: &EventBus,
    session_id: &str,
    task: Option<String>,
    cap: Option<i64>,
) -> Result<StreamedTurn, String> {
    let mut extra = json!({});
    if let Some(c) = cap {
        extra["max_tokens"] = json!(c);
    }
    stream_turn(engine, provider, model, messages, node_id, bus, session_id, task, &extra).await
}
/// Stream a worker turn WITH native tool dispatch: send the harness tool
/// schemas, execute any requested calls through `harness::tools::dispatch`
/// (jailed paths, shared ledger, per-ticket write scope), feed results back,
/// and repeat until the model stops calling tools or the round budget is
/// exhausted. Returns the final turn plus the workspace-relative paths it
/// wrote (already on disk — ProjectFolder must not re-scrape them).
async fn stream_node_with_tools(
    engine: &Engine,
    provider: &ProviderRow,
    model: &str,
    mut messages: Value,
    node_id: &str,
    bus: &EventBus,
    session_id: &str,
    task: Option<String>,
    cap: Option<i64>,
    jail: &harness::path::PathJail,
    ledger: &harness::ledger::WorkspaceLedger,
    allowed: Option<&[String]>,
) -> Result<(StreamedTurn, Vec<String>), String> {
    const MAX_TOOL_ROUNDS: usize = 8;
    let mut written: Vec<String> = Vec::new();
    let mut last = StreamedTurn::default();
    for _round in 0..MAX_TOOL_ROUNDS {
        let mut extra = json!({ "tools": harness::tools::tool_schemas() });
        if let Some(c) = cap {
            extra["max_tokens"] = json!(c);
        }
        let turn = stream_turn(
            engine,
            provider,
            model,
            messages.clone(),
            node_id,
            bus,
            session_id,
            task.clone(),
            &extra,
        )
        .await?;
        if turn.tool_calls.is_empty() {
            return Ok((turn, written));
        }
        // Assistant message carrying the requested calls (OpenAI shape).
        let tcs: Vec<Value> = turn
            .tool_calls
            .iter()
            .map(|tc| {
                json!({
                    "id": tc.id,
                    "type": "function",
                    "function": { "name": tc.name, "arguments": tc.arguments.to_string() },
                })
            })
            .collect();
        if let Some(arr) = messages.as_array_mut() {
            arr.push(json!({ "role": "assistant", "content": Value::Null, "tool_calls": tcs }));
        }
        let ctx = harness::tools::ToolContext { jail, ledger, allowed };
        for tc in &turn.tool_calls {
            bus.emit(OrchEvent::ToolCall {
                node_id: node_id.to_string(),
                call_id: tc.id.clone(),
                name: tc.name.clone(),
                arguments: tc.arguments.clone(),
            });
            let outcome =
                harness::tools::dispatch(&ctx, node_id, &tc.name, tc.arguments.clone()).await;
            let summary: String = outcome.output.lines().take(3).collect::<Vec<_>>().join(" · ");
            bus.emit(OrchEvent::ToolResult {
                node_id: node_id.to_string(),
                call_id: tc.id.clone(),
                name: tc.name.clone(),
                ok: outcome.ok,
                summary: truncate_gist(&summary),
            });
            if let Some(diff) = &outcome.file_diff {
                if !written.contains(&diff.path) {
                    written.push(diff.path.clone());
                }
                bus.emit(OrchEvent::FileDiff {
                    node_id: node_id.to_string(),
                    path: diff.path.clone(),
                    is_new_file: diff.is_new_file,
                    before_content: diff.before_content.clone(),
                    after_content: diff.after_content.clone(),
                    unified_diff: diff.unified_diff.clone(),
                });
            }
            if let Some(arr) = messages.as_array_mut() {
                arr.push(json!({
                    "role": "tool",
                    "tool_call_id": tc.id,
                    "content": outcome.output,
                }));
            }
        }
        last = turn;
    }
    // Round budget exhausted: return the last turn + everything it wrote.
    Ok((last, written))
}
/// Failover wrapper for worker turns WITH native tool dispatch — same
/// retry/local-fallback semantics as `call_node_resilient`, but each attempt
/// runs the tool loop and reports the workspace paths it wrote.
async fn call_worker_resilient(
    engine: &Engine,
    provider: &ProviderRow,
    model: &str,
    messages: Value,
    session_id: &str,
    node_id: &str,
    bus: &EventBus,
    task: Option<String>,
    jail: &harness::path::PathJail,
    ledger: &harness::ledger::WorkspaceLedger,
    allowed: Option<&[String]>,
) -> Result<(StreamedTurn, Vec<String>), String> {
    async fn attempt(
        engine: &Engine,
        provider: &ProviderRow,
        model: &str,
        messages: &Value,
        session_id: &str,
        node_id: &str,
        bus: &EventBus,
        task: Option<String>,
        jail: &harness::path::PathJail,
        ledger: &harness::ledger::WorkspaceLedger,
        allowed: Option<&[String]>,
    ) -> Result<(StreamedTurn, Vec<String>), String> {
        stream_node_with_tools(
            engine,
            provider,
            model,
            messages.clone(),
            node_id,
            bus,
            session_id,
            task,
            crate::optimize::role_max_tokens("swarm"),
            jail,
            ledger,
            allowed,
        )
        .await
    }
    let err = match attempt(
        engine, provider, model, &messages, session_id, node_id, bus, task.clone(), jail, ledger, allowed,
    )
    .await
    {
        Ok(t) => return Ok(t),
        Err(e) => e,
    };
    let class = failover_class(&err);
    if class.is_none() {
        return Err(err);
    }
    if class == Some("retry") {
        let backoff = std::env::var("ORCH_FAILOVER_BACKOFF_SECS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(3u64);
        if backoff > 0 {
            tokio::time::sleep(std::time::Duration::from_secs(backoff)).await;
        }
        if let Ok(t) = attempt(
            engine, provider, model, &messages, session_id, node_id, bus, task.clone(), jail, ledger, allowed,
        )
        .await
        {
            return Ok(t);
        }
    }
    // Cheap local failover keeps the ticket alive at ~$0.
    match local_fallback(engine, "swarm") {
        Some((lp, lm)) => {
            bus.emit(OrchEvent::FailoverTriggered {
                from: provider.name.clone(),
                to: lp.name.clone(),
                reason: format!("node {} tool loop falling back to local {}: {}", node_id, lm, err),
            });
            attempt(
                engine, &lp, &lm, &messages, session_id, node_id, bus, task, jail, ledger, allowed,
            )
            .await
        }
        None => Err(err),
    }
}

/// Non-streaming node call. Logs usage (role + session) so cloud architect /
/// reviewer calls show up in usage_logs alongside streamed swarm calls, and emits
/// a RouteCompleted hop record for per-model attribution.
async fn call_node(
    engine: &Engine,
    provider: &ProviderRow,
    model: &str,
    messages: Value,
    role: &str,
    session_id: &str,
    bus: &EventBus,
    task: Option<String>,
) -> Result<String, String> {
    let body = Providers::build_body(model, messages, false, &json!({}));
    let start = Instant::now();
    let v = engine.providers.chat(provider, &body).await?;
    let content = v
        .pointer("/choices/0/message/content")
        .and_then(|c| c.as_str())
        .unwrap_or("")
        .to_string();
    let prompt_tokens = v
        .pointer("/usage/prompt_tokens")
        .and_then(|t| t.as_i64())
        .unwrap_or(0);
    let completion_tokens = v
        .pointer("/usage/completion_tokens")
        .and_then(|t| t.as_i64())
        .unwrap_or(0);
    let cost_usd = v.get("cost").and_then(|c| c.as_f64()).unwrap_or(0.0);
    engine.db.log_usage(&UsageRow {
        id: 0,
        session_id: session_id.to_string(),
        provider: provider.name.clone(),
        model: model.to_string(),
        role: role.to_string(),
        prompt_tokens,
        completion_tokens,
        cached_tokens: 0,
        tokens_saved: 0,
        cost_usd,
        latency_ms: start.elapsed().as_millis() as i64,
        created_at: String::new(),
    });
    bus.emit(OrchEvent::RouteCompleted {
        role: role.to_string(),
        provider: provider.name.clone(),
        model: model.to_string(),
        tokens: prompt_tokens + completion_tokens,
        latency_ms: start.elapsed().as_millis() as i64,
        cost_usd,
        task,
    });
    Ok(content)
}

/// Main entry: execute a crew graph for a task.
pub async fn run_pipeline(
    engine: Arc<Engine>,
    graph: PipelineGraph,
    task: String,
    session_id: String,
) -> Result<Value, String> {
    let bus = engine.bus.clone();
    {
        let mut ctrl = engine.pipeline.lock().await;
        ctrl.running = true;
    }
    bus.emit(OrchEvent::PipelineStarted {
        crew: session_id.clone(),
        nodes: graph.nodes.len(),
    });

    let result = execute(&engine, &graph, &task, &session_id, &bus).await;

    {
        let mut ctrl = engine.pipeline.lock().await;
        ctrl.running = false;
        ctrl.paused_at = None;
        ctrl.resume_tx = None;
    }
    // Step 13: honest completion note — "ok=true" must never read as "all
    // done" when files were skipped, conflicted, or need revision.
    let detail = result
        .as_ref()
        .ok()
        .and_then(|v| v.get("verdict"))
        .and_then(|d| d.as_str())
        .map(String::from);
    bus.emit(OrchEvent::PipelineFinished {
        crew: session_id.clone(),
        ok: result.is_ok(),
        detail,
    });
    emit_telemetry(&engine, &bus);
    result
}

fn emit_telemetry(engine: &Engine, bus: &EventBus) {
    let sid = "katana-main";
    let (_p, _c, saved, cost) = engine.db.usage_totals(sid);
    let (local, total) = engine.db.token_split(sid);
    let split = if total > 0 {
        ((local as f64 / total as f64) * 100.0).round() as u32
    } else {
        82
    };
    bus.emit(OrchEvent::TelemetryUpdated {
        local_split: split.min(100),
        saved_tokens: saved,
        cost_usd: cost,
        mcp_calls: engine.db.mcp_call_count(),
    });
}

async fn execute(
    engine: &Arc<Engine>,
    graph: &PipelineGraph,
    task: &str,
    session_id: &str,
    bus: &EventBus,
) -> Result<Value, String> {
    let mut outputs: Vec<Value> = Vec::new();
    let mut blueprint = String::new();
    let mut tickets: Vec<Value> = Vec::new();
    // Step 13: per-agent hop records for the plain-language Run Summary.
    let mut hops: Vec<AgentHop> = Vec::new();
    // Step 13: file paths actually written / staged, for the Run Summary.
    let mut written_paths: Vec<String> = Vec::new();
    let mut proposed_paths: Vec<String> = Vec::new();

    // Step 7: workspace scratchpad + PageRank repo map (seeded by the task
    // prompt + git-dirty files) + state snapshot before any run.
    let ws = context_engine::resolve_workspace(&engine.db);
    let _ = context_engine::ensure_scratchpad(&ws);
    git_tracker::build_repo_map_seeded(&ws, task);
    git_tracker::refresh_and_write_state(&ws);

    // Step 8: built-in internal handoff discipline (terse-handoff) for the
    // Architect -> DevSwarm and DevSwarm -> Reviewer hops. Never applied to
    // user-facing prose (inject_skills filters scope:internal out).
    let internal_note = crate::optimize::load_all_skills(&engine.skills_dir, Some(&ws))
        .into_iter()
        .find(|s| s.scope == "internal")
        .map(|s| format!("[internal handoff discipline]\n{}\n", s.body.trim()));

    // 1) Orchestrator (rule-based intent routing)
    if let Some(orch) = graph.find_by_kind("orchestrator").first().copied().cloned() {
        let intent = classify_intent(task);
        bus.emit(OrchEvent::NodeStatus {
            node_id: orch.id.clone(),
            status: format!("routing -> {}", intent),
            detail: Some("rule engine".into()),
            provider: None,
            model: None,
        });
        hops.push(AgentHop {
            agent: orch.id.clone(),
            role: "rule engine (zero-token router)".into(),
            provider: String::new(),
            model: String::new(),
            did: format!("routed the task to the `{intent}` lane"),
            thought: format!(
                "classified the request as intent `{intent}` from deterministic keywords — no model call needed"
            ),
        });
        // Pulse every wire leaving the orchestrator so the UI (and the E2E suite)
        // observe routing activity in real time.
        for e in graph.edges_from(&orch.id) {
            bus.emit(OrchEvent::WirePulse {
                edge_id: e.id.clone(),
                from: e.source.clone(),
                to: e.target.clone(),
            });
        }
        // Step 10: OS/browser tasks take the DesktopOperator + Vision Reviewer
        // loop instead of the code pipeline.
        if intent == "desktop" {
            let out = crate::desktop_operator::run_loop(&engine, task, session_id).await?;
            return Ok(serde_json::Value::String(out));
        }
    }

    // 2) Exa Search (if wired)
    let mut search_context = String::new();
    if let Some(exa) = graph.find_by_kind("exa").first().copied().cloned() {
        if let Some(exa_prov) = engine.db.provider_by_name("exa") {
            let query = task.trim_start_matches("/search").trim();
            let results = tools::exa_search(&exa_prov, query, 4).await;
            if !results.is_empty() {
                let ctx = tools::build_search_context(&results);
                // Lossless offload of bulky search context (>3k chars) -> pointer stub.
                match context_engine::offload_text(&ws, "exa-search", &ctx) {
                    Some(res) => {
                        context_engine::record_offload(&engine.db, session_id, res.tokens_saved, &res.filename);
                        context_engine::emit_offloaded(&engine.bus, "exa-search", &res);
                        search_context = res.stub;
                    }
                    None => search_context = ctx,
                }
                engine.db.increment_mcp_calls(1);
            }
            bus.emit(OrchEvent::NodeStatus {
                node_id: exa.id.clone(),
                status: format!("{} docs injected", results.len()),
                detail: None,
                provider: None,
                model: None,
            });
            hops.push(AgentHop {
                agent: exa.id.clone(),
                role: "web grounding".into(),
                provider: "exa".into(),
                model: String::new(),
                did: format!("injected {} live search doc(s) as context", results.len()),
                thought: "grounded the task with live web results before planning".into(),
            });
        }
    }

    // 3) Architect -> blueprint + tickets + board
    if let Some(arch) = graph.find_by_kind("architect").first().copied().cloned() {
        if let Some((prov, model)) = resolve_node_model(engine, &arch) {
            bus.emit(OrchEvent::NodeStatus {
                node_id: arch.id.clone(),
                status: "drafting blueprint".into(),
                detail: None,
                provider: Some(prov.name.clone()),
                model: Some(model.clone()),
            });
            let mut messages = json!([
                { "role": "system", "content": "You are a software architect. Produce a concise Markdown plan AND a JSON ticket breakdown. Each ticket: { \"id\", \"title\", \"worker_node_id\", \"instructions\", \"target_files\": [\"repo-relative paths this ticket edits\"] }. Wrap the JSON in a ```json fence. worker_node_id must be one of the dev-swarm node ids provided. Tickets sharing a target_file are scheduled into later waves. End your reply with a line starting \"Concluded:\" — one plain-language sentence on what you decided and why." },
                { "role": "user", "content": format!("Task:\n{}\n\n{}\n\nDev swarm node ids: {}\n\nReturn the plan then the JSON tickets.", task, search_context, swarm_ids(graph).join(", ")) }
            ]);
            // Inject skills.
            let skills = crate::optimize::load_skills(&engine.skills_dir);
            let mut msgs_vec: Vec<Value> = messages.as_array().cloned().unwrap_or_default();
            crate::optimize::inject_skills(&mut msgs_vec, &skills, None, task);
            messages = Value::Array(msgs_vec);
            // Internal handoff discipline on the Architect -> Swarm hop.
            if let Some(note) = &internal_note {
                if let Some(arr) = messages.as_array_mut() {
                    if let Some(first) = arr.iter_mut().find(|m| {
                        m.get("role").and_then(|r| r.as_str()) == Some("system")
                    }) {
                        let c = first
                            .get("content")
                            .and_then(|c| c.as_str())
                            .unwrap_or("")
                            .to_string();
                        first["content"] = Value::String(format!("{note}{c}"));
                    }
                }
            }

            match call_node_resilient(engine, &prov, &model, messages, "architect", session_id, &arch.id, bus, false, Some("blueprint".into())).await {
                Ok(text) => {
                    // Step 12: paired assistant role (compress/verify brief).
                    let text = apply_assistant_spec(
                        engine,
                        arch.data.get("assistant").and_then(|a| a.as_str()).unwrap_or(""),
                        text,
                        bus,
                        session_id,
                    )
                    .await;
                    blueprint = text.clone();
                    tickets = extract_tickets(&text);
                    if tickets.is_empty() {
                        // Fallback: one ticket per swarm node.
                        let ids = swarm_ids(graph);
                        tickets = ids
                            .iter()
                            .enumerate()
                            .map(|(i, id)| {
                                json!({ "id": format!("T{}", i + 1), "title": format!("Task {}", i + 1), "worker_node_id": id, "instructions": task })
                            })
                            .collect();
                    }
                    // Step 13: record the architect hop for the Run Summary.
                    let ticket_titles: Vec<String> = tickets
                        .iter()
                        .map(|t| {
                            format!(
                                "{} \"{}\"",
                                t.get("id").and_then(|x| x.as_str()).unwrap_or("?"),
                                t.get("title").and_then(|x| x.as_str()).unwrap_or("task")
                            )
                        })
                        .collect();
                    hops.push(AgentHop {
                        agent: arch.id.clone(),
                        role: "architect".into(),
                        provider: prov.name.clone(),
                        model: model.clone(),
                        did: format!(
                            "drafted the blueprint and issued {} ticket(s): {}",
                            tickets.len(),
                            ticket_titles.join(", ")
                        ),
                        thought: output_gist(&text),
                    });
                    // Persist the live plan so worker windows (and compactions) keep it.
                    let _ = context_engine::write_plan(&ws, task, &tickets);
                    // Step 9: sync checklist + handoff into .katana/CONTEXT.md.
                    context_engine::note_handoff(&ws, "architect", "tickets dispatched to swarm");
                    let _ = context_engine::refresh_context(&ws);
                    bus.emit(OrchEvent::ContextUpdated {
                        summary: Some("checklist synced to CONTEXT.md".into()),
                    });
                    // Pulse the wires feeding the swarm before the board updates.
                    for e in graph.edges_from(&arch.id) {
                        bus.emit(OrchEvent::WirePulse {
                            edge_id: e.id.clone(),
                            from: e.source.clone(),
                            to: e.target.clone(),
                        });
                    }
                    // Update the project board.
                    let board: Vec<Value> = tickets
                        .iter()
                        .map(|t| {
                            let nid = t.get("worker_node_id").and_then(|x| x.as_str()).unwrap_or("");
                            let node = graph.node(nid);
                            json!({
                                "label": t.get("title").and_then(|x| x.as_str()).unwrap_or("task"),
                                "assignee": nid,
                                "state": "queued",
                                "node_id": nid,
                                "provider": node.and_then(|n| n.data.get("provider").and_then(|p| p.as_str())).unwrap_or(""),
                                "model": node.and_then(|n| n.data.get("model").and_then(|m| m.as_str())).unwrap_or("")
                            })
                        })
                        .collect();
                    engine.db.replace_board(session_id, &board);
                    bus.emit(OrchEvent::BoardUpdated {
                        session_id: session_id.to_string(),
                        tasks: board.clone(),
                    });
                    bus.emit(OrchEvent::NodeStatus {
                        node_id: arch.id.clone(),
                        status: format!("blueprint ready ({} tickets)", tickets.len()),
                        detail: None,
                        provider: Some(prov.name.clone()),
                        model: Some(model.clone()),
                    });
                    outputs.push(json!({ "node": arch.id, "type": "blueprint", "content": blueprint }));
                }
                Err(e) => {
                    bus.emit(OrchEvent::NodeStatus {
                        node_id: arch.id.clone(),
                        status: "failed".into(),
                        detail: Some(e.clone()),
                        provider: Some(prov.name.clone()),
                        model: Some(model.clone()),
                    });
                    return Err(e);
                }
            }
        }
    }

    // 4) Breakpoint gate (pause before releasing to swarm)
    if let Some(bp_edge) = graph
        .edges
        .iter()
        .find(|e| e.breakpoint && graph.node(&e.target).map(|n| n.kind == "swarm").unwrap_or(false))
    {
        let swarm_node = graph.node(&bp_edge.target).cloned();
        if let Some(sn) = swarm_node {
            let (tx, rx) = oneshot::channel::<Value>();
            {
                let mut ctrl = engine.pipeline.lock().await;
                ctrl.paused_at = Some(sn.id.clone());
                ctrl.resume_tx = Some(tx);
                ctrl.blueprint = Some(json!({ "blueprint": blueprint, "tickets": tickets }));
            }
            bus.emit(OrchEvent::BreakpointPaused {
                node_id: sn.id.clone(),
                blueprint: json!({ "blueprint": blueprint, "tickets": tickets }),
            });
            // Await resume (or edited blueprint).
            let _resumed = rx.await.unwrap_or(json!({ "blueprint": blueprint, "tickets": tickets }));
            {
                let mut ctrl = engine.pipeline.lock().await;
                ctrl.paused_at = None;
                ctrl.resume_tx = None;
            }
            bus.emit(OrchEvent::NodeStatus {
                node_id: sn.id.clone(),
                status: "resumed".into(),
                detail: None,
                provider: None,
                model: None,
            });
        }
    }

    // 5) Parallel Dev Swarm + 6) Reviewer loop
    let swarm_nodes = graph.find_by_kind("swarm");
    let max_rounds = { engine.pipeline.lock().await.max_rounds };
    let mut round = 0;
    let mut feedback = String::new();
    // Step 13: whether the loop ended on a pending REVISE verdict (board state).
    // The initial value is never read — every loop exit assigns it first.
    #[allow(unused_assignments)]
    let mut last_needs_revision = false;
    // Step 13 (VerificationGate): run-level ProjectFolder state lives ahead of
    // the loop so every retry round writes + verifies before deciding "done".
    let auto_approve = engine
        .db
        .get_setting("auto_approve_writes")
        .map(|v| v == "true")
        .unwrap_or(false);
    let workspace_path = context_engine::resolve_workspace(&engine.db);
    let workspace = workspace_path.to_string_lossy().to_string();
    let mut conflicts: Vec<String> = Vec::new();
    let mut merged_writes = 0usize;
    let mut verify_results: Vec<VerifyResult> = Vec::new();
    // Step 7: SimHash reviewer-loop detection + cloud escalation state.
    let mut loop_prev_hash: u64 = 0;
    let mut escalate_cloud = false;

    // Step 12: lease guards + merge-base records held until ProjectFolder flush.
    let mut held_guards: Vec<crate::lock_manager::LeaseGuard> = Vec::new();
    let mut held_keys: std::collections::HashSet<String> = std::collections::HashSet::new();
    // Native tool dispatch infrastructure (shared across the whole run): the
    // jail canonicalizes model-supplied paths against the workspace; the
    // ledger tracks read/write stamps so concurrent workers see each other's
    // edits (a stale stamp forces a re-read before editing).
    let tool_jail = Arc::new(
        harness::path::PathJail::new(&ws).map_err(|e| format!("workspace jail: {e}"))?,
    );
    let tool_ledger = harness::ledger::WorkspaceLedger::default();
    loop {
        round += 1;
        // Step 11: conflict-free execution waves (greedy graph coloring over
        // shared target_files); wave N>0 workers preload wave N-1 contents.
        let waves = plan_waves(&tickets);
        emit_scheduler_trace(&bus, &tickets, &waves);
        let mut swarm_outputs = Vec::new();
        let mut round_outputs: Vec<(usize, String)> = Vec::new();
        // Step 13: tickets this round that produced no usable file blocks —
        // they are NOT done and get re-dispatched (bounded by max_rounds).
        let mut round_empty: Vec<String> = Vec::new();
        // Paths written directly by workers via native tool dispatch this
        // round (already on disk + ledger-stamped); ProjectFolder skips them.
        let mut round_tool_written: Vec<String> = Vec::new();
        for (wave_idx, members) in waves.iter().enumerate() {
            let preload = if wave_idx == 0 {
                String::new()
            } else {
                wave_preload(&tickets, &waves, wave_idx, &ws, &round_outputs)
            };
            let mut join_set: JoinSet<(
                String,
                Result<(StreamedTurn, Vec<String>), String>,
                String,
                String,
                usize,
                Vec<crate::lock_manager::LeaseGuard>,
            )> = JoinSet::new();
            for &i in members {
            let ticket = &tickets[i];
            let worker_id = ticket
                .get("worker_node_id")
                .and_then(|w| w.as_str())
                .unwrap_or("");
            let node = if worker_id.is_empty() {
                swarm_nodes.get(i % swarm_nodes.len().max(1)).copied().cloned()
            } else {
                graph.node(worker_id).cloned()
            };
            let Some(node) = node else { continue };
            let Some((prov, model)) = resolve_node_model(engine, &node) else {
                continue;
            };
            // Step 7: stuck-ticket escalation — move local workers to the stronger
            // cloud model once the reviewer loop is detected.
            let (prov, model) = if escalate_cloud && prov.name == "strata" {
                match cloud_worker_model(&engine) {
                    Some((cp, cm)) => {
                        bus.emit(OrchEvent::NodeStatus {
                            node_id: node.id.clone(),
                            status: format!("escalated to cloud (round {})", round),
                            detail: Some(format!("{}/{}", cp.name, cm)),
                            provider: Some(cp.name.clone()),
                            model: Some(cm.clone()),
                        });
                        (cp, cm)
                    }
                    None => (prov, model),
                }
            } else {
                (prov, model)
            };
            let instructions = ticket
                .get("instructions")
                .and_then(|x| x.as_str())
                .unwrap_or(task);
            let title = ticket.get("title").and_then(|x| x.as_str()).unwrap_or("task");
            let task_label = format!(
                "Ticket {}: {}",
                ticket.get("id").and_then(|x| x.as_str()).unwrap_or("?"),
                title
            );
            // Step 7: isolated worker window — PLAN.md + REPO_MAP.md + ticket only.
            // Never the raw multi-turn chat history.
            let feedback_note = if feedback.is_empty() {
                String::new()
            } else {
                format!("(round {round})\n{feedback}")
            };
            let mut system_prompt =
                context_engine::worker_window(&ws, &task_label, instructions, &feedback_note);
            // Internal handoff discipline on the DevSwarm -> Reviewer hop output.
            if let Some(note) = &internal_note {
                system_prompt.push_str(&format!("\n\n{note}"));
            }
            // Step 13: output contract — path-tagged fences (or nothing gets
            // written) + a plain-language Concluded line for the Run Summary.
            // Step 13: output contract, now DIFF-FIRST (Cline-style): existing
            // files are edited with SEARCH/REPLACE, new files are emitted whole.
            system_prompt.push_str(
                "\n\nOutput contract — DIFF-FIRST EDITING (read the [current file contents] block below before you write a line):\n\
                 (1) EXISTING files listed there MUST be edited with SEARCH/REPLACE blocks — never re-emitted whole:\n\
                 ```<lang>:<path>\n<<<<<<< SEARCH\n<exact lines copied from the file, whitespace included>\n=======\n<replacement lines>\n>>>>>>> REPLACE\n```\n\
                   · keep each SEARCH small AND unique (add neighbouring lines so it matches exactly once);\n\
                   · several blocks per file are fine — put them in ONE fence tagged with that path;\n\
                   · a unified diff hunk (@@ -n,m +n,m @@ with space/-/+ lines) is also accepted.\n\
                 (2) NEW files (not listed under [current file contents]) are emitted whole in a path-tagged fence — ```rust:src/new.rs.\n\
                 (3) Untagged, path-less fences are DISCARDED — nothing is written.\n\
                 (4) Finish your reply with a line starting \"Concluded:\" — one plain-language sentence on what you did and why.",
            );
            // Native tool dispatch: the harness exposes jailed file tools for
            // this worker; the fenced contract above remains the fallback.
            system_prompt.push_str(
                "\n\nNative tools are available this run: read_file, write_file, edit_file, list_files, glob_files, grep_files — scoped to this ticket's files. Prefer read_file before editing, then apply changes with edit_file/write_file (workspace-relative paths). If you cannot call tools, the fenced SEARCH/REPLACE contract above remains valid.",
            );
            // Step 11: wave N>0 workers receive prior waves' merged contents.
            if !preload.is_empty() {
                system_prompt.push_str(&format!(
                    "\n\n[prior wave merged contents — do not clobber]\n{preload}"
                ));
            }
            // Read-before-edit: exact current contents of the ticket's existing
            // files. SEARCH anchors must resolve against this text.
            let (edit_ctx, read_paths) = edit_context(&ws, ticket);
            if !edit_ctx.is_empty() {
                system_prompt.push_str(&format!(
                    "\n\n[current file contents — the files you must edit with SEARCH/REPLACE]\n{edit_ctx}"
                ));
                bus.emit(OrchEvent::NodeStatus {
                    node_id: node.id.clone(),
                    status: format!("read {} file(s) before editing", read_paths.len()),
                    detail: Some(read_paths.join(", ")),
                    provider: Some(prov.name.clone()),
                    model: Some(model.clone()),
                });
            }
            let messages = json!([
                { "role": "system", "content": system_prompt },
                { "role": "user", "content": format!("Ticket [{}]: {}\nInstructions:\n{}", ticket.get("id").and_then(|x| x.as_str()).unwrap_or("?"), title, instructions) }
            ]);
            // Step 11: per-file leases (RAII). Contended tickets defer this round
            // unless the key is already leased by an earlier wave of THIS run
            // (waves are serialized per file, so that is advisory-safe).
            let locks = crate::context_engine::locks();
            let mut guards: Vec<crate::lock_manager::LeaseGuard> = Vec::new();
            let mut contested = None;
            for f in ticket_files(ticket) {
                let key = crate::lock_manager::file_key(&f);
                if held_keys.contains(&key) {
                    continue;
                }
                let base = ws.join(&f);
                let hash = git_tracker::sha256_hex(&base);
                match locks.try_acquire(
                    &key,
                    &node.id,
                    &model,
                    ticket.get("id").and_then(|x| x.as_str()).unwrap_or("?"),
                    &hash,
                ) {
                    Ok(g) => guards.push(g),
                    Err(c) => {
                        contested = Some(c);
                        break;
                    }
                }
            }
            for g in &guards {
                if let Some(l) = locks.get_by_id(&g.id) {
                    held_keys.insert(l.resource_key.clone());
                }
            }
            if let Some(c) = contested {
                bus.emit(OrchEvent::NodeStatus {
                    node_id: node.id.clone(),
                    status: format!(
                        "deferred (lock held by {} for {}s)",
                        c.holder_id,
                        c.remaining_ttl_ms / 1000
                    ),
                    detail: Some(c.resource_key.clone()),
                    provider: Some(prov.name.clone()),
                    model: Some(model.clone()),
                });
                hops.push(AgentHop {
                    agent: node.id.clone(),
                    role: "dev-swarm worker".into(),
                    provider: prov.name.clone(),
                    model: model.clone(),
                    did: format!(
                        "deferred {task_label} — the file lock is held by {} for {}s",
                        c.holder_id,
                        c.remaining_ttl_ms / 1000
                    ),
                    thought: format!(
                        "waited for the lock on {} instead of clobbering it",
                        c.resource_key.clone()
                    ),
                });
                continue;
            }
            let node_id = node.id.clone();
            let bus2 = bus.clone();
            let eng = engine.clone();
            let sid = session_id.to_string();
            let working_detail = task_label.clone();
            let prov_name = prov.name.clone();
            let model_slug = model.clone();
            let ticket_idx = i;
            let assistant_spec = node
                .data
                .get("assistant")
                .and_then(|a| a.as_str())
                .unwrap_or("")
                .to_string();
            let tool_jail = tool_jail.clone();
            let tool_ledger = tool_ledger.clone();
            let allowed_scope: Option<Vec<String>> = Some(ticket_files(ticket));
            join_set.spawn(async move {
                // Step 12: 20s heartbeat renewal while the worker streams; the
                // guards themselves are RETURNED to execute() and held alive
                // through Reviewer -> ProjectFolder (RAII release at the very end).
                let hb_ids: Vec<String> = guards.iter().map(|g| g.id.clone()).collect();
                let (tx, rx) = tokio::sync::oneshot::channel::<()>();
                tokio::spawn(async move {
                    let mut iv = tokio::time::interval(std::time::Duration::from_secs(20));
                    iv.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                    let mut rx = rx;
                    loop {
                        tokio::select! {
                            _ = iv.tick() => {
                                for id in &hb_ids {
                                    crate::context_engine::locks().renew(id);
                                }
                            }
                            _ = &mut rx => break,
                        }
                    }
                });
                let out = call_worker_resilient(
                    &eng, &prov, &model, messages, &sid, &node_id, &bus2,
                    Some(task_label),
                    &tool_jail, &tool_ledger, allowed_scope.as_deref(),
                )
                .await;
                // Step 12: paired assistant post-process on success.
                let out = match out {
                    Ok((mut turn, written)) if !assistant_spec.is_empty() => {
                        turn.text =
                            apply_assistant_spec(&eng, &assistant_spec, turn.text, &bus2, &sid).await;
                        Ok((turn, written))
                    }
                    other => other,
                };
                let _ = tx.send(());
                (node_id, out, prov.name.clone(), model.clone(), ticket_idx, guards)
            });
            bus.emit(OrchEvent::NodeStatus {
                node_id: node.id.clone(),
                status: format!("working (round {})", round),
                detail: Some(working_detail),
                provider: Some(prov_name),
                model: Some(model_slug),
            });
        }

        while let Some(res) = join_set.join_next().await {
            // Step 13: ticket label for the Run Summary hop record.
            let hop_label = |idx: usize| -> String {
                tickets
                    .get(idx)
                    .map(|t| {
                        format!(
                            "Ticket {}: {}",
                            t.get("id").and_then(|x| x.as_str()).unwrap_or("?"),
                            t.get("title").and_then(|x| x.as_str()).unwrap_or("task")
                        )
                    })
                    .unwrap_or_else(|| "ticket".into())
            };
            if let Ok((node_id, Ok((turn, written)), p, m, idx, guards)) = res {
                held_guards.extend(guards);
                round_outputs.push((idx, turn.text.clone()));
                for w in &written {
                    if !round_tool_written.contains(w) {
                        round_tool_written.push(w.clone());
                    }
                }
                let label = hop_label(idx);
                bus.emit(OrchEvent::NodeStatus {
                    node_id: node_id.clone(),
                    status: "completed".into(),
                    detail: None,
                    provider: Some(p.clone()),
                    model: Some(m.clone()),
                });
                let n_blocks = parse_code_files(&turn.text).len();
                if n_blocks == 0 && written.is_empty() {
                    round_empty.push(label.clone());
                }
                hops.push(AgentHop {
                    agent: node_id,
                    role: "dev-swarm worker".into(),
                    provider: p,
                    model: m,
                    did: if n_blocks > 0 || !written.is_empty() {
                        let tool_note = if written.is_empty() {
                            String::new()
                        } else {
                            format!(" + {} native tool write(s)", written.len())
                        };
                        format!(
                            "executed {label} — completed with {n_blocks} file block(s){tool_note} handed to ProjectFolder"
                        )
                    } else {
                        format!(
                            "executed {label} — completed but produced NO file output (text-only reply — nothing was written)"
                        )
                    },
                    thought: output_gist(&turn.text),
                });
                swarm_outputs.push(turn.text);
            } else if let Ok((node_id, Err(e), p, m, idx, guards)) = res {
                held_guards.extend(guards);
                let label = hop_label(idx);
                round_empty.push(label.clone());
                bus.emit(OrchEvent::NodeStatus {
                    node_id: node_id.clone(),
                    status: "failed".into(),
                    detail: Some(e.clone()),
                    provider: Some(p.clone()),
                    model: Some(m.clone()),
                });
                hops.push(AgentHop {
                    agent: node_id,
                    role: "dev-swarm worker".into(),
                    provider: p,
                    model: m,
                    did: format!("attempted {label} — failed"),
                    thought: truncate_gist(&e),
                });
            }
        }
        }

        // Reviewer
        let reviewer_verdict = if let Some(rev) = graph.find_by_kind("reviewer").first().copied().cloned() {
            if let Some((prov, model)) = resolve_node_model(engine, &rev) {
                let combined = swarm_outputs.join("\n\n---\n\n");
                let mut messages = json!([
                    { "role": "system", "content": "You are a code reviewer. Compare the swarm output against the architect blueprint. If revisions are needed, start your reply with REVISE: and list what must change. Otherwise start with APPROVE:. Keep that required prefix at the very start, and end your reply with a line starting \"Concluded:\" giving one plain-language sentence on your overall judgment." },
                    { "role": "user", "content": format!("=== BLUEPRINT ===\n{}\n\n=== SWARM OUTPUT ===\n{}", blueprint, combined) }
                ]);
                // Internal handoff discipline: telegraphic reviewer verdicts.
                if let Some(note) = &internal_note {
                    if let Some(arr) = messages.as_array_mut() {
                        if let Some(first) = arr.iter_mut().find(|m| {
                            m.get("role").and_then(|r| r.as_str()) == Some("system")
                        }) {
                            let c = first
                                .get("content")
                                .and_then(|c| c.as_str())
                                .unwrap_or("")
                                .to_string();
                            first["content"] = Value::String(format!("{note}{c}"));
                        }
                    }
                }
                match call_node_resilient(engine, &prov, &model, messages, "reviewer", session_id, &rev.id, bus, false, Some(format!("review round {round}"))).await {
                    Ok(text) => {
                        let revise = text.to_uppercase().starts_with("REVISE");
                        bus.emit(OrchEvent::NodeStatus {
                            node_id: rev.id.clone(),
                            status: if revise {
                                format!("requesting revisions ({}/{})", round, max_rounds)
                            } else {
                                "approved".into()
                            },
                            detail: None,
                            provider: Some(prov.name.clone()),
                            model: Some(model.clone()),
                        });
                        hops.push(AgentHop {
                            agent: rev.id.clone(),
                            role: "reviewer".into(),
                            provider: prov.name.clone(),
                            model: model.clone(),
                            did: format!(
                                "reviewed the round-{round} swarm output and {}",
                                if revise { "requested revisions" } else { "approved it" }
                            ),
                            thought: output_gist(&text),
                        });
                        Some(text)
                    }
                    Err(_) => None,
                }
            } else {
                None
            }
        } else {
            None
        };

        // Step 7: SimHash reviewer-loop detection — near-identical revision notes
        // (hamming <= 4) mean the ticket is stuck; escalate local -> cloud.
        let verdict_text = reviewer_verdict.clone().unwrap_or_default();
        if !verdict_text.is_empty() {
            let h = context_engine::simhash64(&verdict_text);
            if loop_prev_hash != 0 && context_engine::hamming64(h, loop_prev_hash) <= 4 {
                bus.emit(OrchEvent::FailoverTriggered {
                    from: "strata".into(),
                    to: "openrouter".into(),
                    reason: format!(
                        "reviewer loop detected (simhash hamming {}) — escalating ticket to cloud",
                        context_engine::hamming64(h, loop_prev_hash)
                    ),
                });
                escalate_cloud = true;
            }
            loop_prev_hash = h;
        }

        // LinUCB learning: reviewer pass/fail rewards the arm that ran this task.
        {
            let pass = reviewer_verdict
                .as_ref()
                .map(|v| !v.to_uppercase().starts_with("REVISE"))
                .unwrap_or(true);
            let reward = ((if pass { 1.0 } else { 0.0 }) - 0.05 * round as f64).clamp(-1.0, 1.0);
            let x = crate::router::task_features(&format!("{task}\n{blueprint}"));
            let used_arm = if escalate_cloud { 1 } else { 0 };
            let mut bandit = crate::router::LinUcbState::load(&engine.db);
            bandit.update(used_arm, &x, reward);
            bandit.save(&engine.db);
        }

        outputs.push(json!({ "node": "swarm", "round": round, "outputs": swarm_outputs }));
        // Step 9: deltas + handoff synced to .katana/CONTEXT.md after every stage.
        context_engine::note_handoff(
            &ws,
            if escalate_cloud {
                "swarm(cloud)->reviewer"
            } else {
                "swarm(local)->reviewer"
            },
            "round complete",
        );
        let _ = context_engine::refresh_context(&ws);
        bus.emit(OrchEvent::ContextUpdated {
            summary: Some(format!("round {round} deltas synced to CONTEXT.md")),
        });

        let reviewer_revise = reviewer_verdict
            .as_ref()
            .map(|v| v.to_uppercase().starts_with("REVISE"))
            .unwrap_or(false);

        // Step 13 (autonomy): tickets that produced no file blocks are NOT
        // done — re-dispatch them with explicit feedback until max_rounds, so
        // "completed" never sticks on a text-only no-op reply.
        let retry_note = if !round_empty.is_empty() && round < max_rounds {
            Some(format!(
                "REVISE: these tickets produced NO file output (no tool writes, no path-tagged fenced code) and must be redone: {}",
                round_empty.join("; ")
            ))
        } else {
            None
        };

        // 6.5) ProjectFolder — write or propose the files this round produced.
        // Step 13: runs every round so retries rewrite real files (and so the
        // verification gate below checks real disk state, not model claims).
        // Parse the architect blueprint AND the swarm output: the blueprint
        // often carries the complete file content even when a weak worker's
        // reply is prose. Swarm output wins for the same path (last copy).
        let combined_output = swarm_outputs.join("\n\n---\n\n");
        let mut round_files: Vec<(String, String)> = Vec::new();
        for (p, c) in parse_code_files(&format!("{blueprint}\n\n{combined_output}")) {
            if let Some(existing) = round_files.iter_mut().find(|(ep, _)| ep == &p) {
                existing.1 = c;
            } else {
                round_files.push((p, c));
            }
        }
        // Native tool writes are already on disk (atomic + harness-verified);
        // drop scraped duplicates so a fence copy can never clobber a
        // tool-written file.
        if !round_tool_written.is_empty() {
            round_files.retain(|(p, _)| {
                let key = crate::lock_manager::normalize_file_key(p);
                !round_tool_written
                    .iter()
                    .any(|w| crate::lock_manager::normalize_file_key(w) == key)
            });
        }
        // Re-staging each round replaces the previous round's proposals.
        if !auto_approve {
            engine.db.clear_proposed_files(session_id);
        }
        let held_leases: Vec<crate::lock_manager::Lease> = held_guards
            .iter()
            .filter_map(|g| crate::context_engine::locks().get_by_id(&g.id))
            .collect();
        // Scope guard: only paths named by this run's tickets may be written.
        // A stale plan or a wandering worker cannot silently touch unrelated files.
        let allowed_paths = allowed_write_paths(&tickets);
        let mut round_written = 0usize;
        let mut round_verified = 0usize;
        let mut round_proposed = 0usize;
        let mut patched_writes = 0usize;
        let mut patch_added = 0usize;
        let mut patch_removed = 0usize;
        let mut round_patch_errors: Vec<String> = Vec::new();
        for (path, content) in round_files {
            if auto_approve {
                if let Some(full) = safe_path(&workspace_path, &path) {
                    if let Some(parent) = full.parent() {
                        let _ = std::fs::create_dir_all(parent);
                    }
                    // Step 11: optimistic hash check vs the worker's lease base.
                    let rel = crate::lock_manager::normalize_file_key(&path);
                    if !allowed_paths.contains(&rel) {
                        round_patch_errors.push(format!(
                            "{path}: outside ticket scope — refusing to write a file this run did not ticket"
                        ));
                        continue;
                    }
                    let is_patch = git_tracker::is_patch(&content);
                    let (add, del) = if is_patch {
                        // Keep every produced patch on disk for inspection.
                        save_patch_artifact(&workspace_path, round as usize, &path, &content);
                        git_tracker::patch_stats(&content)
                    } else {
                        (0, 0)
                    };
                    let report = guarded_file_write_report(
                        &workspace_path,
                        &rel,
                        content.as_bytes(),
                        &held_leases,
                    );
                    if report.wrote && report.verified {
                        round_written += 1;
                        round_verified += 1;
                        if is_patch {
                            patched_writes += 1;
                            patch_added += add;
                            patch_removed += del;
                        }
                        if !written_paths.contains(&path) {
                            written_paths.push(path.clone());
                        }
                        if report.merged {
                            merged_writes += 1;
                        }
                        git_tracker::note_write(
                            &workspace_path,
                            "project-folder",
                            if is_patch {
                                "patch"
                            } else if report.merged {
                                "merge-3way"
                            } else {
                                "full-file"
                            },
                            &path,
                        );
                    }
                    if report.conflicted {
                        if !conflicts.contains(&path) {
                            conflicts.push(path.clone());
                        }
                        if let Some(err) = report.error {
                            round_patch_errors.push(err);
                        }
                    }
                }
            } else {
                // Step 12: carry the merge-base into the proposed-file diff so
                // POST /api/board/apply-files runs the same guarded write.
                let rel2 = crate::lock_manager::normalize_file_key(&path);
                let base_lease = crate::context_engine::locks()
                    .get_by_file(&rel2)
                    .or_else(|| {
                        held_leases
                            .iter()
                            .find(|l| l.resource_key == crate::lock_manager::file_key(&rel2))
                            .cloned()
                    });
                engine.db.add_proposed_file_with_base(
                    session_id,
                    Some("project-folder"),
                    &path,
                    &content,
                    base_lease
                        .as_ref()
                        .map(|l| l.base_sha256.as_str())
                        .unwrap_or(""),
                    base_lease
                        .as_ref()
                        .and_then(|l| l.base_snapshot.as_ref())
                        .map(|p| p.to_string_lossy().to_string()),
                );
                engine.db.add_board_task(
                    session_id,
                    Some("project-folder"),
                    &format!("Write {}", path),
                    "ProjectFolder",
                    "queued",
                );
                round_proposed += 1;
                if !proposed_paths.contains(&path) {
                    proposed_paths.push(path.clone());
                }
            }
        }
        // Native tool writes bypass ProjectFolder (already on disk); count
        // them in the run summary + git state so the summary stays truthful.
        if !round_tool_written.is_empty() {
            for w in &round_tool_written {
                if !written_paths.contains(w) {
                    written_paths.push(w.clone());
                }
                git_tracker::note_write(&workspace_path, "worker-tools", "native-tool", w);
            }
            round_written += round_tool_written.len();
            round_verified += round_tool_written.len();
        }
        if round_written > 0 || round_proposed > 0 {
            // Refresh the git-backed STATE snapshot after ProjectFolder writes.
            git_tracker::refresh_and_write_state(&workspace_path);
            // Step 9: hot files synced into .katana/CONTEXT.md.
            context_engine::note_handoff(&ws, "project-folder", "files written — hot files updated");
            let _ = context_engine::refresh_context(&ws);
            bus.emit(OrchEvent::ContextUpdated {
                summary: Some("hot files synced to CONTEXT.md".into()),
            });
            bus.emit(OrchEvent::NodeStatus {
                node_id: "project-folder".into(),
                status: format!(
                    "{} written ({} verified, {} patched +{} −{}) · {} proposed",
                    round_written, round_verified, patched_writes, patch_added, patch_removed, round_proposed
                ),
                detail: Some(workspace.clone()),
                provider: None,
                model: None,
            });
            let board = engine.db.list_board(session_id);
            bus.emit(OrchEvent::BoardUpdated {
                session_id: session_id.to_string(),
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
        }
        // Step 13 (VerificationGate): the completion oracle. If files landed
        // this round, run the configured tests/linters; failures are fed back
        // as REVISE instead of letting the run claim success.
        if round_written > 0 {
            let v = run_verification(engine, &workspace_path).await;
            if !v.is_empty() {
                verify_results = v;
            }
        }
        let verify_ok = verify_results.iter().all(|r| r.ok);
        let verify_note = if !verify_ok {
            Some(format!(
                "VERIFICATION FAILED — the workspace tests/linters do not pass. Fix these before replying again:\n{}",
                verify_results
                    .iter()
                    .filter(|r| !r.ok)
                    .map(|r| format!("$ {}\n{}", r.command, r.output_tail))
                    .collect::<Vec<_>>()
                    .join("\n\n")
            ))
        } else {
            None
        };

        // Patch repair: a refused patch is actionable feedback, not a dead end.
        // The next round re-reads the file and gets the exact applier error.
        let patch_note = if !round_patch_errors.is_empty() && round < max_rounds {
            Some(format!(
                "PATCH FAILED — the edit was refused. Re-read the [current file contents] (refreshed every round) and re-emit SEARCH/REPLACE blocks whose SEARCH text matches exactly (whitespace included, anchor must be unique):\n- {}",
                round_patch_errors.join("\n- ")
            ))
        } else {
            None
        };

        let needs_revision = reviewer_revise
            || retry_note.is_some()
            || verify_note.is_some()
            || patch_note.is_some();

        if !needs_revision || round >= max_rounds {
            last_needs_revision = needs_revision;
            break;
        }
        feedback = {
            let mut parts: Vec<String> = Vec::new();
            if let Some(v) = reviewer_verdict {
                parts.push(v);
            }
            if let Some(n) = retry_note {
                parts.push(n);
            }
            if let Some(v) = verify_note {
                parts.push(v);
            }
            if let Some(p) = patch_note {
                parts.push(p);
            }
            parts.join("\n\n")
        };
    }

    // Step 13: honest board state — close this run's tickets so the board
    // never sits at "queued" after a finished run. Proposal rows (assignee
    // ProjectFolder) stay queued so the user can still act on them.
    engine.db.finish_board_tickets(
        session_id,
        if last_needs_revision {
            "needs-revision"
        } else {
            "done"
        },
    );
    {
        let board = engine.db.list_board(session_id);
        bus.emit(OrchEvent::BoardUpdated {
            session_id: session_id.to_string(),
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
    }

    /// Stronger cloud model for stuck-ticket escalation (architect roster first).
fn cloud_worker_model(engine: &Engine) -> Option<(ProviderRow, String)> {
    let providers = engine.db.list_providers();
    let cloud = providers
        .iter()
        .find(|p| p.name == "openrouter" && p.enabled)?;
    let slug = engine
        .db
        .roster_for_role("architect")
        .iter()
        .find(|r| r.provider_id == cloud.id)
        .map(|r| r.model_slug.clone())
        .or_else(|| {
            engine
                .db
                .roster_for_role("swarm")
                .iter()
                .find(|r| r.provider_id == cloud.id)
                .map(|r| r.model_slug.clone())
        })?;
    Some((cloud.clone(), slug))
}

    // (Step 13: ProjectFolder + verification + conflict routing now run per
    // round inside the retry loop; only the final report remains here.)
    // (Step 13: per-round writes now happen inside the retry loop above.)
    // Step 11: merge conflicts route to the Reviewer + Project Board badge.
    if !conflicts.is_empty() {
        for c in &conflicts {
            engine.db.add_board_task(
                session_id,
                Some("project-folder"),
                &format!("Merge conflict: {c}"),
                "Reviewer",
                "conflict",
            );
        }
        bus.emit(OrchEvent::NodeStatus {
            node_id: "reviewer".into(),
            status: format!("merge conflicts routed ({} file(s))", conflicts.len()),
            detail: Some(conflicts.join(", ")),
            provider: None,
            model: None,
        });
        bus.emit(OrchEvent::LocksUpdated {
            summary: Some(format!(
                "{} merge conflict(s) held for review; {merged_writes} 3-way merged",
                conflicts.len()
            )),
        });
    }
    hops.push(AgentHop {
        agent: "project-folder".into(),
        role: "workspace writer".into(),
        provider: String::new(),
        model: String::new(),
        did: format!(
            "flushed the approved output — {} file(s) written, {} proposed for approval, {} merge conflict(s)",
            written_paths.len(),
            proposed_paths.len(),
            conflicts.len()
        ),
        thought: if !written_paths.is_empty() || !proposed_paths.is_empty() {
            "wrote the parsed code fences into the workspace through the lease + merge guard".into()
        } else {
            "found no file fences to flush".into()
        },
    });
    outputs.push(json!({
        "node": "project-folder", "written": written_paths.len(), "proposed": proposed_paths.len(), "workspace": workspace
    }));

    // 7) Image Studio (if image intent)
    let is_image = task.to_lowercase().contains("/image")
        || task.to_lowercase().contains("image")
        || task.to_lowercase().contains("logo")
        || task.to_lowercase().contains("art");
    if is_image {
        if let Some(img) = graph.find_by_kind("image").first().copied().cloned() {
            if let Some((prov, model)) = resolve_node_model(engine, &img) {
                bus.emit(OrchEvent::NodeStatus {
                    node_id: img.id.clone(),
                    status: "generating image".into(),
                    detail: None,
                    provider: Some(prov.name.clone()),
                    model: Some(model.clone()),
                });
                match generate_image(engine, &prov, &model, task).await {
                    Ok((preview, saved_path)) => {
                        if let Some(sp) = saved_path.as_deref() {
                            engine.db.add_board_task(
                                session_id,
                                Some(&img.id),
                                &format!("Image: {}", sp),
                                "ImageStudio",
                                "done",
                            );
                        }
                        let detail = match saved_path.as_deref() {
                            Some(sp) => format!("{} · saved {}", preview, sp),
                            None => preview.clone(),
                        };
                        bus.emit(OrchEvent::NodeStatus {
                            node_id: img.id.clone(),
                            status: if saved_path.is_some() {
                                "image saved".into()
                            } else {
                                "image ready".into()
                            },
                            detail: Some(detail),
                            provider: Some(prov.name.clone()),
                            model: Some(model.clone()),
                        });
                        outputs.push(json!({
                            "node": img.id, "type": "image",
                            "preview": preview, "saved_path": saved_path
                        }));
                    }
                    Err(e) => {
                        bus.emit(OrchEvent::NodeStatus {
                            node_id: img.id.clone(),
                            status: "image failed".into(),
                            detail: Some(e),
                            provider: Some(prov.name.clone()),
                            model: Some(model.clone()),
                        });
                    }
                }
            }
        }
    }

    // Step 13: honest signal when a code run changed nothing — surfaced on
    // /api/ws (and the SSE narration) so "completed" never hides a no-op.
    // Step 13: honest signal when a code run changed nothing — surfaced on
    // /api/ws (and the SSE narration) so "completed" never hides a no-op.
    if written_paths.is_empty() && proposed_paths.is_empty() && conflicts.is_empty() && !tickets.is_empty() {
        bus.emit(OrchEvent::Log {
            level: "warn".into(),
            message: "run finished with NO file changes — worker replies had no parseable file blocks; see Run Summary → Outcome & next steps".into(),
        });
    }

    // Step 13: deterministic plain-language Run Summary (docs/KATANA_SPEC.md §4 rule 9).
    let run_summary = build_run_summary(
        task,
        round,
        &hops,
        &written_paths,
        &proposed_paths,
        conflicts.len(),
        !tickets.is_empty(),
        &verify_results,
    );
    // Step 13: one honest line for the pipeline-finished notification.
    let verify_failed: Vec<&str> = verify_results
        .iter()
        .filter(|r| !r.ok)
        .map(|r| r.command.as_str())
        .collect();
    let verdict = if !verify_failed.is_empty() {
        format!(
            "verification FAILED — {}; {} file(s) written",
            verify_failed.join("; "),
            written_paths.len()
        )
    } else if !conflicts.is_empty() {
        format!(
            "NOT clean — {} merge conflict(s) held for review; {} file(s) written",
            conflicts.len(),
            written_paths.len()
        )
    } else if !tickets.is_empty() && written_paths.is_empty() && proposed_paths.is_empty() {
        "no files changed — nothing was actually done".to_string()
    } else if last_needs_revision {
        format!(
            "revisions still pending at the {round}-round cap; {} file(s) written · {} proposed",
            written_paths.len(),
            proposed_paths.len()
        )
    } else {
        format!(
            "{} file(s) written · {} proposed · {} round(s)",
            written_paths.len(),
            proposed_paths.len(),
            round
        )
    };
    Ok(json!({
        "ok": true,
        "rounds": round,
        "blueprint": blueprint,
        "tickets": tickets,
        "outputs": outputs,
        "run_summary": run_summary,
        "verdict": verdict
    }))
}

fn swarm_ids(graph: &PipelineGraph) -> Vec<String> {
    graph
        .find_by_kind("swarm")
        .iter()
        .map(|n| n.id.clone())
        .collect()
}

/// Step 12: pair/assistant role — post-process a stage's primary output with
/// the paired assistant model (`"provider/model"` spec) into a tight brief.
async fn apply_assistant_spec(
    engine: &Engine,
    spec: &str,
    text: String,
    bus: &EventBus,
    session: &str,
) -> String {
    let Some((prov_name, model)) = spec.split_once('/') else {
        return text;
    };
    let Some(prov) = engine.db.provider_by_name(&normalize_provider(prov_name)) else {
        return text;
    };
    let messages = json!([
        { "role": "system", "content": "You are the paired assistant for this pipeline stage. Compress/verify the primary model's output into a tight, decision-ready brief under 400 tokens." },
        { "role": "user", "content": text },
    ]);
    match stream_node(
        engine,
        &prov,
        model,
        messages,
        "assistant",
        bus,
        session,
        None,
        crate::optimize::role_max_tokens("assistant"),
    )
    .await
    {
        Ok(a) => format!("{text}\n\n[assistant {model}]\n{}", a.text),
        Err(_) => text,
    }
}

/// One verification-command result (Step 13 VerificationGate).
#[derive(Clone)]
pub struct VerifyResult {
    pub command: String,
    pub ok: bool,
    pub exit_code: Option<i32>,
    /// Tail of stdout+stderr (last ~1500 chars) for retry feedback + summary.
    pub output_tail: String,
}

/// Run the user-configured `verify_commands` (tests / linters) in the
/// workspace. This is the deterministic completion oracle adopted from the
/// open-source agent world — Aider's `--test-cmd`/`--auto-test` loop and the
/// Ralph loop (ghuntley.com/ralph): a run is NOT done until real tools pass,
/// regardless of what the model claims. Empty setting => gate disabled.
pub async fn run_verification(engine: &Engine, ws: &Path) -> Vec<VerifyResult> {
    let raw = engine.db.get_setting("verify_commands").unwrap_or_default();
    let cmds: Vec<&str> = raw
        .split(['\n', ';'])
        .map(str::trim)
        .filter(|c| !c.is_empty())
        .collect();
    if cmds.is_empty() {
        return Vec::new();
    }
    let timeout_secs: u64 = engine
        .db
        .get_setting("verify_timeout_secs")
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(300)
        .max(5);
    let mut out = Vec::new();
    for cmd in cmds {
        let mut command = if cfg!(windows) {
            let mut c = tokio::process::Command::new("cmd");
            c.arg("/C").arg(cmd);
            c
        } else {
            let mut c = tokio::process::Command::new("sh");
            c.arg("-c").arg(cmd);
            c
        };
        command
            .current_dir(ws)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        let res = tokio::time::timeout(
            std::time::Duration::from_secs(timeout_secs),
            command.output(),
        )
        .await;
        let result = match res {
            Ok(Ok(o)) => {
                let combined = format!(
                    "{}{}",
                    String::from_utf8_lossy(&o.stdout),
                    String::from_utf8_lossy(&o.stderr)
                );
                let chars: Vec<char> = combined.trim().chars().collect();
                let start = chars.len().saturating_sub(1500);
                VerifyResult {
                    command: cmd.to_string(),
                    ok: o.status.success(),
                    exit_code: o.status.code(),
                    output_tail: chars[start..].iter().collect::<String>().trim().to_string(),
                }
            }
            Ok(Err(e)) => VerifyResult {
                command: cmd.to_string(),
                ok: false,
                exit_code: None,
                output_tail: format!("failed to spawn: {e}"),
            },
            Err(_) => VerifyResult {
                command: cmd.to_string(),
                ok: false,
                exit_code: None,
                output_tail: format!("timed out after {timeout_secs}s"),
            },
        };
        engine.bus.emit(OrchEvent::Log {
            level: if result.ok { "info" } else { "warn" }.into(),
            message: format!(
                "verification: `{}` — {} (exit {})",
                result.command,
                if result.ok { "PASS" } else { "FAIL" },
                result
                    .exit_code
                    .map(|c| c.to_string())
                    .unwrap_or_else(|| "?".into())
            ),
        });
        out.push(result);
    }
    out
}

/// Step 13 (autopilot): flush every file staged in `proposed_files` for a
/// session into its workspace, using the exact same guarded write as
/// `POST /api/board/apply-files`. Called when auto-approve is switched ON
/// (chat control, `katana do`, or `POST /api/pipeline/config`) so the
/// interrupted run actually finishes instead of the command merely acking.
pub async fn apply_pending_proposals_for(engine: &Engine, session_id: &str) -> (usize, usize) {
    let workspace = engine
        .db
        .get_setting("workspace_dir")
        .unwrap_or_else(|| "./orchestrator".into());
    let workspace_path = PathBuf::from(&workspace);
    let files = engine.db.list_proposed_files(session_id);
    let mut written = 0;
    let mut failed = 0;
    for (id, path, content, node, base_sha, base_snap) in files {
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
            let held: Vec<crate::lock_manager::Lease> = if base_sha.is_empty() {
                Vec::new()
            } else {
                vec![crate::lock_manager::Lease {
                    id: format!("proposed-{id}"),
                    resource_key: crate::lock_manager::file_key(&rel),
                    holder_id: node.unwrap_or_else(|| "project-folder".into()),
                    holder_model: "proposed".into(),
                    ticket_id: format!("proposed-{id}"),
                    base_sha256: base_sha,
                    base_snapshot: base_snap.map(PathBuf::from),
                    acquired_at: 0,
                    expires_at: i64::MAX,
                }]
            };
            let report =
                guarded_file_write_report(&workspace_path, &rel, content.as_bytes(), &held);
            if report.wrote && report.verified {
                written += 1;
                git_tracker::note_write(&workspace_path, "autopilot", "auto-approved", &path);
            } else {
                failed += 1;
            }
        } else {
            failed += 1;
        }
        engine.db.delete_proposed_file(id);
    }
    (written, failed)
}

/// Convenience wrapper: apply staged proposals for the ACTIVE session.
pub async fn apply_pending_proposals(engine: &Engine) -> (usize, usize) {
    let sid = engine.current_session.lock().await.clone();
    apply_pending_proposals_for(engine, &sid).await
}

/// Step 11: optimistic hash check + git 3-way merge guard for one file write.
/// Returns `(wrote, merged_3way, conflicted)`. Never blind-overwrites manual
/// edits: unchanged-since-lease writes cleanly; external edits merge; true
/// conflicts are refused and routed to the Reviewer.
/// Outcome of one guarded write, including the reason a patch was refused.
pub struct WriteReport {
    pub wrote: bool,
    pub merged: bool,
    pub conflicted: bool,
    pub error: Option<String>,
    /// True only when the file on disk now holds exactly the intended bytes.
    /// A write is reported as successful only when this is true.
    pub verified: bool,
}

/// Read the file back and confirm it matches the intended bytes exactly.
fn verify_on_disk(full: &Path, expected: &[u8]) -> bool {
    std::fs::read(full).map(|b| b == expected).unwrap_or(false)
}

/// Patch-aware guarded write (Cline-style read-before-edit). An existing file is
/// edited by applying the worker's SEARCH/REPLACE (or unified) patch to the
/// CURRENT disk content, so anchors resolve against what is really on disk. A
/// patch that cannot be applied returns the exact reason — the next round feeds
/// it back to the worker instead of silently holding a conflict.
pub fn guarded_file_write_report(
    ws: &Path,
    rel: &str,
    content: &[u8],
    held: &[crate::lock_manager::Lease],
) -> WriteReport {
    let full = ws.join(rel);
    let content_txt = String::from_utf8_lossy(content).to_string();

    if !git_tracker::is_patch(&content_txt) {
        // Existing-file guard: a full-file rewrite of a file that already has
        // content is refused so the worker must emit a SEARCH/REPLACE patch
        // instead of risking silent content loss. New / empty files write whole.
        let existing_has_content =
            std::fs::metadata(&full).map(|m| m.len() > 0).unwrap_or(false);
        if existing_has_content {
            return WriteReport {
                wrote: false,
                merged: false,
                conflicted: true,
                verified: false,
                error: Some(format!(
                    "{rel}: existing file: emit a SEARCH/REPLACE patch instead of a full-file rewrite"
                )),
            };
        }
        let (wrote, merged, conflicted) = guarded_file_write(ws, rel, content, held);
        let verified = wrote && verify_on_disk(&full, content);
        return WriteReport {
            wrote: verified,
            merged,
            conflicted: conflicted || !verified,
            error: if conflicted {
                Some(format!(
                    "{rel}: write conflicted with external edits — re-read the file and emit a patch against its current content"
                ))
            } else if !verified {
                Some(format!(
                    "{rel}: write reported success but the file on disk does not match — refusing to log it"
                ))
            } else {
                None
            },
            verified,
        };
    }

    let key = crate::lock_manager::file_key(rel);
    let lease = crate::context_engine::locks()
        .get_by_file(rel)
        .or_else(|| held.iter().find(|l| l.resource_key == key).cloned());
    let Ok(disk) = std::fs::read_to_string(&full) else {
        return WriteReport {
            wrote: false,
            merged: false,
            conflicted: true,
            verified: false,
            error: Some(format!(
                "{rel}: target file does not exist — emit the whole file for new files, not a patch"
            )),
        };
    };
    match git_tracker::apply_edit_patch(&disk, &content_txt) {
        Ok(new_text) => {
            // The disk moved since the lease: applying the patch on top of the
            // newer content IS the merge (no blind overwrite).
            let merged = lease
                .as_ref()
                .map(|l| {
                    !l.base_sha256.is_empty()
                        && git_tracker::sha256_hex(&full) != l.base_sha256
                })
                .unwrap_or(false);
            if let Some(parent) = full.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            match std::fs::write(&full, new_text.as_bytes()) {
                Ok(_) => {
                    let verified = verify_on_disk(&full, new_text.as_bytes());
                    if let Some(l) = lease.as_ref() {
                        crate::context_engine::locks().release(&l.id);
                    }
                    WriteReport {
                        wrote: verified,
                        merged,
                        conflicted: !verified,
                        verified,
                        error: if verified {
                            None
                        } else {
                            Some(format!(
                                "{rel}: patch applied in memory but the file on disk does not match — refusing to log it"
                            ))
                        },
                    }
                }
                Err(e) => WriteReport {
                    wrote: false,
                    merged: false,
                    conflicted: true,
                    verified: false,
                    error: Some(format!("{rel}: write failed: {e}")),
                },
            }
        }
        Err(e) => WriteReport {
            wrote: false,
            merged: false,
            conflicted: true,
            verified: false,
            error: Some(format!("{rel}: {e}")),
        },
    }
}

pub fn guarded_file_write(
    ws: &Path,
    rel: &str,
    content: &[u8],
    held: &[crate::lock_manager::Lease],
) -> (bool, bool, bool) {
    let full = ws.join(rel);
    let key = crate::lock_manager::file_key(rel);
    // Live lease first; fall back to records held from earlier waves (Step 12:
    // merge-base info survives into ProjectFolder and apply-files).
    let lease = crate::context_engine::locks()
        .get_by_file(rel)
        .or_else(|| held.iter().find(|l| l.resource_key == key).cloned());
    // Step 12: surgical SEARCH/REPLACE patches are resolved against the merge
    // base FIRST, then the optimistic hash / 3-way merge check runs below.
    let content_txt = String::from_utf8_lossy(content);
    let patched: Vec<u8> = if content_txt.contains("<<<<<<< SEARCH") {
        let snap = lease
            .as_ref()
            .and_then(|l| l.base_snapshot.clone())
            .or_else(|| {
                held.iter()
                    .find(|l| l.resource_key == key)
                    .and_then(|l| l.base_snapshot.clone())
            });
        let base_str = snap
            .and_then(|p| std::fs::read_to_string(p).ok())
            .unwrap_or_else(|| std::fs::read_to_string(&full).unwrap_or_default());
        match git_tracker::apply_search_replace_blocks(&base_str, &content_txt) {
            Ok(p) => p.into_bytes(),
            Err(_) => return (false, false, true),
        }
    } else {
        content.to_vec()
    };
    let content: &[u8] = &patched;
    match lease {
        Some(l) => {
            let disk = std::fs::read(&full).unwrap_or_default();
            if git_tracker::sha256_hex(&full) == l.base_sha256 {
                // Unchanged since lease acquisition: clean write + release.
                if std::fs::write(&full, content).is_ok() {
                    crate::context_engine::locks().release(&l.id);
                    return (true, false, false);
                }
                return (false, false, false);
            }
            // Modified externally while the worker ran: 3-way merge.
            let base = l
                .base_snapshot
                .as_ref()
                .and_then(|p| std::fs::read(p).ok())
                .unwrap_or_default();
            match git_tracker::merge_file_bytes(&base, &disk, content) {
                Ok(m) => {
                    if std::fs::write(&full, m).is_ok() {
                        crate::context_engine::locks().release(&l.id);
                        return (true, true, false);
                    }
                    (false, false, false)
                }
                Err(_) => {
                    crate::context_engine::locks().release(&l.id);
                    (false, false, true)
                }
            }
        }
        None => {
            if std::fs::write(&full, content).is_ok() {
                (true, false, false)
            } else {
                (false, false, false)
            }
        }
    }
}

/// Normalized target files declared by a ticket (`target_files` / `files`).
pub fn ticket_files(t: &Value) -> Vec<String> {
    t.get("target_files")
        .or_else(|| t.get("files"))
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str())
                .map(|s| s.replace('\\', "/"))
                .collect()
        })
        .unwrap_or_default()
}

/// The set of workspace paths a run is allowed to write: the union of every
/// ticket's declared `target_files` / `files`, normalized. Anything outside this
/// set is refused by the ProjectFolder scope guard.
pub fn allowed_write_paths(tickets: &[Value]) -> std::collections::HashSet<String> {
    tickets
        .iter()
        .flat_map(|t| ticket_files(t))
        .map(|p| crate::lock_manager::normalize_file_key(&p))
        .collect()
}

/// Step 11: greedy graph coloring over shared `target_files` — tickets with
/// disjoint files run in Wave 1; any ticket sharing a file is deferred to a
/// later wave (which preloads the earlier wave's contents).
pub fn plan_waves(tickets: &[Value]) -> Vec<Vec<usize>> {
    let mut waves: Vec<Vec<usize>> = Vec::new();
    // file -> waves that already use it
    let mut occupancy: std::collections::HashMap<String, Vec<usize>> =
        std::collections::HashMap::new();
    for (i, t) in tickets.iter().enumerate() {
        let files = ticket_files(t);
        let mut chosen: Option<usize> = None;
        for w in 0..waves.len() {
            let ok = files
                .iter()
                .all(|f| !occupancy.get(f).map(|ws| ws.contains(&w)).unwrap_or(false));
            if ok {
                chosen = Some(w);
                break;
            }
        }
        let w = chosen.unwrap_or(waves.len());
        if w >= waves.len() {
            waves.push(Vec::new());
        }
        waves[w].push(i);
        for f in &files {
            occupancy.entry(f.clone()).or_default().push(w);
        }
    }
    waves
}

/// Wave N>0 workers receive earlier waves' ACTUAL generated code/diffs (ticket
/// outputs) alongside on-disk contents, so Wave 2 sees Wave 1's edits before
/// ProjectFolder flushes anything to disk.
pub fn wave_preload(
    tickets: &[Value],
    waves: &[Vec<usize>],
    wave_idx: usize,
    ws: &Path,
    outputs: &[(usize, String)],
) -> String {
    let mut prior_files: Vec<String> = Vec::new();
    let mut prior_indices: Vec<usize> = Vec::new();
    for w in 0..wave_idx {
        if let Some(members) = waves.get(w) {
            for &i in members {
                prior_indices.push(i);
                for f in ticket_files(&tickets[i]) {
                    if !prior_files.contains(&f) {
                        prior_files.push(f);
                    }
                }
            }
        }
    }
    let mut out = String::new();
    // 1) The actual generated code/diffs from completed prior-wave tickets.
    for (idx, text) in outputs {
        if prior_indices.contains(idx) {
            let tid = tickets
                .get(*idx)
                .and_then(|t| t.get("id"))
                .and_then(|x| x.as_str())
                .unwrap_or("?");
            out.push_str(&format!(
                "--- generated by ticket {tid} (wave output) ---\n{}\n",
                text.chars().take(1500).collect::<String>()
            ));
        }
    }
    // 2) Current on-disk contents of the shared files.
    for f in prior_files {
        if let Ok(c) = std::fs::read_to_string(ws.join(&f)) {
            out.push_str(&format!(
                "--- {f} (current contents) ---\n{}\n",
                c.chars().take(1500).collect::<String>()
            ));
        }
    }
    out
}

/// Stream the wave schedule + file ownership into the delegation trace.
fn emit_scheduler_trace(bus: &EventBus, tickets: &[Value], waves: &[Vec<usize>]) {
    let mut line = String::from("[Scheduler] ");
    let mut prev_files: Vec<String> = Vec::new();
    for (w, members) in waves.iter().enumerate() {
        let parts: Vec<String> = members
            .iter()
            .map(|&i| {
                let holder = tickets[i]
                    .get("worker_node_id")
                    .and_then(|x| x.as_str())
                    .unwrap_or("?");
                format!("{holder} -> {}", ticket_files(&tickets[i]).join(", "))
            })
            .collect();
        if w == 0 {
            line.push_str(&format!("Wave 1: {} | ", parts.join(", ")));
        } else {
            let mut shared: Vec<String> = Vec::new();
            for &i in members {
                for f in ticket_files(&tickets[i]) {
                    if prev_files.contains(&f) && !shared.contains(&f) {
                        shared.push(f);
                    }
                }
            }
            line.push_str(&format!(
                "Wave {} (queued on {}): {} | ",
                w + 1,
                shared.join(", "),
                parts.join(", ")
            ));
        }
        for &i in members {
            for f in ticket_files(&tickets[i]) {
                if !prev_files.contains(&f) {
                    prev_files.push(f);
                }
            }
        }
    }
    let trace = line.trim_end_matches(" | ").to_string();
    bus.emit(OrchEvent::NodeStatus {
        node_id: "scheduler".into(),
        status: "wave schedule".into(),
        detail: Some(trace),
        provider: None,
        model: None,
    });
}

pub fn classify_intent(task: &str) -> &'static str {
    let lower = task.to_lowercase();
    // Step 10: native OS / browser tasks route to the DesktopOperator loop.
    if lower.contains("notepad")
        || lower.contains("mspaint")
        || lower.contains("paint")
        || lower.contains("desktop")
        || lower.contains("screenshot")
        || lower.contains("screen")
        || lower.contains("window")
        || lower.contains("browser")
        || lower.contains("webpage")
        || lower.contains("fill form")
        || lower.contains("fill this form")
        || lower.contains("fill out")
        || lower.contains("click on")
        || lower.contains("click the")
        || lower.contains("type in")
        || lower.contains("launch app")
        || lower.contains("open app")
    {
        "desktop"
    } else if lower.contains("/image") || lower.contains("image") || lower.contains("logo") || lower.contains("art") {
        "image"
    } else if lower.contains("/search") || lower.contains("search") || lower.contains("latest") || lower.contains("news") {
        "search+architect"
    } else {
        "architect"
    }
}

/// Re-run a single node (used by POST /api/pipeline/rerun/:node_id).
pub async fn rerun_node(
    engine: Arc<Engine>,
    graph: PipelineGraph,
    node_id: &str,
    task: &str,
    blueprint: &str,
) -> Result<String, String> {
    let node = graph.node(node_id).cloned().ok_or("node not found")?;
    let (prov, model) = resolve_node_model(&engine, &node).ok_or("no model for node")?;
    let bus = engine.bus.clone();
    bus.emit(OrchEvent::NodeStatus {
        node_id: node_id.to_string(),
        status: "rerunning".into(),
        detail: None,
        provider: Some(prov.name.clone()),
        model: Some(model.clone()),
    });
    let messages = json!([
        { "role": "system", "content": format!("Re-run this node. Blueprint context:\n{}", blueprint) },
        { "role": "user", "content": task }
    ]);
    let out = stream_node(&engine, &prov, &model, messages, node_id, &bus, "", None, None)
        .await?
        .text;
    bus.emit(OrchEvent::NodeStatus {
        node_id: node_id.to_string(),
        status: "rerun complete".into(),
        detail: None,
        provider: Some(prov.name.clone()),
        model: Some(model.clone()),
    });
    Ok(out)
}

/// Generate an image and save it to disk. Supports standard /v1/images/generations
/// (data[0].url / b64_json) AND OpenRouter multimodal /v1/chat/completions image
/// responses (choices[0].message.images[0].image_url.url / base64 data URIs).
/// Returns (preview, saved_relative_path).
async fn generate_image(
    engine: &Engine,
    provider: &ProviderRow,
    model: &str,
    prompt: &str,
) -> Result<(String, Option<String>), String> {
    use base64::Engine as _;
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(120))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new());
    let auth = if provider.api_key.is_empty() {
        "Bearer local".to_string()
    } else {
        format!("Bearer {}", provider.api_key)
    };
    let base = provider.base_url.trim_end_matches('/');
    let mut image_data: Option<String> = None;

    // 1) Standard /images/generations.
    let body = json!({ "model": model, "prompt": prompt, "n": 1 });
    if let Ok(resp) = client
        .post(format!("{}/images/generations", base))
        .header("Authorization", &auth)
        .header("Content-Type", "application/json")
        .json(&body)
        .send()
        .await
    {
        if resp.status().is_success() {
            if let Ok(v) = resp.json::<Value>().await {
                if let Some(u) = v.pointer("/data/0/url").and_then(|x| x.as_str()) {
                    image_data = Some(u.to_string());
                } else if let Some(b64) = v.pointer("/data/0/b64_json").and_then(|x| x.as_str()) {
                    image_data = Some(format!("data:image/png;base64,{}", b64));
                }
            }
        }
    }

    // 2) OpenRouter multimodal /chat/completions fallback.
    if image_data.is_none() {
        let chat_body = json!({
            "model": model,
            "messages": [{ "role": "user", "content": prompt }],
            "modalities": ["image", "text"]
        });
        if let Ok(resp) = client
            .post(format!("{}/chat/completions", base))
            .header("Authorization", &auth)
            .header("Content-Type", "application/json")
            .json(&chat_body)
            .send()
            .await
        {
            if resp.status().is_success() {
                if let Ok(v) = resp.json::<Value>().await {
                    if let Some(img_url) =
                        v.pointer("/choices/0/message/images/0/image_url/url").and_then(|x| x.as_str())
                    {
                        image_data = Some(img_url.to_string());
                    }
                }
            }
        }
    }

    let data = image_data.ok_or_else(|| "no image in response".to_string())?;

    // 3) Decode base64 / data-URI images into <workspace>/assets/ (safe_path guarded).
    let decoded: Option<Vec<u8>> = if data.starts_with("data:") {
        data.split_once(',')
            .and_then(|(_, payload)| base64::engine::general_purpose::STANDARD.decode(payload.as_bytes()).ok())
    } else if data.starts_with("http://") || data.starts_with("https://") {
        None
    } else {
        base64::engine::general_purpose::STANDARD.decode(data.as_bytes()).ok()
    };

    let mut saved_path: Option<String> = None;
    if let Some(bytes) = decoded {
        let workspace_path = context_engine::resolve_workspace(&engine.db);
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let rel = format!("assets/katana_{}.png", ts);
        if let Some(full) = safe_path(&workspace_path, &rel) {
            if let Some(parent) = full.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            if std::fs::write(&full, &bytes).is_ok() {
                saved_path = Some(rel);
            }
        }
    }

    Ok((data, saved_path))
}
// ---- Step 13: parser + summary tests (run with `cargo test --lib`) ----
#[cfg(test)]
mod step13_tests {
    use super::*;

    #[test]
    fn parses_lang_path_fence() {
        let files = parse_code_files("```rust:src/main.rs\nfn main() {}\n```");
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].0, "src/main.rs");
    }

    #[test]
    fn parses_filepath_comment() {
        let files = parse_code_files("// filepath: src/lib.rs\n```rust\npub fn x() {}\n```");
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].0, "src/lib.rs");
    }

    #[test]
    fn parses_info_string_as_path() {
        let files = parse_code_files("```tests/test_thing.py\ndef f():\n    pass\n```");
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].0, "tests/test_thing.py");
    }

    #[test]
    fn parses_prose_announced_path() {
        // The real-world miss: bare ```python fence with the path announced
        // in the prose right above it.
        let text = "**New file:** `tests/test_edit_capability.py`\n\n```python\ndef f():\n    pass\n```";
        let files = parse_code_files(text);
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].0, "tests/test_edit_capability.py");
    }

    #[test]
    fn ignores_bare_fence_without_announcement() {
        assert!(parse_code_files("```python\nprint('hi')\n```").is_empty());
    }

    #[test]
    fn ignores_schema_bullets_above_json_fence() {
        // The false-positive trap: contract bullets above a json fence must
        // never become a phantom file write.
        let text = "Contract:\n\n- `schema`: `katana.ticket/v1`\n- invariants: flat objects only\n\n```json\n{\"a\": 1}\n```";
        assert!(parse_code_files(text).is_empty());
    }

    #[test]
    fn path_gate_rejects_unsafe_tokens() {
        assert!(!looks_like_rel_path("../etc/passwd"));
        assert!(!looks_like_rel_path("/etc/passwd"));
        assert!(!looks_like_rel_path("C:\\x\\y.rs"));
        assert!(!looks_like_rel_path("v1.2"));
        assert!(!looks_like_rel_path("http://x/y.rs"));
        assert!(!looks_like_rel_path(""));
        assert!(looks_like_rel_path("src/main.rs"));
        assert!(looks_like_rel_path("main.py"));
        assert!(looks_like_rel_path(".katana/verify/test-3.json"));
    }

    #[test]
    fn gist_prefers_concluded_line() {
        let text = "blah\nConcluded: I wrote the parser.\nmore";
        assert_eq!(output_gist(text), "I wrote the parser.");
    }

    #[test]
    fn summary_reports_noop_run_actionably() {
        let hops = vec![AgentHop {
            agent: "swarm-1".into(),
            role: "dev-swarm worker".into(),
            provider: "openrouter".into(),
            model: "qwen/qwen4-35b-a3b".into(),
            did: "executed Ticket T1 — completed but produced NO file blocks (text-only reply — nothing was written)".into(),
            thought: "I answered with prose instead of code.".into(),
        }];
        let s = build_run_summary("make a parser", 1, &hops, &[], &[], 0, true, &[]);
        assert!(s.contains("# Run Summary"));
        assert!(s.contains("No files were changed"));
        assert!(s.contains("Outcome & next steps"));
    }

    #[test]
    fn edit_context_reads_existing_target_files() {
        let dir = std::env::temp_dir().join(format!("ktx-ctx-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("proof")).unwrap();
        std::fs::write(
            dir.join("proof").join("alpha.txt"),
            "alpha line 1\nKEEP_A=diff-test\nalpha line 3\n",
        )
        .unwrap();
        let ticket = json!({
            "id": "T1",
            "target_files": ["proof/alpha.txt", "proof/missing.txt"]
        });
        let (ctx, read) = edit_context(&dir, &ticket);
        assert_eq!(read, vec!["proof/alpha.txt".to_string()]);
        assert!(ctx.contains("--- proof/alpha.txt (sha256:"), "{ctx}");
        assert!(ctx.contains("   2| KEEP_A=diff-test"), "{ctx}");
        assert!(!ctx.contains("missing.txt"), "{ctx}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn patch_write_applies_to_current_disk_and_reports_bad_anchor() {
        let dir = std::env::temp_dir().join(format!("ktx-patch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("proof")).unwrap();
        let full = dir.join("proof").join("alpha.txt");
        std::fs::write(&full, "alpha line 1\nKEEP_A=diff-test\nalpha line 3\n").unwrap();

        let patch = "<<<<<<< SEARCH\nKEEP_A=diff-test\n=======\nKEEP_A=EDITED-ALPHA\n>>>>>>> REPLACE\n";
        let r = guarded_file_write_report(&dir, "proof/alpha.txt", patch.as_bytes(), &[]);
        assert!(r.wrote, "error: {:?}", r.error);
        assert_eq!(
            std::fs::read_to_string(&full).unwrap(),
            "alpha line 1\nKEEP_A=EDITED-ALPHA\nalpha line 3\n"
        );

        // A stale anchor is refused WITH its reason so the next round can fix it.
        let bad = "<<<<<<< SEARCH\nKEEP_A=missing\n=======\nX\n>>>>>>> REPLACE\n";
        let r2 = guarded_file_write_report(&dir, "proof/alpha.txt", bad.as_bytes(), &[]);
        assert!(!r2.wrote && r2.conflicted);
        assert!(
            r2.error.unwrap_or_default().contains("not found"),
            "the applier error must be actionable"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
    #[test]
    fn verified_write_logs_exactly_one_line() {
        let dir = std::env::temp_dir().join(format!("ktx-verified-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("proof")).unwrap();
        let full = dir.join("proof").join("alpha.txt");
        std::fs::write(&full, "alpha line 1\nKEEP_A=diff-test\nalpha line 3\n").unwrap();

        let patch = "<<<<<<< SEARCH\nKEEP_A=diff-test\n=======\nKEEP_A=EDITED\n>>>>>>> REPLACE\n";
        let r = guarded_file_write_report(&dir, "proof/alpha.txt", patch.as_bytes(), &[]);
        assert!(r.verified, "write must be verified on disk, error: {:?}", r.error);
        assert_eq!(
            std::fs::read_to_string(&full).unwrap(),
            "alpha line 1\nKEEP_A=EDITED\nalpha line 3\n"
        );

        // note_write is only reached for verified writes; it must append exactly one line.
        let log = dir.join(".katana").join("writes.log");
        assert!(!log.exists(), "no log line before a verified write is recorded");
        crate::git_tracker::note_write(&dir, "project-folder", "patch", "proof/alpha.txt");
        let lines = std::fs::read_to_string(&log).unwrap();
        assert_eq!(lines.lines().count(), 1, "exactly one writes.log line: {lines}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn scope_guard_blocks_unticketed_paths() {
        let tickets = vec![json!({ "id": "T1", "target_files": ["proof/alpha.txt"] })];
        let allowed = allowed_write_paths(&tickets);
        assert!(allowed.contains("proof/alpha.txt"), "ticketed path must be allowed");
        assert!(!allowed.contains("proof/other.txt"), "unticketed path must be refused");
        // Normalization folds backslashes and a leading .\ onto the same key.
        let tickets2 = vec![json!({ "id": "T2", "target_files": [".\\proof\\beta.txt"] })];
        assert!(allowed_write_paths(&tickets2).contains("proof/beta.txt"));
    }

    #[test]
    fn existing_file_rejects_full_rewrite_accepts_patch() {
        let dir = std::env::temp_dir().join(format!("ktx-existing-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("proof")).unwrap();
        let full = dir.join("proof").join("alpha.txt");
        std::fs::write(&full, "alpha line 1\nKEEP_A=diff-test\nalpha line 3\n").unwrap();

        // A full-file rewrite of an existing file is refused; bytes are preserved.
        let rewrite = "alpha line 1\nCLOBBERED\nalpha line 3\n";
        let r = guarded_file_write_report(&dir, "proof/alpha.txt", rewrite.as_bytes(), &[]);
        assert!(!r.wrote && r.conflicted, "full rewrite of an existing file must be refused");
        assert!(
            r.error.unwrap_or_default().contains("existing file"),
            "the refusal must say an existing file needs a patch"
        );
        assert_eq!(
            std::fs::read_to_string(&full).unwrap(),
            "alpha line 1\nKEEP_A=diff-test\nalpha line 3\n",
            "bytes must be untouched after the refused rewrite"
        );

        // A patch to the same file succeeds.
        let patch = "<<<<<<< SEARCH\nKEEP_A=diff-test\n=======\nKEEP_A=EDITED\n>>>>>>> REPLACE\n";
        let r2 = guarded_file_write_report(&dir, "proof/alpha.txt", patch.as_bytes(), &[]);
        assert!(r2.verified, "patch must apply, error: {:?}", r2.error);
        assert!(std::fs::read_to_string(&full).unwrap().contains("KEEP_A=EDITED"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn write_plan_replaces_previous_task() {
        let dir = std::env::temp_dir().join(format!("ktx-plan-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let a = json!({ "id": "A", "title": "task A", "worker_node_id": "swarm-1" });
        let b = json!({ "id": "B", "title": "task B", "worker_node_id": "swarm-1" });
        crate::context_engine::write_plan(&dir, "TASK_A_MARKER", &[a]).unwrap();
        let plan = std::fs::read_to_string(dir.join(".katana").join("PLAN.md")).unwrap();
        assert!(plan.contains("TASK_A_MARKER"));
        // A second request writes a completely fresh plan; the old task is gone.
        crate::context_engine::write_plan(&dir, "TASK_B_MARKER", &[b]).unwrap();
        let plan2 = std::fs::read_to_string(dir.join(".katana").join("PLAN.md")).unwrap();
        assert!(plan2.contains("TASK_B_MARKER"), "the new plan must be present");
        assert!(
            !plan2.contains("TASK_A_MARKER"),
            "a fresh request must not inherit the previous task"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
