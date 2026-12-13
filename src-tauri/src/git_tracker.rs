//! Step 7 — Git-backed file tracker & compact repo map.
//!
//! Keeps models grounded in exact workspace changes without reading whole
//! codebases: `git status/diff/log` when available, file-mtime + SHA-256 hash
//! tracking as fallback. Maintains `.katana/STATE.md` and `.katana/REPO_MAP.md`.

use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

/// Dirs never scanned (build artifacts + vendored deps + Katana scratchpad).
const SKIP_DIRS: &[&str] = &[
    ".git", "node_modules", "target", ".katana", "dist", "build", ".next", "venv", "__pycache__",
];
const SOURCE_EXTS: &[&str] = &[
    "rs", "ts", "tsx", "js", "jsx", "py", "go", "java", "c", "cpp", "h", "hpp",
];
/// Repo map budget: < 1,200 tokens ≈ < 4,800 chars.
const MAP_CHAR_BUDGET: usize = 4_600;

#[derive(Debug, Clone)]
pub struct TrackedFile {
    pub path: String,
    pub status: String,
    pub sha256_8: String,
    pub mtime: u64,
    pub size: u64,
}

#[derive(Debug, Clone, Default)]
pub struct WorkspaceState {
    pub is_git: bool,
    pub porcelain: String,
    pub diff_stat: String,
    pub log5: String,
    pub files: Vec<TrackedFile>,
    pub writes: Vec<String>,
}

fn run_git(ws: &Path, args: &[&str]) -> Option<String> {
    let out = std::process::Command::new("git")
        .args(args)
        .current_dir(ws)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).to_string())
}

/// Last commit one-liner ("", when not a repo / no commits).
pub fn head_line(ws: &Path) -> String {
    run_git(ws, &["log", "-1", "--oneline"])
        .unwrap_or_default()
        .trim()
        .to_string()
}

pub fn is_git_repo(ws: &Path) -> bool {
    run_git(ws, &["rev-parse", "--is-inside-work-tree"])
        .map(|s| s.trim().contains("true"))
        .unwrap_or(false)
}

fn sha256_8(path: &Path) -> String {
    let bytes = fs::read(path).unwrap_or_default();
    let mut h = Sha256::new();
    h.update(&bytes);
    let digest = h.finalize();
    digest.iter().take(4).fold(String::new(), |mut acc, b| {
        use std::fmt::Write;
        let _ = write!(acc, "{b:02x}");
        acc
    })
}

fn ignored_by_gitignore(ws: &Path, rel: &str) -> bool {
    let Ok(gi) = fs::read_to_string(ws.join(".gitignore")) else {
        return false;
    };
    gi.lines()
        .map(|l| l.trim().trim_end_matches('/'))
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .any(|pat| rel.split('/').any(|seg| seg == pat.trim_start_matches('*')))
}

/// Walk the workspace (skipping heavy/vendored dirs + .gitignore entries),
/// tracking mtime + SHA-256(8) for every regular file. Newest first, capped.
pub fn scan_files(ws: &Path, cap: usize) -> Vec<TrackedFile> {
    let mut out: Vec<TrackedFile> = Vec::new();
    let mut stack = vec![ws.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else { continue };
        for e in entries.flatten() {
            let p = e.path();
            let Ok(meta) = e.metadata() else { continue };
            let rel = p
                .strip_prefix(ws)
                .unwrap_or(p.as_path())
                .to_string_lossy()
                .replace('\\', "/");
            if meta.is_dir() {
                let name = p.file_name().unwrap_or_default().to_string_lossy().to_string();
                if SKIP_DIRS.contains(&name.as_str()) || ignored_by_gitignore(ws, &rel) {
                    continue;
                }
                stack.push(p);
            } else if meta.is_file() && meta.len() < 1_000_000 {
                let mtime = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
                out.push(TrackedFile {
                    path: rel,
                    status: "tracked".into(),
                    sha256_8: sha256_8(&p),
                    mtime,
                    size: meta.len(),
                });
            }
            if out.len() >= cap * 4 {
                break;
            }
        }
    }
    out.sort_by(|a, b| b.mtime.cmp(&a.mtime).then(a.path.cmp(&b.path)));
    out.truncate(cap);
    out
}

fn writes_log(ws: &Path) -> PathBuf {
    ws.join(".katana").join("writes.log")
}

/// Append a node/model → file attribution line (`.katana/writes.log`).
pub fn note_write(ws: &Path, node: &str, model: &str, path: &str) {
    let _ = fs::create_dir_all(ws.join(".katana"));
    use std::io::Write;
    if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(writes_log(ws)) {
        let _ = writeln!(f, "{} | {} ({}) -> {}", crate::context_engine::utc_hms(), node, model, path);
    }
}

