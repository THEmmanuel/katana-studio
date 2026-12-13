use crate::db::Db;
use crate::providers::Providers;
use serde_json::{json, Value};
use std::fs;
use std::path::Path;

pub struct Skill {
    pub name: String,
    pub triggers: Vec<String>,
    pub body: String,
    /// "public" = injectable into user-facing prompts; "internal" = only for
    /// inter-agent hops (never user-facing prose), e.g. terse-handoff.
    pub scope: String,
}

/// Load skills from the skills dir. Auto-creates default skills if missing.
pub fn load_skills(dir: &Path) -> Vec<Skill> {
    let _ = fs::create_dir_all(dir);
    ensure_default_skills(dir);
    let mut out = Vec::new();
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) == Some("md") {
                if let Ok(raw) = fs::read_to_string(&path) {
                    out.push(parse_skill(&raw, &path));
                }
            }
        }
    }
    out
}

fn parse_skill(raw: &str, path: &Path) -> Skill {
    let mut name = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("skill")
        .to_string();
    let mut triggers = Vec::new();
    let mut scope = "public".to_string();

    if let Some(rest) = raw.strip_prefix("---") {
        if let Some(end) = rest.find("---") {
            let front = &rest[..end];
            let body = rest[end + 3..].trim_start().to_string();
            for line in front.lines() {
                let line = line.trim();
                if let Some(v) = line.strip_prefix("name:") {
                    name = v.trim().to_string();
                } else if let Some(v) = line.strip_prefix("triggers:") {
                    triggers = v
                        .split(',')
                        .map(|t| t.trim().to_lowercase())
                        .filter(|t| !t.is_empty())
                        .collect();
                } else if let Some(v) = line.strip_prefix("scope:") {
                    scope = v.trim().to_lowercase();
                }
            }
            return Skill {
                name,
                triggers,
                body,
                scope,
            };
        }
    }
    Skill {
        name,
        triggers,
        body: raw.to_string(),
        scope,
    }
}

fn ensure_default_skills(dir: &Path) {
    let rust_architect = dir.join("rust-architect.md");
    if !rust_architect.exists() {
        let _ = fs::write(
            &rust_architect,
            r#"---
name: rust-architect
triggers: rust, axum, cargo, tokio, sqlite, rust-architect
---
You are a senior Rust architect. Produce precise, idiomatic, compilable guidance.
Prefer explicit error handling, async/await with tokio, and clear module boundaries.
When proposing code, keep it minimal and focused on the task. Cite crate versions when relevant.
"#,
        );
    }
    let code_review = dir.join("code-review.md");
    if !code_review.exists() {
        let _ = fs::write(
            &code_review,
            r#"---
name: code-review
triggers: review, diff, audit, critique, code-review
---
You are a rigorous code reviewer. Inspect diffs for correctness, safety, and clarity.
Flag bugs, unsafe blocks, unwrap/expect misuse, missing error handling, and security issues.
Be specific: reference file/line and suggest a concrete fix. Keep praise minimal and actionable.
"#,
        );
    }
    // Built-in inter-agent compression skill: telegraphic handoffs for internal
    // Architect -> DevSwarm and DevSwarm -> Reviewer hops (~50% token cut).
    // scope: internal => never injected into user-facing prose.
    let terse = dir.join("terse-handoff.md");
    if !terse.exists() {
        let _ = fs::write(
            &terse,
            r#"---
name: terse-handoff
triggers: internal-handoff, handoff, architect-to-swarm, swarm-to-reviewer
roles: architect, swarm, reviewer
scope: internal
---
You are in an INTERNAL agent hop (Architect -> DevSwarm or DevSwarm -> Reviewer).
Emit telegraphic, zero-fluff structured specs and diff summaries:
- No prose intros, no apologies, no restating the task or the plan.
- Specs: bullet lists of file paths, symbols, contracts, acceptance criteria.
- Diff summaries: touched symbols, +/- line counts, risk flags only.
- Code fences only for the exact artifact requested.
Never apply this discipline to final user-facing prose.
"#,
        );
    }
}

