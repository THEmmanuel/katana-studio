//! Step 7 — Active Context Offloading Engine.
//!
//! Keeps every model's window lean and agile:
//! - `.katana/` scratchpad in the workspace (PLAN.md, STATE.md, REPO_MAP.md,
//!   offload/, memory/compacted_history.md)
//! - lossless tool-output offloading ("pointer + preview" stubs under ~600 chars)
//! - two-stage compaction (Stage 1 prune consumed tool outputs; Stage 2 Strata
//!   rolling summary of middle turns)
//! - sub-agent window isolation (workers get PLAN.md + REPO_MAP.md + their ticket)

use crate::db::{Db, UsageRow};
use crate::events::{EventBus, OrchEvent};
use crate::optimize;
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

/// Bulky outputs above this size are offloaded to `.katana/offload/`.
pub const OFFLOAD_THRESHOLD: usize = 3000;
/// Stage 2 also triggers on message count (spec: `messages.len() > 12`).
pub const STAGE2_MSG_THRESHOLD: usize = 12;
/// Turns kept verbatim by both stages.
pub const KEEP_RECENT_TURNS: usize = 4;
/// Approximate target-model context budget (tokens) for the 75% trigger.
pub const DEFAULT_CONTEXT_BUDGET: i64 = 16_384;

static OFFLOAD_SEQ: AtomicU32 = AtomicU32::new(0);

pub fn utc_hms() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() % 86_400)
        .unwrap_or(0);
    format!("{:02}:{:02}:{:02}", secs / 3600, (secs % 3600) / 60, secs % 60)
}

/// Resolve the active workspace (`settings.workspace_dir`, default `./data/workspace`).
pub fn resolve_workspace(db: &Db) -> PathBuf {
    let ws = db
        .get_setting("workspace_dir")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("./data/workspace"));
    // Step 11: keep the lock manager's merge-base workspace in sync.
    crate::lock_manager::init_workspace(&ws);
    ws
}

// ---- Shared lock table (Step 11) --------------------------------------------

static LOCKS: std::sync::OnceLock<crate::lock_manager::LockManager> =
    std::sync::OnceLock::new();

/// Register the shared lease table once (engine build).
pub fn init_locks(mgr: &crate::lock_manager::LockManager) {
    let _ = LOCKS.set(mgr.clone());
}

/// The shared lease table (empty until initialized).
pub fn locks() -> crate::lock_manager::LockManager {
    LOCKS
        .get_or_init(crate::lock_manager::LockManager::new)
        .clone()
}

pub fn katana_dir(ws: &Path) -> PathBuf {
    ws.join(".katana")
}
pub fn offload_dir(ws: &Path) -> PathBuf {
    katana_dir(ws).join("offload")
}
pub fn memory_dir(ws: &Path) -> PathBuf {
    katana_dir(ws).join("memory")
}

/// Create (or top up) the `.katana/` scratchpad: PLAN.md, memory dir, offload dir.
pub fn ensure_scratchpad(ws: &Path) -> std::io::Result<()> {
    fs::create_dir_all(katana_dir(ws))?;
    fs::create_dir_all(offload_dir(ws))?;
    fs::create_dir_all(memory_dir(ws))?;
    let plan = katana_dir(ws).join("PLAN.md");
    if !plan.exists() {
        fs::write(&plan, "# Katana Plan\n\n_No plan yet — the Architect fills this in._\n")?;
    }
    let hist = memory_dir(ws).join("compacted_history.md");
    if !hist.exists() {
        fs::write(&hist, "# Compacted History\n\n_Rolling recursive summary of compacted turns._\n")?;
    }
    Ok(())
}

fn sanitize(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
        .collect()
}

// ---- 64-bit SimHash (FNV-1a over token shingles) --------------------------

/// FNV-1a 64-bit hash.
pub fn fnv1a64(bytes: &[u8]) -> u64 {
    const OFFSET: u64 = 0xcbf29ce484222325;
    const PRIME: u64 = 0x100000001b3;
    let mut h = OFFSET;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(PRIME);
    }
    h
}

/// 64-bit SimHash over token shingles (sliding 3-gram of words; single tokens
/// for short text). Near-duplicate payloads land within a few bits.
pub fn simhash64(text: &str) -> u64 {
    let toks: Vec<&str> = text.split_whitespace().collect();
    let mut v = [0i64; 64];
    let mut add = |sh: &str, w: i64| {
        let h = fnv1a64(sh.as_bytes());
        for i in 0..64 {
            v[i] += if (h >> i) & 1 == 1 { w } else { -w };
        }
    };
    if toks.len() >= 3 {
        for w in toks.windows(3) {
            add(&w.join(" "), 1);
        }
    } else {
        for t in &toks {
            add(t, 1);
        }
    }
    let mut out = 0u64;
    for i in 0..64 {
        if v[i] > 0 {
            out |= 1u64 << i;
        }
    }
    out
}

/// Hamming distance between two 64-bit fingerprints.
pub fn hamming64(a: u64, b: u64) -> u32 {
    (a ^ b).count_ones()
}

/// In-memory + persisted near-duplicate index: (simhash, offload filename).
static DEDUP_INDEX: OnceLock<std::sync::Mutex<Vec<(u64, String)>>> = OnceLock::new();

fn dedup_index() -> &'static std::sync::Mutex<Vec<(u64, String)>> {
    DEDUP_INDEX.get_or_init(|| std::sync::Mutex::new(Vec::new()))
}