/// Gather live state: git delta (porcelain / diff --stat / log -5) when the
/// workspace is a repo, otherwise mtime+hash fallback. Reads writes.log tail.
pub fn refresh_state(ws: &Path) -> WorkspaceState {
    let is_git = is_git_repo(ws);
    let mut st = WorkspaceState {
        is_git,
        porcelain: run_git(ws, &["status", "--porcelain"]).unwrap_or_default(),
        diff_stat: run_git(ws, &["diff", "--stat"]).unwrap_or_default(),
        log5: run_git(ws, &["log", "-n", "5", "--oneline"]).unwrap_or_default(),
        files: scan_files(ws, 200),
        writes: Vec::new(),
    };
    if let Ok(w) = fs::read_to_string(writes_log(ws)) {
        let all: Vec<String> = w.lines().map(String::from).collect();
        // keep the LAST 20 lines (most recent writes)
        let start = all.len().saturating_sub(20);
        st.writes = all[start..].to_vec();
    }
    st
}

/// Render `.katana/STATE.md` — auto workspace & git snapshot incl. which
/// node/model modified which file.
pub fn write_state_md(ws: &Path, st: &WorkspaceState) -> std::io::Result<()> {
    let _ = fs::create_dir_all(ws.join(".katana"));
    let mut md = String::from("# Workspace State (.katana/STATE.md)\n\n");
    md.push_str(&format!(
        "- git repo: {}\n- tracked files: {}\n- updated: {} UTC-ish\n",
        if st.is_git { "yes" } else { "no (mtime + SHA-256 fallback)" },
        st.files.len(),
        crate::context_engine::utc_hms()
    ));
    if st.is_git {
        md.push_str("\n## git status --porcelain\n```\n");
        md.push_str(&st.porcelain.trim());
        md.push_str("\n```\n\n## git diff --stat\n```\n");
        md.push_str(&st.diff_stat.trim());
        md.push_str("\n```\n\n## git log -n 5 --oneline\n```\n");
        md.push_str(&st.log5.trim());
        md.push_str("\n```\n");
    }
    md.push_str("\n## Tracked files (newest first, top 40)\n");
    md.push_str("| file | sha256(8) | size | mtime |\n|---|---|---|---|\n");
    for f in st.files.iter().take(40) {
        md.push_str(&format!("| {} | {} | {} | {} |\n", f.path, f.sha256_8, f.size, f.mtime));
    }
    if !st.writes.is_empty() {
        md.push_str("\n## Node writes (node/model → file)\n```\n");
        for w in &st.writes {
            md.push_str(w);
            md.push('\n');
        }
        md.push_str("```\n");
    }
    fs::write(ws.join(".katana").join("STATE.md"), md)
}

/// Convenience: refresh + write STATE.md in one call.
pub fn refresh_and_write_state(ws: &Path) {
    let st = refresh_state(ws);
    let _ = write_state_md(ws, &st);
}

/// JSON view for `GET /api/workspace/state`.
pub fn state_json(ws: &Path) -> Value {
    let st = refresh_state(ws);
    let plan = fs::read_to_string(ws.join(".katana").join("PLAN.md"))
        .unwrap_or_else(|_| "(no PLAN.md yet)".into());
    json!({
        "workspace": ws.to_string_lossy(),
        "is_git": st.is_git,
        "porcelain": st.porcelain.lines().collect::<Vec<_>>(),
        "diff_stat": st.diff_stat.lines().collect::<Vec<_>>(),
        "log5": st.log5.lines().collect::<Vec<_>>(),
        "tracked_files": st.files.len(),
        "files": st.files.iter().take(40).map(|f| json!({
            "path": f.path, "sha256_8": f.sha256_8, "size": f.size, "mtime": f.mtime
        })).collect::<Vec<_>>(),
        "node_writes": st.writes,
        "plan_md": plan.chars().take(2000).collect::<String>(),
        "offload": crate::context_engine::offload_stats(ws),
    })
}

