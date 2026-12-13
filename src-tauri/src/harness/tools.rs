//! Native workspace file tools backing the OpenAI `tools` array (audit Step 4).
//!
//! Fixed-order schemas: `read_file`, `write_file`, `edit_file`, `list_files`,
//! `glob_files`, `grep_files`. Every path is resolved through [`PathJail`]
//! before touching the filesystem; reads/writes participate in the shared
//! [`WorkspaceLedger`] (jcode-style stale-read invalidation); mutations use
//! atomic temp-file writes (`tempfile`) with post-write verification and emit
//! a complete [`FileDiffPayload`] for side-by-side diff telemetry.
//!
//! Matching delegates to the vendored `harness-write::apply_edit` (CRLF-
//! normalized exact match -> fuzzy candidates -> match locations with
//! structured `OLD_STRING_NOT_FOUND` / `OLD_STRING_NOT_UNIQUE` recovery),
//! reading delegates to `harness-read`, discovery to `harness-glob` /
//! `harness-grep` / the `ignore` walker.

use harness_core::{format_tool_error, PermissionPolicy, ToolError, ToolErrorCode};
use harness_write::{apply_edit, EditSpec};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::harness::ledger::{ReadStamp, WorkspaceLedger};
use crate::harness::path::{Jailed, PathJail};

/// Unified diff in `--- / +++ / @@` form (mirrors the vendored
/// `harness-write::diff::unified_diff` output; that struct isn't re-exported,
/// so we reproduce it on the shared `similar` crate).
fn unified_diff_str(old_path: &str, new_path: &str, old: &str, new: &str) -> String {
    use similar::{ChangeTag, TextDiff};
    let diff = TextDiff::from_lines(old, new);
    let mut out = String::new();
    out.push_str(&format!("--- {old_path}\n+++ {new_path}\n"));
    for (idx, group) in diff.grouped_ops(3).iter().enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        let first = &group[0];
        let last = &group[group.len() - 1];
        out.push_str(&format!(
            "@@ -{},{} +{},{} @@\n",
            first.old_range().start + 1,
            last.old_range().end - first.old_range().start,
            first.new_range().start + 1,
            last.new_range().end - first.new_range().start
        ));
        for op in group {
            for change in diff.iter_changes(op) {
                let sign = match change.tag() {
                    ChangeTag::Equal => ' ',
                    ChangeTag::Delete => '-',
                    ChangeTag::Insert => '+',
                };
                out.push(sign);
                out.push_str(change.value());
                if !out.ends_with('\n') {
                    out.push('\n');
                }
            }
        }
    }
    out
}

/// Default `read_file` page size (lines).
pub const READ_LINE_LIMIT: usize = 400;
/// Cap on `list_files` entries.
pub const LIST_MAX: usize = 500;
/// Cap on `grep_files` content-mode matches.
pub const GREP_MAX_MATCHES: usize = 200;
/// Cap on `glob_files` returned paths.
pub const GLOB_HEAD_LIMIT: usize = 500;
/// Directories never walked by discovery tools.
const SKIP_DIRS: [&str; 4] = [".git", ".katana", "node_modules", "target"];
/// Windows `PermissionDenied` retry budget for atomic writes.
const WRITE_RETRIES: u32 = 5;

/// Complete mutation payload emitted as a `FileDiff` event.
#[derive(Clone, Debug)]
pub struct FileDiffPayload {
    /// Workspace-relative path.
    pub path: String,
    /// True when the file did not exist before this call.
    pub is_new_file: bool,
    /// Full original content ("" for new files).
    pub before_content: String,
    /// Full new content.
    pub after_content: String,
    /// Standard unified diff (`--- / +++ / @@ hunks`).
    pub unified_diff: String,
}

/// Per-call tool context: jail + ledger + write scope.
pub struct ToolContext<'a> {
    pub jail: &'a PathJail,
    pub ledger: &'a WorkspaceLedger,
    /// Write scope for `write_file` / `edit_file`: `None` allows the whole
    /// workspace; `Some(list)` allows only these workspace-relative paths or
    /// directory prefixes (checked before any directory creation).
    pub allowed: Option<&'a [String]>,
}

/// Outcome of one tool call: model-facing text + optional diff event.
pub struct ToolOutcome {
    pub ok: bool,
    pub output: String,
    pub file_diff: Option<FileDiffPayload>,
}