fn index_path(ws: &Path) -> PathBuf {
    offload_dir(ws).join(".simhash_index")
}

/// Load the persisted dedup index (once per process; file is tiny).
fn load_dedup(ws: &Path) {
    let mut idx = dedup_index().lock().unwrap();
    if idx.is_empty() {
        if let Ok(c) = fs::read_to_string(index_path(ws)) {
            for line in c.lines() {
                if let Some((hex, name)) = line.split_once(' ') {
                    if let Ok(v) = u64::from_str_radix(hex, 16) {
                        idx.push((v, name.to_string()));
                    }
                }
            }
        }
    }
}

fn note_dedup(ws: &Path, sh: u64, filename: &str) {
    let mut idx = dedup_index().lock().unwrap();
    idx.push((sh, filename.to_string()));
    use std::io::Write;
    if let Ok(mut f) = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(index_path(ws))
    {
        let _ = writeln!(f, "{sh:016x} {filename}");
    }
}

#[derive(Debug, Clone)]
pub struct OffloadResult {
    pub filename: String,
    pub stub: String,
    pub chars: usize,
    pub tokens_saved: i64,
    /// True when a near-duplicate (SimHash hamming <= 4) was already stored —
    /// no new file was written.
    pub dedup_hit: bool,
}

/// Lossless offload: text above `OFFLOAD_THRESHOLD` is written in full to
/// `.katana/offload/<tool>_<id>.txt` and replaced by a compact pointer stub
/// (header + first 10 lines, preview capped so the stub stays under ~600 chars).
/// SimHash near-duplicates skip the write and point at the existing file.
pub fn offload_text(ws: &Path, tool: &str, text: &str) -> Option<OffloadResult> {
    if text.len() <= OFFLOAD_THRESHOLD {
        return None;
    }
    let _ = ensure_scratchpad(ws);
    let mut preview: String = text.lines().take(10).collect::<Vec<_>>().join("\n");
    preview = preview.chars().take(400).collect();

    // SimHash dedup: skip near-duplicate chunks before writing.
    let sh = simhash64(text);
    load_dedup(ws);
    let existing = {
        let idx = dedup_index().lock().unwrap();
        idx.iter()
            .find(|(s, name)| {
                hamming64(*s, sh) <= 4 && offload_dir(ws).join(name).is_file()
            })
            .map(|(_, n)| n.clone())
    };
    if let Some(name) = existing {
        let stub = format!(
            "[OFFLOADED to .katana/offload/{} ({} chars, dedup hit) | Preview:\n{}\n... | Call katana_read_slice(path, start_line, end_line) to inspect more]",
            name,
            text.len(),
            preview
        );
        let tokens_saved = optimize::estimate_tokens(text) - optimize::estimate_tokens(&stub);
        return Some(OffloadResult {
            filename: name,
            stub,
            chars: text.len(),
            tokens_saved: tokens_saved.max(0),
            dedup_hit: true,
        });
    }

    let seq = OFFLOAD_SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    let filename = format!("{}_{}_{:08x}.txt", sanitize(tool), seq, nanos ^ (text.len() as u32));
    let path = offload_dir(ws).join(&filename);
    fs::write(&path, text).ok()?;
    note_dedup(ws, sh, &filename);
    let stub = format!(
        "[OFFLOADED to .katana/offload/{} ({} chars) | Preview:\n{}\n... | Call katana_read_slice(path, start_line, end_line) to inspect more]",
        filename,
        text.len(),
        preview
    );
    let tokens_saved = optimize::estimate_tokens(text) - optimize::estimate_tokens(&stub);
    Some(OffloadResult {
        filename,
        stub,
        chars: text.len(),
        tokens_saved: tokens_saved.max(0),
        dedup_hit: false,
    })
}

/// Record exact `tokens_saved` in SQLite usage_logs (role `context-offload`).
pub fn record_offload(db: &Db, session_id: &str, saved: i64, detail: &str) {
    if saved <= 0 {
        return;
    }
    db.log_usage(&UsageRow {
        id: 0,
        session_id: session_id.to_string(),
        provider: "katana".into(),
        model: "context-engine".into(),
        role: "context-offload".into(),
        prompt_tokens: 0,
        completion_tokens: 0,
        cached_tokens: 0,
        tokens_saved: saved,
        cost_usd: 0.0,
        latency_ms: 0,
        created_at: detail.to_string(),
    });
}

/// Broadcast a `contextOffloaded` event over /api/ws.
pub fn emit_offloaded(bus: &EventBus, tool: &str, res: &OffloadResult) {
    bus.emit(OrchEvent::ContextOffloaded {
        tool: tool.to_string(),
        file: res.filename.clone(),
        chars: res.chars as i64,
        tokens_saved: res.tokens_saved,
    });
}

/// Offload bulky `role: "tool"` result messages in place; returns tokens saved.
pub fn offload_tool_results(
    ws: &Path,
    results: &mut Vec<Value>,
    db: &Db,
    session_id: &str,
    bus: &EventBus,
) -> i64 {
    let mut saved = 0;
    for m in results.iter_mut() {
        let content = m.get("content").and_then(|c| c.as_str()).unwrap_or("").to_string();
        if content.len() > OFFLOAD_THRESHOLD {
            if let Some(res) = offload_text(ws, "tool", &content) {
                saved += res.tokens_saved;
                m["content"] = Value::String(res.stub.clone());
                record_offload(db, session_id, res.tokens_saved, &res.filename);
                emit_offloaded(bus, "tool", &res);
            }
        }
    }
    saved
}