/// `POST /api/workspace/checkpoint` — lightweight git commit when the workspace
/// is a repo; otherwise a tracked-file snapshot under `.katana/checkpoints/`.
pub fn checkpoint(ws: &Path) -> Result<String, String> {
    if is_git_repo(ws) {
        run_git(ws, &["add", "-A"]).ok_or("git add failed")?;
        match run_git(ws, &["commit", "-m", &format!("katana checkpoint {}", crate::context_engine::utc_hms())]) {
            Some(out) => Ok(format!("committed: {}", out.trim())),
            None => Ok("committed: no changes to record".into()),
        }
    } else {
        let dir = ws.join(".katana").join("checkpoints");
        let _ = fs::create_dir_all(&dir);
        let files = scan_files(ws, 200);
        let name = format!(
            "checkpoint_{}.md",
            crate::context_engine::utc_hms().replace(':', "")
        );
        let mut md = String::from("# Non-git checkpoint snapshot\n\n");
        for f in &files {
            md.push_str(&format!("- {} ({} sha256_8={} size={})\n", f.path, f.status, f.sha256_8, f.size));
        }
        fs::write(dir.join(&name), md).map_err(|e| e.to_string())?;
        Ok(format!("snapshot written: .katana/checkpoints/{name} ({} files)", files.len()))
    }
}

fn extract_signatures(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in text.lines() {
        let t = line.trim();
        let cand = if t.starts_with("pub fn")
            || t.starts_with("fn ")
            || t.starts_with("pub async fn")
            || t.starts_with("async fn")
            || t.starts_with("pub struct")
            || t.starts_with("struct ")
            || t.starts_with("pub enum")
            || t.starts_with("enum ")
            || t.starts_with("pub trait")
            || t.starts_with("trait ")
            || t.starts_with("export function")
            || t.starts_with("export const")
            || t.starts_with("export class")
            || t.starts_with("export interface")
            || t.starts_with("export default function")
            || t.starts_with("class ")
            || t.starts_with("interface ")
            || t.starts_with("def ")
            || t.starts_with("async def ")
        {
            Some(t)
        } else {
            None
        };
        if let Some(c) = cand {
            let sig: String = c.chars().take(110).collect();
            out.push(sig);
        }
        if out.len() >= 25 {
            break;
        }
    }
    out
}

/// Build `.katana/REPO_MAP.md` (unseeded = git-dirty seeds only).
pub fn build_repo_map(ws: &Path) -> usize {
    build_repo_map_seeded(ws, "")
}

/// Extract import/reference targets from a source file (rust `use`/`mod`,
/// js/ts `from`/`require`, python `import`/`from`).
fn import_targets(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in text.lines() {
        let t = line.trim();
        let mut cand: Option<String> = None;
        if let Some(rest) = t.strip_prefix("use ") {
            cand = Some(rest.to_string());
        } else if let Some(rest) = t.strip_prefix("mod ") {
            cand = Some(rest.trim_end_matches(';').to_string());
        } else if let Some(i) = t.find("from ") {
            cand = Some(t[i + 5..].trim().trim_end_matches(';').to_string());
        } else if let Some(i) = t.find("require(") {
            cand = Some(t[i + 8..].trim().trim_end_matches(')').trim_matches(|c| c == '\'' || c == '"').to_string());
        } else if t.starts_with("import ") {
            cand = Some(t[7..].trim().to_string());
        }
        if let Some(c) = cand {
            let c = c.trim().trim_matches(|ch| ch == '\'' || ch == '"' || ch == ';').to_string();
            if !c.is_empty() {
                out.push(c);
            }
        }
    }
    out
}

/// Resolve an import target to a scanned workspace file (best-effort stem match).
fn resolve_target(target: &str, files: &[&TrackedFile]) -> Option<String> {
    let t = target.to_lowercase();
    let t = t.split('.').next().unwrap_or(&t).to_string();
    files
        .iter()
        .find(|f| {
            // Last path segment's stem (e.g. "src/a.py" -> "a").
            let base = f
                .path
                .rsplit(|c: char| c == '/' || c == '\\')
                .next()
                .unwrap_or("");
            let stem = base.split('.').next().unwrap_or(base).to_lowercase();
            stem == t
        })
        .map(|f| f.path.clone())
}

/// Personalized PageRank: `iters` iterations, damping `d`, teleport uniform over seeds.
pub fn personalized_pagerank(
    n: usize,
    adj: &[Vec<usize>],
    seeds: &[usize],
    iters: usize,
    d: f64,
) -> Vec<f64> {
    if n == 0 {
        return Vec::new();
    }
    let mut v = vec![1.0 / n as f64; n];
    if !seeds.is_empty() {
        v = vec![0.0; n];
        for &s in seeds {
            if s < n {
                v[s] = 1.0;
            }
        }
        let sum: f64 = v.iter().sum();
        if sum > 0.0 {
            for x in v.iter_mut() {
                *x /= sum;
            }
        }
    }
    let mut r = v.clone();
    for _ in 0..iters {
        let mut next = vec![0.0f64; n];
        for u in 0..n {
            let outs = &adj[u];
            if outs.is_empty() {
                continue;
            }
            let share = r[u] / outs.len() as f64;
            for &w in outs {
                next[w] += share;
            }
        }
        for i in 0..n {
            next[i] = (1.0 - d) * v[i] + d * next[i];
        }
        let sum: f64 = next.iter().sum();
        if sum > 0.0 {
            for x in next.iter_mut() {
                *x /= sum;
            }
        }
        r = next;
    }
    r
}