/// Verbatim (`\\?\`) form of the jail root, so the vendored harness-*
/// workspace fence (which canonicalizes with the std `\\?\` prefix) matches
/// our dunce-canonicalized jail instead of rejecting every path.
fn vendor_root(root: &std::path::Path) -> String {
    let s = root.to_string_lossy().to_string();
    #[cfg(windows)]
    {
        if s.starts_with("\\\\?\\") {
            s
        } else if s.starts_with("\\\\") {
            format!("\\\\?\\UNC\\{}", &s[2..])
        } else {
            format!("\\\\?\\{s}")
        }
    }
    #[cfg(not(windows))]
    {
        s
    }
}

fn err_out(err: ToolError) -> ToolOutcome {
    ToolOutcome {
        ok: false,
        output: format_tool_error(&err),
        file_diff: None,
    }
}

/// Accept tool arguments as either a JSON object or a JSON-encoded string;
/// malformed input yields a structured `INVALID_ARGUMENTS` error instead of
/// a silent `{}` (audit H8).
pub fn parse_args(args: &Value) -> Result<Value, ToolError> {
    match args {
        Value::Object(_) => Ok(args.clone()),
        Value::String(s) => serde_json::from_str(s.trim()).map_err(|e| {
            ToolError::new(
                ToolErrorCode::InvalidParam,
                format!("INVALID_ARGUMENTS: tool arguments are not valid JSON: {e}"),
            )
        }),
        other => Err(ToolError::new(
            ToolErrorCode::InvalidParam,
            format!("INVALID_ARGUMENTS: expected a JSON object of arguments, got {}", other_type_name(other)),
        )),
    }
}

fn other_type_name(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "a boolean",
        Value::Number(_) => "a number",
        Value::String(_) => "a string",
        Value::Array(_) => "an array",
        _ => "an object",
    }
}

/// Scope check: exact path or directory-prefix match, case-folded on
/// Windows/macOS. Enforced BEFORE any directory creation (audit H6).
fn in_scope(allowed: Option<&[String]>, rel: &str) -> bool {
    match allowed {
        None => true,
        Some(list) => {
            let fold = |s: &str| {
                if cfg!(any(windows, target_os = "macos")) {
                    s.to_lowercase()
                } else {
                    s.to_string()
                }
            };
            let target = fold(rel.trim_matches('/'));
            list.iter().any(|a| {
                let a = fold(a.trim_matches('/'));
                target == a || target.starts_with(&format!("{a}/"))
            })
        }
    }
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

fn stamp_of(content: &str) -> ReadStamp {
    ReadStamp {
        sha256: sha256_hex(content.as_bytes()),
        len: content.len() as u64,
    }
}

/// Restore the file's original dominant line ending after `apply_edit`
/// normalized everything to LF (audit M1: never silently flip CRLF files).
fn restore_line_endings(original: &str, result: &str) -> String {
    let crlf = original.matches("\r\n").count();
    let lf = original.matches('\n').count();
    if crlf > 0 && crlf * 2 >= lf {
        result.replace("\r\n", "\n").replace('\n', "\r\n")
    } else {
        result.to_string()
    }
}

/// Atomic write: temp file in the same directory -> `sync_all` -> `persist`,
/// with a Windows `PermissionDenied` retry budget (AV/indexer locks) and
/// post-write byte-count verification (audit H6: no silent write failures).
async fn atomic_write(path: &std::path::Path, content: &str) -> Result<(), ToolError> {
    let parent = path
        .parent()
        .ok_or_else(|| ToolError::new(ToolErrorCode::IoError, "invalid target path"))?;
    let mut last_err = String::new();
    for attempt in 0..WRITE_RETRIES {
        let res = (|| -> std::io::Result<()> {
            let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
            use std::io::Write;
            tmp.write_all(content.as_bytes())?;
            tmp.as_file().sync_all()?;
            tmp.persist(path)?;
            Ok(())
        })();
        match res {
            Ok(()) => {
                // Post-write verification: byte count must match.
                match tokio::fs::metadata(path).await {
                    Ok(m) if m.len() == content.len() as u64 => return Ok(()),
                    Ok(m) => last_err = format!(
                        "post-write verification failed: {} bytes on disk, expected {}",
                        m.len(),
                        content.len()
                    ),
                    Err(e) => last_err = e.to_string(),
                }
            }
            Err(e) => last_err = e.to_string(),
        }
        let transient = last_err.contains("Access is denied")
            || last_err.contains("resource busy")
            || last_err.contains("being used by another process");
        if !transient {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50 * (attempt + 1) as u64)).await;
    }
    Err(ToolError::new(
        ToolErrorCode::IoError,
        format!("failed to write {}: {last_err}", path.display()),
    ))
}