/// Inject matching skills into the system message (prepend to existing system content).
/// `explicit_skill` selects a skill by name (from a header / prompt bar chip).
pub fn inject_skills(
    messages: &mut Vec<Value>,
    skills_in: &[Skill],
    explicit_skill: Option<&str>,
    last_user: &str,
) {
    // Internal-scope skills (terse-handoff etc.) never touch user-facing prose;
    // the pipeline injects them on inter-agent hops instead.
    let skills: Vec<&Skill> = skills_in.iter().filter(|s| s.scope != "internal").collect();
    let mut matched: Vec<&Skill> = Vec::new();
    if let Some(name) = explicit_skill {
        if let Some(s) = skills.iter().find(|s| s.name.eq_ignore_ascii_case(name)) {
            matched.push(s);
        }
    }
    let lower = last_user.to_lowercase();
    for s in &skills {
        if matched.iter().any(|m| m.name == s.name) {
            continue;
        }
        if s.triggers.iter().any(|t| lower.contains(t)) {
            matched.push(s);
        }
    }
    if matched.is_empty() {
        return;
    }
    let mut injection = String::new();
    for s in matched {
        injection.push_str(&format!("[skill: {}]\n{}\n\n", s.name, s.body.trim()));
    }

    // Prepend to the first system message, or insert a new system message at the front.
    if let Some(first) = messages.iter_mut().find(|m| m.get("role").and_then(|r| r.as_str()) == Some("system"))
    {
        let existing = first.get("content").and_then(|c| c.as_str()).unwrap_or("").to_string();
        let merged = format!("{}{}", injection, existing);
        first["content"] = Value::String(merged);
    } else {
        messages.insert(0, json!({ "role": "system", "content": injection }));
    }
}

/// Strata context compression: when messages exceed `threshold`, summarize the older
/// middle messages via the local strata model, keeping the most recent `keep_recent`.
/// Returns (new_messages, tokens_saved_estimate).
pub async fn compress_context(
    db: &Db,
    providers: &Providers,
    messages: Vec<Value>,
    threshold: usize,
    keep_recent: usize,
) -> (Vec<Value>, i64) {
    if messages.len() <= threshold {
        return (messages, 0);
    }
    let strata = db.provider_by_name("strata");
    let Some(provider) = strata.filter(|p| p.enabled) else {
        return (messages, 0);
    };

    // Split: system messages stay; summarize the middle; keep recent tail verbatim.
    let mut system: Vec<Value> = Vec::new();
    let mut rest: Vec<Value> = Vec::new();
    for m in messages {
        if m.get("role").and_then(|r| r.as_str()) == Some("system") {
            system.push(m);
        } else {
            rest.push(m);
        }
    }
    if rest.len() <= keep_recent + 2 {
        let mut out = system;
        out.extend(rest);
        return (out, 0);
    }
    let split = rest.len() - keep_recent;
    let middle = &rest[..split];
    let tail = &rest[split..];

    let before_text = flatten_text(middle);
    let before_tokens = estimate_tokens(&before_text);

    let summarize_prompt = json!([
        { "role": "system", "content": "Compress the conversation history below into a concise summary. Preserve decisions, file names, code identifiers, and open tasks. Be terse." },
        { "role": "user", "content": before_text }
    ]);
    let body = Providers::build_body(
        &db.roster_for_role("swarm")
            .first()
            .map(|r| r.model_slug.clone())
            .unwrap_or_else(|| "qwen4-35b-a3b-ud-iq4_xs".into()),
        summarize_prompt,
        false,
        &json!({}),
    );

    match providers.chat(&provider, &body).await {
        Ok(resp) => {
            let summary = resp
                .pointer("/choices/0/message/content")
                .and_then(|c| c.as_str())
                .unwrap_or("")
                .to_string();
            if !summary.is_empty() {
                let after_tokens = estimate_tokens(&summary);
                let saved = (before_tokens - after_tokens).max(0);
                let mut out = system;
                out.push(json!({
                    "role": "system",
                    "content": format!("[compressed history]\n{}", summary)
                }));
                out.extend(tail.iter().cloned());
                return (out, saved);
            }
        }
        Err(_) => {
            // Compression failed; pass through unchanged.
        }
    }
    let mut out = system;
    out.extend(rest);
    (out, 0)
}