/// Build `.katana/REPO_MAP.md` ranked by Personalized PageRank over the
/// import/reference graph. Seeds: git-dirty files + prompt-referenced files.
/// Packs top-ranked symbol blocks under the ~1,200-token budget.
pub fn build_repo_map_seeded(ws: &Path, task: &str) -> usize {
    let all = scan_files(ws, 160);
    let files: Vec<&TrackedFile> = all
        .iter()
        .filter(|f| SOURCE_EXTS.contains(&f.path.rsplit('.').next().unwrap_or("")))
        .collect();
    let idx_of: std::collections::HashMap<String, usize> = files
        .iter()
        .enumerate()
        .map(|(i, f)| (f.path.clone(), i))
        .collect();

    // Dependency graph: file -> resolved import targets.
    let mut adj: Vec<Vec<usize>> = vec![Vec::new(); files.len()];
    for (i, f) in files.iter().enumerate() {
        if let Ok(text) = fs::read_to_string(ws.join(&f.path)) {
            for t in import_targets(&text) {
                if let Some(target) = resolve_target(&t, &files) {
                    if let Some(&j) = idx_of.get(&target) {
                        // Undirected diffusion: relatedness flows both ways so the
                        // seed's neighborhood (importers AND imported) ranks high.
                        if j != i {
                            if !adj[i].contains(&j) {
                                adj[i].push(j);
                            }
                            if !adj[j].contains(&i) {
                                adj[j].push(i);
                            }
                        }
                    }
                }
            }
        }
    }

    // Seeds: git-dirty files + prompt-referenced files.
    let mut seeds: Vec<usize> = Vec::new();
    let st = refresh_state(ws);
    for line in st.porcelain.lines() {
        let p = line.trim().trim_start_matches(['!', '?', '.', ' ']).trim();
        if let Some(i) = idx_of.get(p) {
            seeds.push(*i);
        }
    }
    for tok in task
        .split(|c: char| c.is_whitespace() || (!c.is_alphanumeric() && c != '.' && c != '/' && c != '_'))
    {
        let tok = tok.trim().to_lowercase();
        if tok.len() < 3 {
            continue;
        }
        for (i, f) in files.iter().enumerate() {
            if f.path.to_lowercase().contains(&tok) && !seeds.contains(&i) {
                seeds.push(i);
            }
        }
    }

    let ranks = personalized_pagerank(files.len(), &adj, &seeds, 20, 0.85);
    let mut order: Vec<usize> = (0..files.len()).collect();
    // Rank desc, deterministic tie-break by path asc.
    order.sort_by(|a, b| {
        ranks[*b]
            .partial_cmp(&ranks[*a])
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| files[*a].path.cmp(&files[*b].path))
    });

    let mut md = String::from("# REPO_MAP.md — compact structural index (PageRank-ranked)\n\n");
    let mut used = md.len();
    for i in order {
        let f = files[i];
        let full = ws.join(&f.path);
        let Ok(text) = fs::read_to_string(&full) else { continue };
        let sigs = extract_signatures(&text);
        if sigs.is_empty() {
            continue;
        }
        let mut block = format!("### {} (ppr {:.4})\n", f.path, ranks[i]);
        for s in &sigs {
            block.push_str(&format!("- {s}\n"));
        }
        if used + block.len() > MAP_CHAR_BUDGET {
            continue;
        }
        md.push_str(&block);
        md.push('\n');
        used += block.len() + 1;
    }
    let _ = fs::create_dir_all(ws.join(".katana"));
    let _ = fs::write(ws.join(".katana").join("REPO_MAP.md"), &md);
    md.len()
}
/// Step 12: surgical SEARCH/REPLACE patching. Applies compact
/// `<<<<<<< SEARCH ... ======= ... >>>>>>> REPLACE` blocks emitted by DevSwarm
/// workers instead of full-file rewrites. Exact line match first, then a
/// trimmed-whitespace fallback. Err when a block cannot be located.
/// True when `text` is an edit patch (SEARCH/REPLACE blocks or a unified diff).
pub fn is_patch(text: &str) -> bool {
    text.contains("<<<<<<< SEARCH")
        || text
            .lines()
            .any(|l| l.trim_start().starts_with("@@ ") || l.trim() == "@@")
}