/// Read gate for overwrites/edits: the agent must hold a fresh read stamp.
fn read_gate(
    ledger: &WorkspaceLedger,
    agent: &str,
    key: &str,
    rel: &str,
    current: &ReadStamp,
) -> Result<(), ToolError> {
    match ledger.last_read(agent, key) {
        None => Err(ToolError::new(
            ToolErrorCode::NotReadThisSession,
            format!(
                "FILE_NOT_READ: you must call read_file(\"{rel}\") before mutating this file, so your edit is anchored to its exact current content."
            ),
        )),
        Some(stamp) if stamp.sha256 != current.sha256 => Err(ToolError::new(
            ToolErrorCode::StaleRead,
            format!(
                "STALE_READ: {rel} changed on disk since you last read it (another worker edited it). Call read_file(\"{rel}\") again before editing."
            ),
        )),
        Some(_) => Ok(()),
    }
}

// ---- read_file ----

/// Read a workspace file with line numbers via `harness-read`, capped at
/// [`READ_LINE_LIMIT`] lines with a continuation hint, recording a fresh
/// `ReadStamp` in the shared ledger for the calling agent.
pub async fn read_file(ctx: &ToolContext<'_>, agent: &str, args: &Value) -> ToolOutcome {
    let args = match parse_args(args) {
        Ok(a) => a,
        Err(e) => return err_out(e),
    };
    let path = args.get("path").and_then(Value::as_str).unwrap_or("");
    let offset = args.get("offset").and_then(Value::as_u64).or_else(|| {
        args.get("start_line")
            .and_then(Value::as_u64)
            .map(|n| n.saturating_sub(1))
    });
    let j = match resolve_or_err(ctx, path) {
        Ok(j) => j,
        Err(e) => return err_out(e),
    };
    let mut session = harness_read::ReadSessionConfig::new(
        vendor_root(ctx.jail.root()),
        PermissionPolicy::new(vec![vendor_root(ctx.jail.root())]),
    );
    session.default_limit = Some(READ_LINE_LIMIT);
    let mut params = json!({ "path": j.rel });
    if let Some(o) = offset {
        params["offset"] = json!(o);
    }
    if let Some(l) = args.get("limit").and_then(Value::as_u64) {
        params["limit"] = json!(l.min(READ_LINE_LIMIT as u64));
    }
    match harness_read::read(params, &session).await {
        harness_read::ReadResult::Text(t) => {
            ctx.ledger.record_read(
                agent,
                &j.key,
                ReadStamp {
                    sha256: t.meta.sha256.clone(),
                    len: t.meta.size_bytes,
                },
            );
            let mut out = t.output;
            if t.meta.more {
                let next = t.meta.offset + t.meta.returned_lines + 1;
                out.push_str(&format!(
                    "\n\n[truncated: {n} more lines — call read_file(\"{p}\") with offset: {next} to continue]",
                    n = t.meta.total_lines.saturating_sub(next.saturating_sub(1)),
                    p = j.rel
                ));
            }
            ToolOutcome {
                ok: true,
                output: out,
                file_diff: None,
            }
        }
        harness_read::ReadResult::Directory(d) => ToolOutcome {
            ok: true,
            output: d.output,
            file_diff: None,
        },
        harness_read::ReadResult::Attachment(a) => ToolOutcome {
            ok: true,
            output: a.output,
            file_diff: None,
        },
        harness_read::ReadResult::Error(e) => err_out(e.error),
    }
}

// ---- list_files ----

/// `.gitignore`-aware workspace listing (capped at [`LIST_MAX`]).
pub async fn list_files(ctx: &ToolContext<'_>, args: &Value) -> ToolOutcome {
    let _ = parse_args(args);
    let root = ctx.jail.root();
    let mut entries: Vec<String> = Vec::new();
    let mut builder = ignore::WalkBuilder::new(root);
    builder
        .hidden(false)
        .git_ignore(true)
        .git_global(false)
        .git_exclude(false)
        .follow_links(false)
        .filter_entry(|e| {
            let n = e.file_name().to_string_lossy().to_string();
            ![".git", ".katana"].contains(&n.as_str())
        });
    // `Walk` borrows from the builder, so the builder must outlive iteration.
    let walker = builder.build();
    for entry in walker.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if SKIP_DIRS.contains(&name.as_str()) {
            continue;
        }
        let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
        if entry.path() == root {
            continue;
        }
        let rel = match entry.path().strip_prefix(root) {
            Ok(r) => r.to_string_lossy().replace('\\', "/"),
            Err(_) => continue,
        };
        entries.push(if is_dir { format!("{rel}/") } else { rel });
    }
    entries.sort();
    let total = entries.len();
    entries.truncate(LIST_MAX);
    let mut out = entries.join("\n");
    if total > entries.len() {
        out.push_str(&format!(
            "\n\n[truncated: {n} more entries — list is capped at {LIST_MAX}]",
            n = total - LIST_MAX
        ));
    }
    if out.is_empty() {
        out = "(workspace is empty)".to_string();
    }
    ToolOutcome {
        ok: true,
        output: out,
        file_diff: None,
    }
}