/// `katana_read_slice(path, start_line, end_line)` — targeted line ranges from
/// workspace files (incl. `.katana/offload/*`) without bloating context.
pub fn read_slice(ws: &Path, rel_path: &str, start: i64, end: i64) -> Result<String, String> {
    let trimmed = rel_path.trim().replace('\\', "/");
    if trimmed.is_empty() {
        return Err("path required".into());
    }
    if trimmed.starts_with('/') || trimmed.chars().nth(1) == Some(':') {
        return Err("absolute paths not allowed".into());
    }
    if trimmed.split('/').any(|c| c == "..") {
        return Err("path traversal not allowed".into());
    }
    let full = ws.join(&trimmed);
    if !full.is_file() {
        return Err(format!("no such file: {trimmed}"));
    }
    let content = fs::read_to_string(&full).map_err(|e| format!("read failed: {e}"))?;
    let lines: Vec<&str> = content.lines().collect();
    if lines.is_empty() {
        return Ok(String::new());
    }
    let s = (start.max(1) as usize).min(lines.len());
    let e = (end.max(s as i64) as usize).min(lines.len());
    // Step 12: signature-folded slicing for code files.
    let ext = trimmed.rsplit('.').next().unwrap_or("").to_lowercase();
    if matches!(
        ext.as_str(),
        "rs" | "ts" | "tsx" | "js" | "jsx" | "py" | "go" | "java" | "c" | "cpp" | "h"
    ) {
        return Ok(fold_slice(&lines, s, e));
    }
    Ok(lines[s - 1..e].join("\n"))
}

/// Step 12: signature-folded slice: top-of-file imports/structs/types stay,
/// the requested [start..end] range is verbatim, and every other function
/// outside the range folds into a single-line stub
/// (`fn foo(...) { /* ... N lines ... */ }`).
pub fn fold_slice(lines: &[&str], start: usize, end: usize) -> String {
    let mut spans: Vec<(usize, usize)> = Vec::new();
    let mut cur: Option<usize> = None;
    for (i, l) in lines.iter().enumerate() {
        let t = l.trim_start();
        let opens_fn = t.starts_with("fn ")
            || t.starts_with("pub fn ")
            || t.starts_with("async fn ")
            || t.starts_with("pub async fn ")
            || (t.contains("function ") && l.contains('('));
        match cur {
            None => {
                if opens_fn {
                    cur = Some(i);
                }
            }
            Some(_) => {
                if t.starts_with('}') {
                    if let Some(s) = cur.take() {
                        spans.push((s, i));
                    }
                }
            }
        }
    }
    let first_fn = spans.first().map(|s| s.0).unwrap_or(lines.len());
    let mut out: Vec<String> = Vec::new();
    for l in lines.iter().take(first_fn.min(40)) {
        out.push((*l).to_string());
    }
    for l in &lines[(start - 1).min(lines.len())..end.min(lines.len())] {
        out.push((*l).to_string());
    }
    for (s, e) in &spans {
        if *s >= start - 1 && *e < end {
            continue;
        }
        let sig = lines[*s].trim();
        out.push(format!("{sig} {{ /* ... {} lines ... */ }}", e - s + 1));
    }
    out.join("\n")
}

/// `katana_search_offload(query)` — search offloaded files + REPO_MAP.md.
pub fn search_offload(ws: &Path, query: &str) -> Result<String, String> {
    let q = query.to_lowercase();
    let mut hits: Vec<String> = Vec::new();
    let map = katana_dir(ws).join("REPO_MAP.md");
    if let Ok(c) = fs::read_to_string(&map) {
        for (i, l) in c.lines().enumerate() {
            if l.to_lowercase().contains(&q) {
                hits.push(format!("REPO_MAP.md:{}: {}", i + 1, l.trim()));
            }
        }
    }
    if let Ok(entries) = fs::read_dir(offload_dir(ws)) {
        'outer: for e in entries.flatten() {
            let p = e.path();
            if let Ok(c) = fs::read_to_string(&p) {
                for (i, l) in c.lines().enumerate() {
                    if l.to_lowercase().contains(&q) {
                        hits.push(format!(
                            "{}:{}: {}",
                            p.file_name().unwrap_or_default().to_string_lossy(),
                            i + 1,
                            l.trim()
                        ));
                        if hits.len() >= 40 {
                            break 'outer;
                        }
                    }
                }
            }
        }
    }
    if hits.is_empty() {
        Ok(format!("no matches for '{query}'"))
    } else {
        Ok(hits.join("\n"))
    }
}

/// `katana_update_plan(markdown)` — rewrite `.katana/PLAN.md`.
pub fn update_plan(ws: &Path, markdown: &str) -> Result<usize, String> {
    let _ = ensure_scratchpad(ws);
    let path = katana_dir(ws).join("PLAN.md");
    fs::write(&path, markdown).map_err(|e| e.to_string())?;
    Ok(markdown.len())
}