/// `(added, removed)` line counts for a patch — diff summaries in status/UI.
pub fn patch_stats(patch: &str) -> (usize, usize) {
    let mut added = 0usize;
    let mut removed = 0usize;
    if patch.contains("<<<<<<< SEARCH") {
        for b in parse_sr_blocks(&patch.replace("\r\n", "\n")) {
            let s: Vec<&str> = b.search.lines().collect();
            let r: Vec<&str> = b.replace.lines().collect();
            let mut pool: Vec<&str> = s.clone();
            let mut common = 0usize;
            for line in &r {
                if let Some(pos) = pool.iter().position(|x| x == line) {
                    pool.remove(pos);
                    common += 1;
                }
            }
            removed += s.len().saturating_sub(common);
            added += r.len().saturating_sub(common);
        }
        return (added, removed);
    }
    for l in patch.lines() {
        if l.starts_with('+') && !l.starts_with("+++") {
            added += 1;
        } else if l.starts_with('-') && !l.starts_with("---") {
            removed += 1;
        }
    }
    (added, removed)
}

struct SrBlock {
    search: String,
    replace: String,
}

/// Tolerant SEARCH/REPLACE parser (markers may carry trailing text).
fn parse_sr_blocks(patch: &str) -> Vec<SrBlock> {
    let lines: Vec<&str> = patch.lines().collect();
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < lines.len() {
        if lines[i].trim_start().starts_with("<<<<<<< SEARCH") {
            i += 1;
            let mut s: Vec<&str> = Vec::new();
            while i < lines.len() && lines[i].trim() != "=======" {
                s.push(lines[i]);
                i += 1;
            }
            i += 1;
            let mut r: Vec<&str> = Vec::new();
            while i < lines.len() && !lines[i].trim_start().starts_with(">>>>>>> REPLACE") {
                r.push(lines[i]);
                i += 1;
            }
            i += 1;
            out.push(SrBlock {
                search: s.join("\n"),
                replace: r.join("\n"),
            });
        } else {
            i += 1;
        }
    }
    out
}

fn leading_ws(s: &str) -> &str {
    let end = s
        .char_indices()
        .find(|(_, c)| !c.is_whitespace())
        .map(|(i, _)| i)
        .unwrap_or(s.len());
    &s[..end]
}

enum Fuzzy {
    None,
    One(usize),
    Many(usize),
}

/// Line-window match. `ignore_indent` compares trimmed lines and lets the
/// caller shift the replacement by the detected indentation delta (the same
/// escalation ladder Cline/aider-style appliers use, exact match always first).
fn fuzzy_window(out_lines: &[&str], search: &[&str], ignore_indent: bool) -> Fuzzy {
    if search.is_empty() || search.len() > out_lines.len() {
        return Fuzzy::None;
    }
    let norm = |s: &str| -> String {
        if ignore_indent {
            s.trim().to_string()
        } else {
            s.trim_end().to_string()
        }
    };
    let pat: Vec<String> = search.iter().map(|l| norm(l)).collect();
    let mut hits: Vec<usize> = Vec::new();
    for start in 0..=(out_lines.len() - search.len()) {
        if out_lines[start..start + search.len()]
            .iter()
            .zip(&pat)
            .all(|(a, p)| norm(a) == *p)
        {
            hits.push(start);
            if hits.len() > 1 {
                return Fuzzy::Many(hits.len());
            }
        }
    }
    match hits.first() {
        Some(&s) => Fuzzy::One(s),
        None => Fuzzy::None,
    }
}

fn splice_lines(orig: &str, start: usize, count: usize, replacement: &str, indent_delta: &str) -> String {
    let mut lines: Vec<String> = orig.lines().map(String::from).collect();
    let repl: Vec<String> = replacement
        .lines()
        .map(|l| {
            if l.trim().is_empty() || indent_delta.is_empty() {
                l.to_string()
            } else {
                format!("{indent_delta}{l}")
            }
        })
        .collect();
    lines.splice(start..start + count, repl);
    let mut out = lines.join("\n");
    if orig.ends_with('\n') {
        out.push('\n');
    }
    out
}