// ---- write_file ----

/// Create or overwrite a workspace file. Scope is checked BEFORE directory
/// creation; existing files require a fresh read stamp (FILE_NOT_READ /
/// STALE_READ); new files are created with `is_new_file: true` and empty
/// before-content. Writes are atomic with post-write verification.
pub async fn write_file(ctx: &ToolContext<'_>, agent: &str, args: &Value) -> ToolOutcome {
    let args = match parse_args(args) {
        Ok(a) => a,
        Err(e) => return err_out(e),
    };
    let path = args.get("path").and_then(Value::as_str).unwrap_or("");
    let content = match args.get("content").and_then(Value::as_str) {
        Some(c) => c,
        None => {
            return err_out(ToolError::new(
                ToolErrorCode::InvalidParam,
                "INVALID_ARGUMENTS: write_file requires `path` and `content`.",
            ))
        }
    };
    let j = match resolve_or_err(ctx, path) {
        Ok(j) => j,
        Err(e) => return err_out(e),
    };
    if !in_scope(ctx.allowed, &j.rel) {
        return err_out(ToolError::new(
            ToolErrorCode::OutsideWorkspace,
            format!("PATH_REJECTED: `{}` is outside this task's allowed file scope.", j.rel),
        ));
    }
    // Bind the Arc before locking: the MutexGuard borrows it.
    let lock = ctx.ledger.file_lock(&j.key);
    let _lock = lock.lock().await;
    // Existing file -> read-before-overwrite gate.
    let before = if j.exists {
        match tokio::fs::read_to_string(&j.abs).await {
            Ok(c) => c,
            Err(e) => {
                return err_out(ToolError::new(
                    ToolErrorCode::IoError,
                    format!("failed to read {}: {e}", j.rel),
                ))
            }
        }
    } else {
        String::new()
    };
    if j.exists {
        if let Err(e) = read_gate(ctx.ledger, agent, &j.key, &j.rel, &stamp_of(&before)) {
            return err_out(e);
        }
    }
    // Scope already checked -> safe to create parent directories.
    if let Some(parent) = j.abs.parent() {
        if let Err(e) = tokio::fs::create_dir_all(parent).await {
            return err_out(ToolError::new(
                ToolErrorCode::IoError,
                format!("failed to create directories for {}: {e}", j.rel),
            ));
        }
    }
    if let Err(e) = atomic_write(&j.abs, content).await {
        return err_out(e);
    }
    let is_new = !j.exists;
    ctx.ledger.on_write(agent, &j.key, stamp_of(content));
    let diff = unified_diff_str(&j.rel, &j.rel, &before, content);
    ToolOutcome {
        ok: true,
        output: format!(
            "Wrote {} ({} bytes{}).",
            j.rel,
            content.len(),
            if is_new { ", new file" } else { "" }
        ),
        file_diff: Some(FileDiffPayload {
            path: j.rel.clone(),
            is_new_file: is_new,
            before_content: before.clone(),
            after_content: content.to_string(),
            unified_diff: diff,
        }),
    }
}

// ---- edit_file ----