/// Load skills from BOTH the engine skills dir and `<workspace>/.katana/skills/`
/// (external skill packs). Later dirs win on duplicate names.
pub fn load_all_skills(skills_dir: &Path, workspace: Option<&Path>) -> Vec<Skill> {
    let mut out = load_skills(skills_dir);
    if let Some(ws) = workspace {
        let ws_skills = ws.join(".katana").join("skills");
        if ws_skills.is_dir() {
            let extra = load_skills(&ws_skills);
            for s in extra {
                if !out.iter().any(|o| o.name == s.name) {
                    out.push(s);
                }
            }
        }
    }
    out
}

pub fn flatten_text(messages: &[Value]) -> String {
    messages
        .iter()
        .map(|m| {
            let role = m.get("role").and_then(|r| r.as_str()).unwrap_or("?");
            let content = match m.get("content") {
                Some(Value::String(s)) => s.clone(),
                Some(Value::Array(parts)) => parts
                    .iter()
                    .filter_map(|p| p.get("text").and_then(|t| t.as_str()))
                    .collect::<Vec<_>>()
                    .join(" "),
                _ => String::new(),
            };
            format!("{}: {}", role, content)
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Rough token estimate (~4 chars/token). Good enough for savings accounting.
/// Step 12: KV-cache-aligned static-first prompt ordering. 100% static prefix
/// (system role + skills + MCP tool schemas + REPO_MAP) sits at byte offset 0;
/// volatile state (.katana/CONTEXT.md, ACTIVE LOCKS, STATE.md, user/assistant/
/// tool turns) sits strictly at the tail. Maximizes automatic KV-cache hits on
/// OpenRouter / Anthropic / DeepSeek / local Strata across turns.
pub fn order_for_kv_cache(messages: &[Value]) -> Vec<Value> {
    let mut statics: Vec<Value> = Vec::new();
    let mut volatile: Vec<Value> = Vec::new();
    for m in messages {
        let role = m.get("role").and_then(|r| r.as_str()).unwrap_or("");
        let content = m
            .get("content")
            .and_then(|c| c.as_str())
            .unwrap_or("");
        let vol = role != "system"
            || content.contains(crate::context_engine::CONTEXT_MARKER)
            || content.contains("ACTIVE LOCKS")
            || content.contains("STATE.md snapshot")
            || content.contains("[OFFLOADED to");
        if vol {
            volatile.push(m.clone());
        } else {
            statics.push(m.clone());
        }
    }
    statics.extend(volatile);
    statics
}

/// Step 12: strict per-role output budgets (node config may override via
/// `max_tokens` on the node data; pipeline passes None when overriding).
pub fn role_max_tokens(role: &str) -> Option<i64> {
    match role {
        "indexer" | "assistant" => Some(600),
        "architect" | "taskmaster" => Some(1200),
        "reviewer" => Some(800),
        "swarm" => Some(3000),
        _ => None,
    }
}

pub fn estimate_tokens(text: &str) -> i64 {
    (text.len() as i64) / 4
}

/// Prompt-caching hints for OpenRouter Anthropic requests: inject cache_control + session_id.
pub fn apply_cache_hints(body: &mut Value, provider_name: &str, model: &str, session_id: Option<&str>) {
    if provider_name != "openrouter" {
        return;
    }
    let is_anthropic = model.contains("anthropic") || model.contains("claude");
    if is_anthropic {
        if let Some(obj) = body.as_object_mut() {
            obj.insert(
                "cache_control".into(),
                json!({ "type": "ephemeral" }),
            );
            if let Some(sid) = session_id {
                obj.insert("session_id".into(), json!(sid));
            }
        }
    }
}