fn anchor_error(orig: &str, b: &SrBlock, ordinal: usize) -> String {
    let first = b
        .search
        .lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("")
        .trim();
    let mut nearest = String::new();
    for (i, line) in orig.lines().enumerate() {
        let t = line.trim();
        if !first.is_empty() && (t == first || t.contains(first)) {
            nearest = format!(" nearest match at line {}: '{}'.", i + 1, t);
            break;
        }
    }
    format!(
        "block {ordinal}: SEARCH text not found (first line: '{}').{nearest} \
         Copy the SEARCH lines exactly from the file contents provided with the ticket.",
        first.chars().take(80).collect::<String>()
    )
}

fn apply_one_block(orig: &str, b: &SrBlock, ordinal: usize) -> Result<String, String> {
    if b.search.trim().is_empty() {
        return Err(format!("block {ordinal}: empty SEARCH section"));
    }
    // 1) exact, unique occurrence (Cline semantics: 0 or >1 is a failure).
    match orig.matches(&b.search).count() {
        1 => return Ok(orig.replacen(&b.search, &b.replace, 1)),
        n if n > 1 => {
            return Err(format!(
                "block {ordinal}: SEARCH text occurs {n} times — include more surrounding \
                 lines so the anchor is unique"
            ))
        }
        _ => {}
    }
    let out_lines: Vec<&str> = orig.lines().collect();
    let search: Vec<&str> = b.search.lines().collect();
    // 2) trailing-whitespace-insensitive.
    match fuzzy_window(&out_lines, &search, false) {
        Fuzzy::One(start) => {
            return Ok(splice_lines(orig, start, search.len(), &b.replace, ""));
        }
        Fuzzy::Many(n) => {
            return Err(format!(
                "block {ordinal}: SEARCH text matches {n} places (whitespace-insensitive) \
                 — add surrounding lines"
            ))
        }
        Fuzzy::None => {}
    }
    // 3) indentation-insensitive, carrying the source indentation delta.
    match fuzzy_window(&out_lines, &search, true) {
        Fuzzy::One(start) => {
            let src = leading_ws(out_lines[start]);
            let dst = leading_ws(search[0]);
            let delta = if src.len() > dst.len() && src.starts_with(dst) {
                &src[dst.len()..]
            } else {
                ""
            };
            return Ok(splice_lines(orig, start, search.len(), &b.replace, delta));
        }
        Fuzzy::Many(n) => {
            return Err(format!(
                "block {ordinal}: SEARCH text matches {n} places — add surrounding lines"
            ))
        }
        Fuzzy::None => {}
    }
    Err(anchor_error(orig, b, ordinal))
}

/// Apply a unified diff (`@@ -a,b +c,d @@` with ` `/`-`/`+` body lines) by
/// matching each hunk's old-side context. Exact/whitespace-tolerant context
/// matching only — no blind offsets, so a stale patch cannot corrupt a file.
fn apply_unified(orig: &str, patch: &str) -> Result<String, String> {
    struct Hunk {
        old_start: usize,
        old: Vec<String>,
        new: Vec<String>,
    }
    let mut hunks: Vec<Hunk> = Vec::new();
    let mut cur: Option<Hunk> = None;
    for line in patch.lines() {
        if let Some(rest) = line.trim_start().strip_prefix("@@") {
            if let Some(h) = cur.take() {
                hunks.push(h);
            }
            let old_start = rest
                .split_whitespace()
                .find(|t| t.starts_with('-'))
                .and_then(|t| {
                    t.trim_start_matches('-')
                        .split(',')
                        .next()
                        .and_then(|n| n.parse::<usize>().ok())
                })
                .unwrap_or(0);
            cur = Some(Hunk {
                old_start,
                old: Vec::new(),
                new: Vec::new(),
            });
            continue;
        }
        let Some(h) = cur.as_mut() else { continue };
        if line.starts_with('\\') {
            continue; // "\ No newline at end of file"
        }
        match line.chars().next() {
            Some(' ') => {
                let body = line[1..].to_string();
                h.old.push(body.clone());
                h.new.push(body);
            }
            Some('-') => h.old.push(line[1..].to_string()),
            Some('+') => h.new.push(line[1..].to_string()),
            _ => {}
        }
    }
    if let Some(h) = cur.take() {
        hunks.push(h);
    }
    if hunks.is_empty() {
        return Err("unified diff contains no hunks".into());
    }

    let mut out: Vec<String> = orig.lines().map(String::from).collect();
    for (i, h) in hunks.iter().enumerate() {
        let pat: Vec<String> = h.old.iter().map(|l| l.trim_end().to_string()).collect();
        if pat.is_empty() {
            out.splice(0..0, h.new.iter().cloned());
            continue;
        }
        if pat.len() > out.len() {
            return Err(format!("hunk {}: file is shorter than the hunk", i + 1));
        }
        let hits: Vec<usize> = (0..=(out.len() - pat.len()))
            .filter(|&s| {
                out[s..s + pat.len()]
                    .iter()
                    .zip(&pat)
                    .all(|(a, b)| a.trim_end() == *b)
            })
            .collect();
        let start = match hits.len() {
            1 => hits[0],
            0 => {
                let cand = h
                    .old_start
                    .saturating_sub(1)
                    .min(out.len().saturating_sub(pat.len()));
                if out[cand..cand + pat.len()]
                    .iter()
                    .zip(&pat)
                    .all(|(a, b)| a.trim_end() == *b)
                {
                    cand
                } else {
                    return Err(format!(
                        "hunk {}: context not found — the file changed since the patch was made",
                        i + 1
                    ));
                }
            }
            n => {
                return Err(format!(
                    "hunk {}: context matches {n} locations — include more context lines",
                    i + 1
                ))
            }
        };
        out.splice(start..start + pat.len(), h.new.iter().cloned());
    }
    let mut joined = out.join("\n");
    if orig.ends_with('\n') {
        joined.push('\n');
    }
    Ok(joined)
}