/// SEARCH/REPLACE edit backed by the vendored `harness-write` matching
/// engine: fresh-read gate (FILE_NOT_READ / STALE_READ), exact match with
/// CRLF normalization, `OLD_STRING_NOT_UNIQUE` with match locations,
/// `OLD_STRING_NOT_FOUND` with fuzzy candidates, atomic write + `FileDiff`.
pub async fn edit_file(ctx: &ToolContext<'_>, agent: &str, args: &Value) -> ToolOutcome {
    let args = match parse_args(args) {
        Ok(a) => a,
        Err(e) => return err_out(e),
    };
    let path = args.get("path").and_then(Value::as_str).unwrap_or("");
    let old_string = match args.get("old_string").and_then(Value::as_str) {
        Some(s) => s,
        None => {
            return err_out(ToolError::new(
                ToolErrorCode::InvalidParam,
                "INVALID_ARGUMENTS: edit_file requires `path`, `old_string` and `new_string`.",
            ))
        }
    };
    let new_string = match args.get("new_string").and_then(Value::as_str) {
        Some(s) => s,
        None => {
            return err_out(ToolError::new(
                ToolErrorCode::InvalidParam,
                "INVALID_ARGUMENTS: edit_file requires `path`, `old_string` and `new_string`.",
            ))
        }
    };
    let j = match resolve_or_err(ctx, path) {
        Ok(j) => j,
        Err(e) => return err_out(e),
    };
    if !in_scope(ctx.allowed, &j.rel) {
        return err_out(ToolError::new(
            ToolErrorCode::OutsideWorkspace,
            format!("PATH_REJECTED: `{}` is outside this task's allowed file scope.", j.rel),
        ));
    }
    if !j.exists {
        return err_out(ToolError::new(
            ToolErrorCode::NotFound,
            format!(
                "NOT_FOUND: `{}` does not exist. Use write_file to create it.",
                j.rel
            ),
        ));
    }
    // Bind the Arc before locking: the MutexGuard borrows it.
    let lock = ctx.ledger.file_lock(&j.key);
    let _lock = lock.lock().await;
    let before = match tokio::fs::read_to_string(&j.abs).await {
        Ok(c) => c,
        Err(e) => {
            return err_out(ToolError::new(
                ToolErrorCode::IoError,
                format!("failed to read {}: {e}", j.rel),
            ))
        }
    };
    if let Err(e) = read_gate(ctx.ledger, agent, &j.key, &j.rel, &stamp_of(&before)) {
        return err_out(e);
    }
    let spec = EditSpec {
        old_string: old_string.to_string(),
        new_string: new_string.to_string(),
        replace_all: args.get("replace_all").and_then(Value::as_bool),
        ignore_whitespace: args.get("ignore_whitespace").and_then(Value::as_bool),
    };
    let applied = match apply_edit(&before, &spec) {
        Ok(a) => a,
        Err(e) => {
            // Surface structured recovery payload (candidates / locations)
            // alongside the formatted error so the model can self-correct.
            let mut out = format_tool_error(&e);
            if let Some(meta) = &e.meta {
                if let Some(count) = meta.get("match_count").and_then(Value::as_u64) {
                    let lines: Vec<u64> = meta
                        .get("locations")
                        .and_then(Value::as_array)
                        .map(|arr| {
                            arr.iter()
                                .filter_map(|l| l.get("line").and_then(Value::as_u64))
                                .collect()
                        })
                        .unwrap_or_default();
                    out.push_str(&format!(
                        "\n[match_lines: {:?} — set replace_all: true to replace all {count}]",
                        lines
                    ));
                }
            }
            return ToolOutcome {
                ok: false,
                output: out,
                file_diff: None,
            };
        }
    };
    let after = restore_line_endings(&before, &applied.content);
    if let Err(e) = atomic_write(&j.abs, &after).await {
        return err_out(e);
    }
    ctx.ledger.on_write(agent, &j.key, stamp_of(&after));
    let diff = unified_diff_str(&j.rel, &j.rel, &before, &after);
    ToolOutcome {
        ok: true,
        output: format!(
            "Edited {} ({} replacement(s), {} -> {} bytes).",
            j.rel,
            applied.replacements,
            before.len(),
            after.len()
        ),
        file_diff: Some(FileDiffPayload {
            path: j.rel.clone(),
            is_new_file: false,
            before_content: before.clone(),
            after_content: after.clone(),
            unified_diff: diff,
        }),
    }
}

// ---- glob_files / grep_files ----

/// Glob discovery via the vendored `harness-glob` (gitignore-aware engine,
/// bash-glob semantics, capped at [`GLOB_HEAD_LIMIT`] paths).
pub async fn glob_files(ctx: &ToolContext<'_>, args: &Value) -> ToolOutcome {
    let args = match parse_args(args) {
        Ok(a) => a,
        Err(e) => return err_out(e),
    };
    let pattern = match args.get("pattern").and_then(Value::as_str) {
        Some(p) => p,
        None => {
            return err_out(ToolError::new(
                ToolErrorCode::InvalidParam,
                "INVALID_ARGUMENTS: glob_files requires `pattern`.",
            ))
        }
    };
    let mut session = harness_glob::GlobSessionConfig::new(
        vendor_root(ctx.jail.root()),
        PermissionPolicy::new(vec![vendor_root(ctx.jail.root())]),
    );
    session.default_head_limit = Some(GLOB_HEAD_LIMIT);
    match harness_glob::glob(
        json!({ "pattern": pattern, "head_limit": GLOB_HEAD_LIMIT }),
        &session,
    )
    .await
    {
        harness_glob::GlobResult::Paths(p) => ToolOutcome {
            ok: true,
            output: p.output,
            file_diff: None,
        },
        harness_glob::GlobResult::Error(e) => err_out(e.error),
    }
}