/// Write the Architect plan as a live checklist into `.katana/PLAN.md`
/// (survives all context compactions — workers read it instead of chat history).
pub fn write_plan(ws: &Path, task: &str, tickets: &[Value]) -> std::io::Result<()> {
    let _ = ensure_scratchpad(ws);
    let mut md = format!("# Katana Plan\n\n## Task\n{}\n\n## Architect checklist\n", task);
    for t in tickets {
        let title = t.get("title").and_then(|x| x.as_str()).unwrap_or("task");
        let who = t
            .get("worker_node_id")
            .and_then(|x| x.as_str())
            .unwrap_or("unassigned");
        let id = t.get("id").and_then(|x| x.as_str()).unwrap_or("?");
        md.push_str(&format!("- [ ] {} — {} ({})\n", id, title, who));
    }
    fs::write(katana_dir(ws).join("PLAN.md"), md)
}

// ---- Greedy marginal-utility knapsack context packer ----------------------

/// A candidate context item (skill body, tool schema summary, REPO_MAP slice,
/// offload pointer, ticket text, ...) with a relevance score.
#[derive(Clone, Debug)]
pub struct ContextItem {
    pub id: String,
    pub text: String,
    pub score: f64,
    pub path: String,
}

/// Greedy knapsack packer: sorts candidates by score/token-cost (with a 0.5^k
/// diversity penalty for duplicate file paths) and packs the highest-utility
/// subset that fits STRICTLY within `budget_tokens`.
pub fn pack_context(budget_tokens: i64, items: Vec<ContextItem>) -> Vec<ContextItem> {
    let mut seen: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    let mut scored: Vec<(f64, usize, ContextItem)> = Vec::new();
    for (i, it) in items.into_iter().enumerate() {
        let k = seen.entry(it.path.clone()).or_insert(0);
        *k += 1;
        let eff = it.score * 0.5f64.powi((*k - 1) as i32);
        let cost = optimize::estimate_tokens(&it.text).max(1) as f64;
        scored.push((eff / cost, i, it));
    }
    scored.sort_by(|a, b| {
        b.0.partial_cmp(&a.0)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let mut remaining = budget_tokens;
    let mut picked: Vec<(usize, ContextItem)> = Vec::new();
    for (_, i, it) in scored {
        let cost = optimize::estimate_tokens(&it.text).max(1);
        if cost <= remaining {
            remaining -= cost;
            picked.push((i, it));
        }
    }
    picked.sort_by_key(|(i, _)| *i);
    picked.into_iter().map(|(_, it)| it).collect()
}

/// Worker context budget (tokens) — PLAN + REPO_MAP + ticket must fit strictly.
pub const WORKER_BUDGET_TOKENS: i64 = 1200;

/// Sub-agent window isolation: a DevSwarm worker's ENTIRE context is PLAN.md +
/// REPO_MAP.md + its ticket (target file slices live in REPO_MAP), knapsack-
/// packed into a strict token budget. Never raw multi-turn chat history.
pub fn worker_window(ws: &Path, ticket_label: &str, instructions: &str, feedback: &str) -> String {
    let _ = ensure_scratchpad(ws);
    let read_capped = |p: PathBuf, cap: usize| -> String {
        fs::read_to_string(p)
            .map(|s| s.chars().take(cap).collect())
            .unwrap_or_default()
    };
    let plan = read_capped(katana_dir(ws).join("PLAN.md"), 2400);
    let map = read_capped(katana_dir(ws).join("REPO_MAP.md"), 2400);

    let mut items = vec![
        ContextItem {
            id: "ticket".into(),
            text: ticket_label.to_string(),
            score: 100.0,
            path: "ticket".into(),
        },
        ContextItem {
            id: "instructions".into(),
            text: instructions.to_string(),
            score: 90.0,
            path: "ticket".into(),
        },
    ];
    if !feedback.is_empty() {
        items.push(ContextItem {
            id: "feedback".into(),
            text: feedback.to_string(),
            score: 80.0,
            path: "feedback".into(),
        });
    }
    if !plan.is_empty() {
        items.push(ContextItem {
            id: "plan".into(),
            text: plan,
            score: 70.0,
            path: ".katana/PLAN.md".into(),
        });
    }
    if !map.is_empty() {
        items.push(ContextItem {
            id: "map".into(),
            text: map,
            score: 60.0,
            path: ".katana/REPO_MAP.md".into(),
        });
    }
    let packed = pack_context(WORKER_BUDGET_TOKENS, items);
    let has = |id: &str| packed.iter().any(|i| i.id == id);
    let get = |id: &str| {
        packed
            .iter()
            .find(|i| i.id == id)
            .map(|i| i.text.clone())
            .unwrap_or_default()
    };

    let mut s = String::from("You are a dev swarm worker. Implement ONLY this ticket, precisely.\n");
    if has("plan") {
        s.push_str(&format!("\n=== .katana/PLAN.md ===\n{}\n", get("plan")));
    }
    if has("map") {
        s.push_str(&format!(
            "\n=== .katana/REPO_MAP.md (target file slices & signatures) ===\n{}\n",
            get("map")
        ));
    }
    s.push_str(&format!("\n=== TICKET ===\n{}\n", ticket_label));
    s.push_str(&format!("\nInstructions:\n{}\n", instructions));
    if has("feedback") {
        s.push_str(&format!(
            "\n=== REVIEWER FEEDBACK (apply fixes) ===\n{}\n",
            get("feedback")
        ));
    }
    s.push_str(
        "\nChat history is intentionally excluded to keep your window lean. Use katana_read_slice to inspect any file referenced above.",
    );
    // Step 12: surgical patches instead of full-file rewrites.
    s.push_str(
        "\nPATCH RULE: when modifying an existing file emit compact surgical patches as <<<<<<< SEARCH ... ======= ... >>>>>>> REPLACE blocks; use full fenced files only for brand-new files.",
    );
    s
}

/// Stage 1: prune consumed tool outputs older than the last `KEEP_RECENT_TURNS`
/// messages — bulky tool/assistant-code content is offloaded losslessly and
/// replaced with compact pointers. Returns tokens saved.
pub fn stage1_prune(ws: &Path, msgs: &mut Vec<Value>) -> i64 {
    let mut saved = 0;
    if msgs.len() <= KEEP_RECENT_TURNS + 1 {
        return saved;
    }
    let cutoff = msgs.len() - KEEP_RECENT_TURNS;
    for i in 0..cutoff {
        let role = msgs[i]
            .get("role")
            .and_then(|r| r.as_str())
            .unwrap_or("")
            .to_string();
        let content = msgs[i]
            .get("content")
            .and_then(|c| c.as_str())
            .unwrap_or("")
            .to_string();
        if (role == "tool" || role == "assistant") && content.len() > OFFLOAD_THRESHOLD {
            let tool = if role == "tool" { "tool" } else { "assistant-code" };
            if let Some(res) = offload_text(ws, tool, &content) {
                saved += res.tokens_saved;
                msgs[i]["content"] = Value::String(res.stub);
            }
        }
    }
    saved
}

/// Stage 2: Strata rolling compaction. Triggers when the estimated prompt exceeds
/// 75% of the context budget OR `messages.len() > STAGE2_MSG_THRESHOLD`. Keeps
/// system instructions, a compacted-summary pointer (rolling `.katana/memory/
/// compacted_history.md`), and the most recent turns verbatim.
pub async fn stage2_compact(
    db: &Db,
    providers: &crate::providers::Providers,
    ws: &Path,
    msgs: Vec<Value>,
) -> (Vec<Value>, i64) {
    let budget = std::env::var("ORCH_CONTEXT_BUDGET")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(DEFAULT_CONTEXT_BUDGET);
    let est_tokens = optimize::estimate_tokens(&optimize::flatten_text(&msgs));
    if msgs.len() <= STAGE2_MSG_THRESHOLD && est_tokens <= budget * 75 / 100 {
        return (msgs, 0);
    }
    let mut system: Vec<Value> = Vec::new();
    let mut rest: Vec<Value> = Vec::new();
    for m in msgs {
        if m.get("role").and_then(|r| r.as_str()) == Some("system") {
            system.push(m);
        } else {
            rest.push(m);
        }
    }
    if rest.len() <= KEEP_RECENT_TURNS + 2 {
        let mut out = system;
        out.extend(rest);
        return (out, 0);
    }
    let split = rest.len() - KEEP_RECENT_TURNS;
    let middle = &rest[..split];
    let tail = &rest[split..];
    let before_text = optimize::flatten_text(middle);
    let before_tokens = optimize::estimate_tokens(&before_text);

    // Rolling summary via the local Strata Qwen model.
    let strata = db.provider_by_name("strata").filter(|p| p.enabled);
    let summary = match strata {
        Some(provider) => {
            let prompt = json!([
                { "role": "system", "content": "Compress the conversation history below into a concise rolling summary. Preserve decisions, file names, code identifiers, and open tasks. Be terse." },
                { "role": "user", "content": before_text }
            ]);
            let body = crate::providers::Providers::build_body(
                &db.roster_for_role("swarm")
                    .first()
                    .map(|r| r.model_slug.clone())
                    .unwrap_or_else(|| "qwen4-35b-a3b-ud-iq4_xs".into()),
                prompt,
                false,
                &json!({}),
            );
            match providers.chat(&provider, &body).await {
                Ok(resp) => resp
                    .pointer("/choices/0/message/content")
                    .and_then(|c| c.as_str())
                    .unwrap_or("")
                    .to_string(),
                Err(_) => String::new(),
            }
        }
        None => String::new(),
    };
    if summary.is_empty() {
        let mut out = system;
        out.extend(rest);
        return (out, 0);
    }

    // Append the recursive rolling summary to .katana/memory/compacted_history.md.
    let _ = ensure_scratchpad(ws);
    let mem = memory_dir(ws).join("compacted_history.md");
    let after_tokens = optimize::estimate_tokens(&summary);
    let saved = (before_tokens - after_tokens).max(0);
    let mut doc = fs::read_to_string(&mem).unwrap_or_default();
    doc.push_str(&format!(
        "\n\n## Compaction @ {} (saved ~{} tok)\n{}\n",
        utc_hms(),
        saved,
        summary.trim()
    ));
    let _ = fs::write(&mem, &doc);

    let mut out = system;
    out.push(json!({
        "role": "system",
        "content": format!("[compacted history]\nRolling summary preserved in .katana/memory/compacted_history.md:\n{}", summary.trim())
    }));
    out.extend(tail.iter().cloned());
    (out, saved)
}

/// Combined entry point used by the gateway: Stage 1 prune, then Stage 2 rolling
/// compaction. Returns (messages, tokens_saved).
pub async fn two_stage_compact(
    db: &Db,
    providers: &crate::providers::Providers,
    ws: &Path,
    msgs: Vec<Value>,
) -> (Vec<Value>, i64) {
    let mut msgs = msgs;
    let s1 = stage1_prune(ws, &mut msgs);
    let (msgs, s2) = stage2_compact(db, providers, ws, msgs).await;
    (msgs, s1 + s2)
}

/// Offload stats for the UI / API (offload file count + total size).
pub fn offload_stats(ws: &Path) -> Value {
    let mut count = 0usize;
    let mut bytes = 0u64;
    if let Ok(entries) = fs::read_dir(offload_dir(ws)) {
        for e in entries.flatten() {
            count += 1;
            bytes += e.metadata().map(|m| m.len()).unwrap_or(0);
        }
    }
    json!({ "files": count, "bytes": bytes })
}

// ---- Universal Cross-Session Context (.katana/CONTEXT.md) ------------------

/// Hard cap: <= 800 tokens (~3,200 chars) for the whole living context file.
pub const CONTEXT_TOKEN_CAP: i64 = 800;
pub const CONTEXT_CHAR_CAP: usize = 3_200;

/// Marker line injected at the top of CONTEXT.md (dedup key for injection).
pub const CONTEXT_MARKER: &str = "# KATANA UNIVERSAL CONTEXT";

/// Durable state that survives CONTEXT.md re-renders (`.katana/context_state.json`).
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct ContextState {
    pub goal: String,
    pub decisions: Vec<String>,
    pub last_model_role: String,
    pub next_step: String,
    pub blockers: String,
}

pub fn context_path(ws: &Path) -> PathBuf {
    katana_dir(ws).join("CONTEXT.md")
}
pub fn context_state_path(ws: &Path) -> PathBuf {
    katana_dir(ws).join("context_state.json")
}
pub fn archive_path(ws: &Path) -> PathBuf {
    memory_dir(ws).join("archive.md")
}

pub fn load_context_state(ws: &Path) -> ContextState {
    fs::read_to_string(context_state_path(ws))
        .ok()
        .and_then(|s| serde_json::from_str::<ContextState>(&s).ok())
        .unwrap_or_default()
}

pub fn save_context_state(ws: &Path, st: &ContextState) {
    let _ = ensure_scratchpad(ws);
    if let Ok(s) = serde_json::to_string(st) {
        let _ = fs::write(context_state_path(ws), s);
    }
}

fn cap_lines(lines: &[String], budget: usize, archived: &mut Vec<String>) -> String {
    let mut out = String::new();
    for l in lines {
        if out.len() + l.len() + 1 > budget {
            archived.push(l.clone());
            continue;
        }
        out.push_str(l);
        out.push('\n');
    }
    out
}

/// Render the deterministic 6-section CONTEXT.md. Per-section char budgets keep
/// the whole file under the 3,200-char / 800-token hard cap; overflow lines are
/// archived to `.katana/memory/archive.md`.
pub fn render_context(ws: &Path, st: &ContextState) -> String {
    let _ = ensure_scratchpad(ws);
    let mut archived: Vec<String> = Vec::new();
    let mut md = String::from(CONTEXT_MARKER);

    // 1) ACTIVE OBJECTIVE & CONSTRAINTS
    let head = crate::git_tracker::head_line(ws);
    let mut s1 = format!("- workspace: {}\n", ws.display());
    s1.push_str(&format!(
        "- git: {}\n",
        if head.is_empty() {
            "no git repo".to_string()
        } else {
            head
        }
    ));
    s1.push_str(&format!(
        "- goal: {}\n",
        if st.goal.is_empty() {
            "(not set)".to_string()
        } else {
            st.goal.clone()
        }
    ));
    s1.push_str("- rules: read AGENTS.md + docs/KATANA_SPEC.md; minimal diffs; never commit unasked.\n");
    md.push_str("\n## ACTIVE OBJECTIVE & CONSTRAINTS\n");
    let s1_lines: Vec<String> = s1.lines().map(String::from).collect();
    md.push_str(&cap_lines(&s1_lines, 450, &mut archived));

    // 2) PINNED DECISIONS
    md.push_str("\n## PINNED DECISIONS\n");
    let dec: Vec<String> = st
        .decisions
        .iter()
        .map(|d| format!("- {d}"))
        .collect();
    md.push_str(&cap_lines(&dec, 500, &mut archived));

    // 3) LIVE CHECKLIST (synced from .katana/PLAN.md)
    md.push_str("\n## LIVE CHECKLIST\n");
    let plan = fs::read_to_string(katana_dir(ws).join("PLAN.md")).unwrap_or_default();
    let checks: Vec<String> = plan
        .lines()
        .filter(|l| l.trim_start().starts_with("- ["))
        .take(12)
        .map(|l| l.trim().to_string())
        .collect();
    if checks.is_empty() {
        md.push_str("- (no checklist yet)\n");
    } else {
        md.push_str(&cap_lines(&checks, 450, &mut archived));
    }

    // 4) RECENT DELTAS & HOT FILES (git_tracker)
    md.push_str("\n## RECENT DELTAS & HOT FILES\n");
    let gst = crate::git_tracker::refresh_state(ws);
    let mut deltas: Vec<String> = gst
        .porcelain
        .lines()
        .take(6)
        .map(|l| format!("- {l}"))
        .collect();
    for f in gst.files.iter().take(3) {
        deltas.push(format!("- hot: {} ({})", f.path, f.sha256_8));
    }
    if deltas.is_empty() {
        deltas.push("- (clean workspace)".into());
    }
    md.push_str(&cap_lines(&deltas, 450, &mut archived));

    // 5) OFFLOADED POINTERS (index of .katana/offload/*)
    md.push_str("\n## OFFLOADED POINTERS\n");
    let mut offs: Vec<(u64, String, String)> = Vec::new();
    if let Ok(entries) = fs::read_dir(offload_dir(ws)) {
        for e in entries.flatten() {
            let p = e.path();
            let mtime = e.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_secs()).unwrap_or(0);
            let first: String = fs::read_to_string(&p)
                .map(|c| c.lines().next().unwrap_or("").chars().take(60).collect())
                .unwrap_or_default();
            let tok = optimize::estimate_tokens(&fs::read_to_string(&p).unwrap_or_default());
            offs.push((mtime, p.file_name().unwrap_or_default().to_string_lossy().to_string(), format!("{first} [{tok} tok]")));
        }
    }
    offs.sort_by(|a, b| b.0.cmp(&a.0));
    let ptrs: Vec<String> = offs
        .iter()
        .take(6)
        .map(|(_, n, d)| format!("- {n}: {d}"))
        .collect();
    if ptrs.is_empty() {
        md.push_str("- (none)\n");
    } else {
        md.push_str(&cap_lines(&ptrs, 400, &mut archived));
    }

    // 6) SESSION HANDOFF NOTE
    md.push_str("\n## SESSION HANDOFF NOTE\n");
    let mut s6 = format!("- last: {}\n", if st.last_model_role.is_empty() { "(none)".to_string() } else { st.last_model_role.clone() });
    s6.push_str(&format!("- next: {}\n", if st.next_step.is_empty() { "(none)".to_string() } else { st.next_step.clone() }));
    s6.push_str(&format!("- blockers: {}\n", if st.blockers.is_empty() { "none".to_string() } else { st.blockers.clone() }));
    let s6_lines: Vec<String> = s6.lines().map(String::from).collect();
    md.push_str(&cap_lines(&s6_lines, 300, &mut archived));

    // 7) ACTIVE LOCKS / IN-FLIGHT WORK (Step 11; only while leases are held)
    let held = locks().active_locks();
    if !held.is_empty() {
        md.push_str("\n## ACTIVE LOCKS / IN-FLIGHT WORK\n");
        let lock_lines: Vec<String> = held
            .iter()
            .take(6)
            .map(|l| {
                format!(
                    "- {} <- {} ({}) ttl {}s",
                    l.resource_key,
                    l.holder_id,
                    l.holder_model,
                    l.remaining_ttl_ms / 1000
                )
            })
            .collect();
        md.push_str(&cap_lines(&lock_lines, 300, &mut archived));
    }

    // Hard global cap: trim lowest-priority sections until under the cap.
    while md.len() > CONTEXT_CHAR_CAP {
        if let Some(pos) = md.rfind('\n') {
            md.truncate(pos);
        } else {
            break;
        }
    }

    if !archived.is_empty() {
        let mut doc = fs::read_to_string(archive_path(ws)).unwrap_or_else(|_| "# Context Archive\n".into());
        doc.push_str(&format!("\n## {}\n", utc_hms()));
        for l in &archived {
            doc.push_str(l);
            doc.push('\n');
        }
        let _ = fs::write(archive_path(ws), doc);
    }
    md
}

/// Re-render + write `.katana/CONTEXT.md` (auto-initializes if missing).
pub fn refresh_context(ws: &Path) -> Result<String, String> {
    let st = load_context_state(ws);
    let md = render_context(ws, &st);
    fs::write(context_path(ws), &md).map_err(|e| e.to_string())?;
    Ok(md)
}

/// Pin a durable architectural decision (never re-debated).
pub fn pin_decision(ws: &Path, decision: &str) -> Result<(), String> {
    let d = decision.trim();
    if d.is_empty() {
        return Err("empty decision".into());
    }
    let mut st = load_context_state(ws);
    if !st.decisions.iter().any(|x| x == d) {
        st.decisions.push(d.to_string());
    }
    save_context_state(ws, &st);
    refresh_context(ws).map(|_| ())
}

/// Update the goal / handoff next-step / blockers.
pub fn update_context(
    ws: &Path,
    goal: Option<&str>,
    handoff: Option<&str>,
    blockers: Option<&str>,
) -> Result<String, String> {
    let mut st = load_context_state(ws);
    if let Some(g) = goal.map(str::trim).filter(|g| !g.is_empty()) {
        st.goal = g.to_string();
    }
    if let Some(h) = handoff.map(str::trim).filter(|h| !h.is_empty()) {
        st.next_step = h.to_string();
    }
    if let Some(b) = blockers.map(str::trim).filter(|b| !b.is_empty()) {
        st.blockers = b.to_string();
    }
    save_context_state(ws, &st);
    refresh_context(ws)
}

/// Record which model/role acted last (SESSION HANDOFF NOTE) + next step.
pub fn note_handoff(ws: &Path, model_role: &str, next: &str) {
    let mut st = load_context_state(ws);
    st.last_model_role = model_role.to_string();
    if !next.is_empty() {
        st.next_step = next.to_string();
    }
    save_context_state(ws, &st);
    let _ = refresh_context(ws);
}

/// The injectable system-context block (None when CONTEXT.md is missing).
pub fn inject_system(ws: &Path) -> Option<String> {
    fs::read_to_string(context_path(ws))
        .ok()
        .filter(|t| t.contains(CONTEXT_MARKER))
}

/// Save user-edited CONTEXT.md content from the UI (capped).
pub fn save_context_content(ws: &Path, content: &str) -> Result<String, String> {
    if content.len() > CONTEXT_CHAR_CAP {
        return Err(format!("content exceeds cap ({} > {} chars)", content.len(), CONTEXT_CHAR_CAP));
    }
    let _ = ensure_scratchpad(ws);
    fs::write(context_path(ws), content).map_err(|e| e.to_string())?;
    Ok(content.to_string())
}

/// Step 12: one-command project setup (`katana init` / `POST /api/project/init`).
/// Creates the `.katana/` scratchpad, seeds the PPR repo map + STATE, stores the
/// OpenRouter key (arg or `.env`), verifies local Strata (:8080), binds
/// `workspace_dir`, and returns a readiness summary.
pub fn project_init(
    db: &Db,
    workspace: Option<&str>,
    name: Option<&str>,
    openrouter_key: Option<&str>,
) -> Result<Value, String> {
    let ws = match workspace.map(str::trim).filter(|s| !s.is_empty()) {
        Some(p) => PathBuf::from(p),
        None => resolve_workspace(db),
    };
    std::fs::create_dir_all(&ws).map_err(|e| format!("workspace: {e}"))?;
    ensure_scratchpad(&ws).map_err(|e| format!("scratchpad: {e}"))?;
    let _ = std::fs::create_dir_all(ws.join(".katana").join("merge_base"));
    let _ = std::fs::create_dir_all(ws.join(".katana").join("skills"));

    if let Some(n) = name.map(str::trim).filter(|s| !s.is_empty()) {
        update_context(&ws, Some(&format!("project: {n}")), None, None)
            .map_err(|e| e.to_string())?;
    }
    // Initial Personalized PageRank repo indexing + git-backed STATE snapshot.
    let seed = name.unwrap_or("");
    let map_lines = crate::git_tracker::build_repo_map_seeded(&ws, seed);
    crate::git_tracker::refresh_and_write_state(&ws);

    // OpenRouter key: argument > env > .env file (workspace then repo root).
    let key = openrouter_key
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .or_else(|| std::env::var("OPENROUTER_API_KEY").ok().filter(|s| !s.is_empty()))
        .or_else(|| {
            let mut found = None;
            for base in [ws.clone(), std::env::current_dir().unwrap_or_default()] {
                let env_path = base.join(".env");
                if let Ok(txt) = std::fs::read_to_string(env_path) {
                    for line in txt.lines() {
                        if let Some(v) = line
                            .trim()
                            .strip_prefix("OPENROUTER_API_KEY=")
                            .or_else(|| line.trim().strip_prefix("OPENROUTER_API_KEY ="))
                        {
                            let v = v.trim().trim_matches('"').to_string();
                            if !v.is_empty() {
                                found = Some(v);
                                break;
                            }
                        }
                    }
                }
                if found.is_some() {
                    break;
                }
            }
            found
        });
    let mut openrouter_enabled = false;
    if let Some(k) = key {
        if let Some(mut p) = db.provider_by_name("openrouter") {
            p.api_key = k.clone();
            p.enabled = true;
            openrouter_enabled = true;
            let _ = db.upsert_provider(&p.name, &p.base_url, &p.api_key, p.enabled);
        } else {
            let _ = db.upsert_provider(
                "openrouter",
                "https://openrouter.ai/api/v1",
                &k,
                true,
            );
            openrouter_enabled = true;
        }
    }

    // Verify local Strata reachability (non-blocking TCP probe).
    let strata_ok = std::net::TcpStream::connect_timeout(
        &"127.0.0.1:8080"
            .parse::<std::net::SocketAddr>()
            .expect("valid addr"),
        std::time::Duration::from_millis(400),
    )
    .is_ok();

    // Bind the workspace as active for the daemon + CLI.
    db.set_setting("workspace_dir", ws.to_string_lossy().as_ref());
    if let Some(n) = name.map(str::trim).filter(|s| !s.is_empty()) {
        db.set_setting("project_name", n);
    }
    let _ = refresh_context(&ws);

    Ok(json!({
        "ok": true,
        "workspace": ws.to_string_lossy(),
        "name": name.unwrap_or(""),
        "scratchpad": ws.join(".katana").to_string_lossy(),
        "repo_map_lines": map_lines,
        "openrouter": openrouter_enabled,
        "strata": strata_ok,
        "summary": format!(
            "project ready: {} | scratchpad seeded | repo map {map_lines} lines | openrouter {} | strata {}",
            ws.display(),
            if openrouter_enabled { "key stored" } else { "no key" },
            if strata_ok { "reachable :8080" } else { "NOT reachable :8080" },
        ),
    }))
}

/// JSON view for the UI (text + live token badge data).
pub fn context_json(ws: &Path) -> Value {
    let text = fs::read_to_string(context_path(ws)).unwrap_or_default();
    json!({
        "text": text,
        "chars": text.len(),
        "tokens": optimize::estimate_tokens(&text),
        "cap_tokens": CONTEXT_TOKEN_CAP,
        "path": context_path(ws).to_string_lossy(),
    })
}