/// Apply an edit patch to `original`, preserving its line-ending style.
/// Format: SEARCH/REPLACE blocks (preferred) or a unified diff.
pub fn apply_edit_patch(original: &str, patch: &str) -> Result<String, String> {
    let crlf = original.contains("\r\n");
    let orig_lf = original.replace("\r\n", "\n");
    let patch_lf = patch.replace("\r\n", "\n");
    let blocks = parse_sr_blocks(&patch_lf);
    let mut out = if !blocks.is_empty() {
        let mut cur = orig_lf.clone();
        for (i, b) in blocks.iter().enumerate() {
            cur = apply_one_block(&cur, b, i + 1)?;
        }
        cur
    } else if patch_lf.lines().any(|l| l.trim_start().starts_with("@@")) {
        apply_unified(&orig_lf, &patch_lf)?
    } else {
        return Err("no SEARCH/REPLACE blocks and no unified-diff hunks in patch".into());
    };
    // Keep the original trailing-newline convention (lines() drops it).
    if orig_lf.ends_with('\n') && !out.ends_with('\n') {
        out.push('\n');
    } else if !orig_lf.ends_with('\n') && out.ends_with('\n') {
        out.pop();
    }
    Ok(if crlf { out.replace('\n', "\r\n") } else { out })
}

/// Backwards-compatible entry point used by the pipeline write path.
pub fn apply_search_replace_blocks(original: &str, patch: &str) -> Result<String, String> {
    apply_edit_patch(original, patch)
}

/// Full SHA-256 hex of a file ("" when unreadable) — lease base hashes.
pub fn sha256_hex(path: &Path) -> String {
    use sha2::{Digest, Sha256};
    match fs::read(path) {
        Ok(bytes) => {
            let mut h = Sha256::new();
            h.update(&bytes);
            let d = h.finalize();
            d.iter().map(|b| format!("{b:02x}")).collect()
        }
        Err(_) => String::new(),
    }
}

/// Optimistic 3-way merge via `git merge-file`: base = content at lease
/// acquisition, ours = current disk, theirs = worker's new content.
/// Ok(merged) on clean merge; Err(conflict-marked output) on conflict.
pub fn merge_file_bytes(base: &[u8], ours: &[u8], theirs: &[u8]) -> Result<Vec<u8>, Vec<u8>> {
    let dir = std::env::temp_dir().join(format!(
        "katana-merge-{}",
        uuid::Uuid::new_v4()
    ));
    if fs::create_dir_all(&dir).is_err() {
        return Err(b"merge temp dir unavailable".to_vec());
    }
    let (b, o, t) = (
        dir.join("base"),
        dir.join("ours"),
        dir.join("theirs"),
    );
    let write = |p: &std::path::Path, c: &[u8]| -> std::io::Result<()> { fs::write(p, c) };
    if write(&b, base).is_err() || write(&o, ours).is_err() || write(&t, theirs).is_err() {
        let _ = fs::remove_dir_all(&dir);
        return Err(b"merge temp write failed".to_vec());
    }
    let out = std::process::Command::new("git")
        .args([
            "merge-file",
            "-p",
            "-L",
            "ours",
            "-L",
            "base",
            "-L",
            "theirs",
        ])
        .arg(&o)
        .arg(&b)
        .arg(&t)
        .output();
    let _ = fs::remove_dir_all(&dir);
    match out {
        Ok(o) if o.status.success() => Ok(o.stdout),
        Ok(o) => Err(o.stdout),
        Err(e) => Err(format!("git merge-file unavailable: {e}").into_bytes()),
    }
}