/// Content search via the vendored `harness-grep` (ripgrep engine, capped at
/// [`GREP_MAX_MATCHES`] content lines).
pub async fn grep_files(ctx: &ToolContext<'_>, args: &Value) -> ToolOutcome {
    let args = match parse_args(args) {
        Ok(a) => a,
        Err(e) => return err_out(e),
    };
    let pattern = match args.get("pattern").and_then(Value::as_str) {
        Some(p) => p,
        None => {
            return err_out(ToolError::new(
                ToolErrorCode::InvalidParam,
                "INVALID_ARGUMENTS: grep_files requires `pattern`.",
            ))
        }
    };
    let mut params = json!({
        "pattern": pattern,
        "output_mode": args
            .get("output_mode")
            .and_then(Value::as_str)
            .unwrap_or("content"),
        "head_limit": GREP_MAX_MATCHES,
    });
    if let Some(g) = args.get("glob").and_then(Value::as_str) {
        params["glob"] = json!(g);
    }
    if let Some(ci) = args.get("case_insensitive").and_then(Value::as_bool) {
        params["case_insensitive"] = json!(ci);
    }
    let mut session = harness_grep::GrepSessionConfig::new(
        vendor_root(ctx.jail.root()),
        PermissionPolicy::new(vec![vendor_root(ctx.jail.root())]),
    );
    session.default_head_limit = Some(GREP_MAX_MATCHES);
    let result = harness_grep::grep(params, &session).await;
    match result {
        harness_grep::GrepResult::Content(c) => ToolOutcome {
            ok: true,
            output: c.output,
            file_diff: None,
        },
        harness_grep::GrepResult::FilesWithMatches(f) => ToolOutcome {
            ok: true,
            output: f.output,
            file_diff: None,
        },
        harness_grep::GrepResult::Count(c) => ToolOutcome {
            ok: true,
            output: c.output,
            file_diff: None,
        },
        harness_grep::GrepResult::Error(e) => err_out(e.error),
    }
}

// ---- OpenAI tool schemas (fixed order = stable KV-cache prefix) ----

/// Fixed-order OpenAI function-tool schemas. Order is part of the KV-cache
/// contract across multi-turn tool loops: never reorder.
pub fn tool_schemas() -> Value {
    json!([
        {
            "type": "function",
            "function": {
                "name": "read_file",
                "description": "Read a workspace file (line-numbered, max 400 lines per call). Required before edit_file or overwriting an existing file with write_file.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string", "description": "Workspace-relative file path." },
                        "offset": { "type": "integer", "description": "0-based line offset to resume from (see truncation hint)." },
                        "limit": { "type": "integer", "description": "Max lines to return (default 400)." }
                    },
                    "required": ["path"]
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "write_file",
                "description": "Create a new file or fully overwrite an existing one (parent directories created automatically). Overwriting an existing file requires reading it first.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string", "description": "Workspace-relative file path." },
                        "content": { "type": "string", "description": "Complete new file content." }
                    },
                    "required": ["path", "content"]
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "edit_file",
                "description": "Apply an exact SEARCH/REPLACE edit to an existing file. old_string must match exactly one location unless replace_all is true. Requires read_file first.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string", "description": "Workspace-relative file path." },
                        "old_string": { "type": "string", "description": "Exact text to find (copy verbatim from a recent read_file)." },
                        "new_string": { "type": "string", "description": "Replacement text." },
                        "replace_all": { "type": "boolean", "description": "Replace every occurrence instead of requiring uniqueness." },
                        "ignore_whitespace": { "type": "boolean", "description": "Match ignoring per-line leading/trailing whitespace." }
                    },
                    "required": ["path", "old_string", "new_string"]
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "list_files",
                "description": "List workspace files (.gitignore-aware, capped at 500 entries).",
                "parameters": { "type": "object", "properties": {} }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "glob_files",
                "description": "Find files matching a glob pattern (e.g. \"src/**/*.rs\"), gitignore-aware, max 500 paths.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "pattern": { "type": "string", "description": "Glob pattern relative to the workspace root." }
                    },
                    "required": ["pattern"]
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "grep_files",
                "description": "Search file contents with a regex (ripgrep engine, gitignore-aware, max 200 content lines).",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "pattern": { "type": "string", "description": "Regular expression to search for." },
                        "glob": { "type": "string", "description": "Optional file filter glob, e.g. \"*.rs\"." },
                        "output_mode": { "type": "string", "enum": ["content", "files_with_matches", "count"], "description": "Output mode (default content)." },
                        "case_insensitive": { "type": "boolean", "description": "Case-insensitive matching." }
                    },
                    "required": ["pattern"]
                }
            }
        }
    ])
}

/// Tool names in fixed registration order.
pub const TOOL_NAMES: [&str; 6] = [
    "read_file",
    "write_file",
    "edit_file",
    "list_files",
    "glob_files",
    "grep_files",
];

/// Dispatch one tool call. `agent` identifies the calling worker for the
/// read ledger; mutation tools enforce scope + read gates and return a
/// `file_diff` payload on success.
pub async fn dispatch(
    ctx: &ToolContext<'_>,
    agent: &str,
    name: &str,
    args: Value,
) -> ToolOutcome {
    match name {
        "read_file" => read_file(ctx, agent, &args).await,
        "write_file" => write_file(ctx, agent, &args).await,
        "edit_file" => edit_file(ctx, agent, &args).await,
        "list_files" => list_files(ctx, &args).await,
        "glob_files" => glob_files(ctx, &args).await,
        "grep_files" => grep_files(ctx, &args).await,
        other => err_out(ToolError::new(
            ToolErrorCode::InvalidParam,
            format!("INVALID_PARAM: unknown tool `{other}`."),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture {
        jail: PathJail,
        ledger: WorkspaceLedger,
        dir: std::path::PathBuf,
    }

    impl Fixture {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!(
                "katana-tools-test-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            Self {
                jail: PathJail::new(&dir).unwrap(),
                ledger: WorkspaceLedger::default(),
                dir,
            }
        }
        fn ctx<'a>(&'a self, allowed: Option<&'a [String]>) -> ToolContext<'a> {
            ToolContext {
                jail: &self.jail,
                ledger: &self.ledger,
                allowed,
            }
        }
        fn write_raw(&self, rel: &str, content: &str) {
            let p = self.jail.root().join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, content).unwrap();
        }
        fn read_raw(&self, rel: &str) -> String {
            std::fs::read_to_string(self.jail.root().join(rel)).unwrap()
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    #[tokio::test]
    async fn read_then_edit_succeeds_with_diff() {
        let f = Fixture::new();
        f.write_raw("src/main.rs", "fn main() {\n    println!(\"old\");\n}\n");
        let r = dispatch(&f.ctx(None), "w1", "read_file", json!({ "path": "src/main.rs" })).await;
        assert!(r.ok, "read failed: {}", r.output);
        let e = dispatch(
            &f.ctx(None),
            "w1",
            "edit_file",
            json!({ "path": "src/main.rs", "old_string": "println!(\"old\");", "new_string": "println!(\"new\");" }),
        )
        .await;
        assert!(e.ok, "edit failed: {}", e.output);
        assert_eq!(f.read_raw("src/main.rs"), "fn main() {\n    println!(\"new\");\n}\n");
        let d = e.file_diff.unwrap();
        assert!(!d.is_new_file);
        assert!(d.before_content.contains("old"));
        assert!(d.after_content.contains("new"));
        assert!(d.unified_diff.contains("@@"));
    }

    #[tokio::test]
    async fn edit_without_read_is_rejected() {
        let f = Fixture::new();
        f.write_raw("a.rs", "x = 1\n");
        let e = dispatch(
            &f.ctx(None),
            "w1",
            "edit_file",
            json!({ "path": "a.rs", "old_string": "x = 1", "new_string": "x = 2" }),
        )
        .await;
        assert!(!e.ok);
        assert!(e.output.contains("FILE_NOT_READ"), "{}", e.output);
        assert_eq!(f.read_raw("a.rs"), "x = 1\n");
    }

    #[tokio::test]
    async fn write_file_creates_nested_new_file() {
        let f = Fixture::new();
        let w = dispatch(
            &f.ctx(None),
            "w1",
            "write_file",
            json!({ "path": "new/dir/f.rs", "content": "fn f() {}\n" }),
        )
        .await;
        assert!(w.ok, "{}", w.output);
        let d = w.file_diff.unwrap();
        assert!(d.is_new_file);
        assert_eq!(d.before_content, "");
        assert_eq!(f.read_raw("new/dir/f.rs"), "fn f() {}\n");
    }

    #[tokio::test]
    async fn overwrite_existing_unread_is_blocked() {
        let f = Fixture::new();
        f.write_raw("keep.rs", "original\n");
        let w = dispatch(
            &f.ctx(None),
            "w1",
            "write_file",
            json!({ "path": "keep.rs", "content": "clobbered\n" }),
        )
        .await;
        assert!(!w.ok);
        assert!(w.output.contains("FILE_NOT_READ"), "{}", w.output);
        assert_eq!(f.read_raw("keep.rs"), "original\n");
    }

    #[tokio::test]
    async fn stale_read_invalidated_by_other_worker() {
        let f = Fixture::new();
        f.write_raw("shared.rs", "v1\n");
        assert!(dispatch(&f.ctx(None), "A", "read_file", json!({ "path": "shared.rs" })).await.ok);
        assert!(dispatch(&f.ctx(None), "B", "read_file", json!({ "path": "shared.rs" })).await.ok);
        // A edits -> B's stamp is invalidated.
        let ea = dispatch(
            &f.ctx(None),
            "A",
            "edit_file",
            json!({ "path": "shared.rs", "old_string": "v1", "new_string": "v2" }),
        )
        .await;
        assert!(ea.ok, "{}", ea.output);
        let eb = dispatch(
            &f.ctx(None),
            "B",
            "edit_file",
            json!({ "path": "shared.rs", "old_string": "v2", "new_string": "v3" }),
        )
        .await;
        assert!(!eb.ok);
        assert!(eb.output.contains("STALE_READ"), "{}", eb.output);
        // B re-reads and the edit now succeeds.
        assert!(dispatch(&f.ctx(None), "B", "read_file", json!({ "path": "shared.rs" })).await.ok);
        let eb2 = dispatch(
            &f.ctx(None),
            "B",
            "edit_file",
            json!({ "path": "shared.rs", "old_string": "v2", "new_string": "v3" }),
        )
        .await;
        assert!(eb2.ok, "{}", eb2.output);
        assert_eq!(f.read_raw("shared.rs"), "v3\n");
    }

    #[tokio::test]
    async fn non_unique_edit_reports_match_lines_and_replace_all_works() {
        let f = Fixture::new();
        f.write_raw("dup.rs", "let x = 1;\nlet y = 2;\nlet x = 1;\n");
        assert!(dispatch(&f.ctx(None), "w1", "read_file", json!({ "path": "dup.rs" })).await.ok);
        let e = dispatch(
            &f.ctx(None),
            "w1",
            "edit_file",
            json!({ "path": "dup.rs", "old_string": "let x = 1;", "new_string": "let x = 9;" }),
        )
        .await;
        assert!(!e.ok);
        assert!(e.output.contains("OLD_STRING_NOT_UNIQUE"), "{}", e.output);
        assert!(e.output.contains("match_lines"), "{}", e.output);
        let e2 = dispatch(
            &f.ctx(None),
            "w1",
            "edit_file",
            json!({ "path": "dup.rs", "old_string": "let x = 1;", "new_string": "let x = 9;", "replace_all": true }),
        )
        .await;
        assert!(e2.ok, "{}", e2.output);
        assert_eq!(f.read_raw("dup.rs"), "let x = 9;\nlet y = 2;\nlet x = 9;\n");
    }

    #[tokio::test]
    async fn malformed_arguments_rejected() {
        let f = Fixture::new();
        let r = dispatch(&f.ctx(None), "w1", "read_file", json!("not json {")).await;
        assert!(!r.ok);
        assert!(r.output.contains("INVALID_ARGUMENTS"), "{}", r.output);
    }

    #[tokio::test]
    async fn scope_enforced_before_dir_creation() {
        let f = Fixture::new();
        let allowed = vec!["src".to_string()];
        let w = dispatch(
            &f.ctx(Some(&allowed)),
            "w1",
            "write_file",
            json!({ "path": "outside/f.rs", "content": "x" }),
        )
        .await;
        assert!(!w.ok);
        assert!(w.output.contains("PATH_REJECTED"), "{}", w.output);
        assert!(!f.jail.root().join("outside").exists());
    }

    #[tokio::test]
    async fn list_and_glob_discover_files() {
        let f = Fixture::new();
        f.write_raw("src/a.rs", "fn a() {}\n");
        f.write_raw("src/b.rs", "fn b() {}\n");
        let l = dispatch(&f.ctx(None), "w1", "list_files", json!({})).await;
        assert!(l.ok);
        assert!(l.output.contains("src/a.rs"), "{}", l.output);
        let g = dispatch(&f.ctx(None), "w1", "glob_files", json!({ "pattern": "src/*.rs" })).await;
        assert!(g.ok, "{}", g.output);
        assert!(g.output.contains("a.rs"), "{}", g.output);
    }
}

fn resolve_or_err(ctx: &ToolContext<'_>, path: &str) -> Result<Jailed, ToolError> {
    ctx.jail.resolve(path).map_err(|e| {
        ToolError::new(ToolErrorCode::OutsideWorkspace, e.to_string()).with_meta(
            serde_json::json!({ "path": path, "reason": format!("{e:?}") }),
        )
    })
}