#[cfg(test)]
mod edit_patch_tests {
    use super::*;

    const BASE: &str = "alpha line 1\nKEEP_A=diff-test\nalpha line 3\n";

    fn sr(search: &str, replace: &str) -> String {
        format!("<<<<<<< SEARCH\n{search}\n=======\n{replace}\n>>>>>>> REPLACE\n")
    }

    #[test]
    fn applies_exact_block() {
        let out = apply_edit_patch(BASE, &sr("KEEP_A=diff-test", "KEEP_A=EDITED")).unwrap();
        assert_eq!(out, "alpha line 1\nKEEP_A=EDITED\nalpha line 3\n");
    }

    #[test]
    fn preserves_crlf_endings() {
        let base = "a\r\nKEEP_A=1\r\nc\r\n";
        let out = apply_edit_patch(base, &sr("KEEP_A=1", "KEEP_A=2")).unwrap();
        assert_eq!(out, "a\r\nKEEP_A=2\r\nc\r\n");
        assert!(!out.replace("\r\n", "").contains('\n'), "stray LF: {out:?}");
    }

    #[test]
    fn tolerates_trailing_whitespace_in_anchor() {
        // The anchor spans lines and the file has trailing spaces the model did
        // not reproduce — the whitespace-insensitive ladder must still apply it.
        let base = "x\nKEEP_A=1   \ny\n";
        let out = apply_edit_patch(base, &sr("x\nKEEP_A=1\ny", "x\nKEEP_A=2\ny")).unwrap();
        assert_eq!(out, "x\nKEEP_A=2\ny\n");
    }

    #[test]
    fn literal_substring_replacement_keeps_surrounding_text() {
        // Same semantics as Cline: a SEARCH string replaces exactly that text.
        let base = "x\nKEEP_A=1   \ny\n";
        let out = apply_edit_patch(base, &sr("KEEP_A=1", "KEEP_A=2")).unwrap();
        assert_eq!(out, "x\nKEEP_A=2   \ny\n");
    }

    #[test]
    fn shifts_replacement_by_source_indent() {
        let base = "fn f() {\n    let a = 1;\n}\n";
        let out = apply_edit_patch(base, &sr("let a = 1;", "let a = 2;")).unwrap();
        assert_eq!(out, "fn f() {\n    let a = 2;\n}\n");
    }

    #[test]
    fn refuses_ambiguous_anchor() {
        let base = "dup\nmid\ndup\n";
        let err = apply_edit_patch(base, &sr("dup", "x")).unwrap_err();
        assert!(err.contains("occurs 2 times"), "{err}");
    }

    #[test]
    fn reports_missing_anchor() {
        let base = "one\ntwo\nKEEP_A=1\n";
        let err = apply_edit_patch(base, &sr("KEEP_A=999", "x")).unwrap_err();
        assert!(err.contains("not found"), "{err}");
        assert!(err.contains("KEEP_A=999"), "{err}");
    }

    #[test]
    fn applies_multiple_blocks_in_one_patch() {
        let patch = format!(
            "{}{}",
            sr("KEEP_A=diff-test", "KEEP_A=2"),
            sr("alpha line 3", "alpha line 3 edited")
        );
        let out = apply_edit_patch(BASE, &patch).unwrap();
        assert_eq!(out, "alpha line 1\nKEEP_A=2\nalpha line 3 edited\n");
    }

    #[test]
    fn applies_unified_diff_hunk() {
        let patch =
            "@@ -1,3 +1,3 @@\n alpha line 1\n-KEEP_A=diff-test\n+KEEP_A=UNI\n alpha line 3\n";
        let out = apply_edit_patch(BASE, patch).unwrap();
        assert_eq!(out, "alpha line 1\nKEEP_A=UNI\nalpha line 3\n");
    }

    #[test]
    fn detection_and_stats() {
        let p = sr("a\nb", "a\nc");
        assert!(is_patch(&p));
        assert_eq!(patch_stats(&p), (1, 1));
        assert!(!is_patch("just a plain file\n"));
        let ud = "@@ -1,1 +1,1 @@\n-a\n+b\n";
        assert_eq!(patch_stats(ud), (1, 1));
    }
}
