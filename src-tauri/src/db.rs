use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Resolve the data directory (SQLite lives here). Honors KATANA_DATA_DIR, else next to exe.
pub fn data_dir() -> PathBuf {
    if let Ok(d) = std::env::var("KATANA_DATA_DIR") {
        return PathBuf::from(d);
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(p) = exe.parent() {
            return p.join("data");
        }
    }
    PathBuf::from("./data")
}

/// Resolve the skills directory. Honors KATANA_SKILLS_DIR, else next to exe.
pub fn skills_dir() -> PathBuf {
    if let Ok(d) = std::env::var("KATANA_SKILLS_DIR") {
        return PathBuf::from(d);
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(p) = exe.parent() {
            return p.join("skills");
        }
    }
    PathBuf::from("./skills")
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ProviderRow {
    pub id: i64,
    pub name: String,
    pub base_url: String,
    pub api_key: String,
    pub enabled: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RosterModel {
    pub id: i64,
    pub provider_id: i64,
    pub model_slug: String,
    pub role_tag: String,
    pub enabled: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct McpServerRow {
    pub id: i64,
    pub name: String,
    pub transport: String,
    pub command_or_url: String,
    pub args_json: String,
    pub allowed_roles_json: String,
    pub enabled: bool,
}

/// One-click "Recommended MCP Templates" for the vault quick-add bar.
#[derive(Clone, Debug, Serialize)]
pub struct McpTemplate {
    pub name: &'static str,
    pub desc: &'static str,
    pub command: &'static str,
    pub args: &'static str,
    pub roles: &'static str,
}

pub const MCP_TEMPLATES: &[McpTemplate] = &[
    McpTemplate {
        name: "Serena",
        desc: "AST/LSP symbol navigation & semantic edits",
        command: "uvx",
        args: "--from git+https://github.com/oraios/serena serena-mcp-server",
        roles: "architect, swarm",
    },
    McpTemplate {
        name: "ast-grep",
        desc: "Structural code search & replace",
        command: "uvx",
        args: "--from git+https://github.com/ast-grep/ast-grep-mcp ast-grep-server",
        roles: "architect, swarm, reviewer",
    },
    McpTemplate {
        name: "Context7",
        desc: "Live versioned docs lookup",
        command: "npx",
        args: "-y @upstash/context7-mcp",
        roles: "architect, swarm",
    },
    McpTemplate {
        name: "Desktop Commander",
        desc: "Terminal & build runner",
        command: "npx",
        args: "-y @wonderwhy-er/desktop-commander",
        roles: "swarm, reviewer",
    },
    McpTemplate {
        name: "Playwright",
        desc: "Browser & UI QA automation",
        command: "npx",
        args: "-y @playwright/mcp@latest",
        roles: "reviewer",
    },
];

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CrewRow {
    pub id: i64,
    pub name: String,
    pub graph_json: String,
    pub created_at: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct UsageRow {
    pub id: i64,
    pub session_id: String,
    pub provider: String,
    pub model: String,
    pub role: String,
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
    pub cached_tokens: i64,
    pub tokens_saved: i64,
    pub cost_usd: f64,
    pub latency_ms: i64,
    pub created_at: String,
}

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS providers (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    name TEXT NOT NULL UNIQUE,
    base_url TEXT NOT NULL,
    api_key TEXT NOT NULL DEFAULT '',
    enabled INTEGER NOT NULL DEFAULT 1
);

CREATE TABLE IF NOT EXISTS roster_models (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    provider_id INTEGER NOT NULL,
    model_slug TEXT NOT NULL,
    role_tag TEXT NOT NULL,
    enabled INTEGER NOT NULL DEFAULT 1,
    FOREIGN KEY (provider_id) REFERENCES providers(id)
);

CREATE TABLE IF NOT EXISTS mcp_servers (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    name TEXT NOT NULL UNIQUE,
    transport TEXT NOT NULL,
    command_or_url TEXT NOT NULL,
    args_json TEXT NOT NULL DEFAULT '[]',
    allowed_roles_json TEXT NOT NULL DEFAULT '[]',
    enabled INTEGER NOT NULL DEFAULT 1
);

CREATE TABLE IF NOT EXISTS crews (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    name TEXT NOT NULL UNIQUE,
    graph_json TEXT NOT NULL,
    created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS sessions (
    id TEXT PRIMARY KEY,
    title TEXT NOT NULL DEFAULT '',
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS messages (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id TEXT NOT NULL,
    role TEXT NOT NULL,
    content TEXT NOT NULL,
    node_id TEXT,
    created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS usage_logs (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id TEXT NOT NULL,
    provider TEXT NOT NULL,
    model TEXT NOT NULL,
    role TEXT NOT NULL,
    prompt_tokens INTEGER NOT NULL DEFAULT 0,
    completion_tokens INTEGER NOT NULL DEFAULT 0,
    cached_tokens INTEGER NOT NULL DEFAULT 0,
    tokens_saved INTEGER NOT NULL DEFAULT 0,
    cost_usd REAL NOT NULL DEFAULT 0,
    latency_ms INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS board_tasks (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id TEXT NOT NULL,
    node_id TEXT,
    label TEXT NOT NULL,
    assignee TEXT NOT NULL DEFAULT '',
    state TEXT NOT NULL DEFAULT 'queued',
    created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS settings (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS proposed_files (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id TEXT NOT NULL,
    node_id TEXT,
    path TEXT NOT NULL,
    content TEXT NOT NULL,
    created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS response_cache (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    role TEXT NOT NULL,
    model TEXT NOT NULL,
    merkle TEXT NOT NULL,
    simhash INTEGER NOT NULL,
    response TEXT NOT NULL,
    created_at INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_response_cache_key
    ON response_cache(role, model, merkle);

CREATE INDEX IF NOT EXISTS idx_messages_session ON messages(session_id);
CREATE INDEX IF NOT EXISTS idx_usage_session ON usage_logs(session_id);
CREATE INDEX IF NOT EXISTS idx_board_session ON board_tasks(session_id);
CREATE INDEX IF NOT EXISTS idx_proposed_session ON proposed_files(session_id);
"#;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BoardTask {
    pub id: i64,
    pub session_id: String,
    pub node_id: Option<String>,
    pub label: String,
    pub assignee: String,
    pub state: String,
}

pub struct Db {
    pub conn: Mutex<Connection>,
}

fn now_iso() -> String {
    // Millisecond UTC timestamp, no chrono dependency.
    use std::time::{SystemTime, UNIX_EPOCH};
    let d = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    format!("{}", d.as_secs())
}

impl Db {
    pub fn open(path: &Path) -> rusqlite::Result<Db> {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let conn = Connection::open(path)?;
        conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA foreign_keys=ON;")?;
        conn.execute_batch(SCHEMA)?;
        Ok(Db {
            conn: Mutex::new(conn),
        })
    }

    pub fn lock(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.conn.lock().expect("db mutex poisoned")
    }

    // ---- Providers ----
    pub fn list_providers(&self) -> Vec<ProviderRow> {
        let conn = self.lock();
        let mut stmt = conn
            .prepare("SELECT id, name, base_url, api_key, enabled FROM providers")
            .unwrap();
        let rows = stmt
            .query_map([], |r| {
                Ok(ProviderRow {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    base_url: r.get(2)?,
                    api_key: r.get(3)?,
                    enabled: r.get::<_, i64>(4)? != 0,
                })
            })
            .unwrap();
        rows.filter_map(|r| r.ok()).collect()
    }

    pub fn provider_by_name(&self, name: &str) -> Option<ProviderRow> {
        let conn = self.lock();
        conn.query_row(
            "SELECT id, name, base_url, api_key, enabled FROM providers WHERE name = ?1",
            params![name],
            |r| {
                Ok(ProviderRow {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    base_url: r.get(2)?,
                    api_key: r.get(3)?,
                    enabled: r.get::<_, i64>(4)? != 0,
                })
            },
        )
        .ok()
    }

    pub fn upsert_provider(
        &self,
        name: &str,
        base_url: &str,
        api_key: &str,
        enabled: bool,
    ) -> rusqlite::Result<()> {
        let conn = self.lock();
        conn.execute(
            "INSERT INTO providers (name, base_url, api_key, enabled) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(name) DO UPDATE SET base_url=excluded.base_url, api_key=excluded.api_key, enabled=excluded.enabled",
            params![name, base_url, api_key, enabled as i64],
        )?;
        Ok(())
    }

    // ---- Roster ----
    pub fn roster_for_role(&self, role: &str) -> Vec<RosterModel> {
        let conn = self.lock();
        let mut stmt = conn
            .prepare(
                "SELECT id, provider_id, model_slug, role_tag, enabled FROM roster_models
                 WHERE role_tag = ?1 AND enabled = 1",
            )
            .unwrap();
        let rows = stmt
            .query_map(params![role], |r| {
                Ok(RosterModel {
                    id: r.get(0)?,
                    provider_id: r.get(1)?,
                    model_slug: r.get(2)?,
                    role_tag: r.get(3)?,
                    enabled: r.get::<_, i64>(4)? != 0,
                })
            })
            .unwrap();
        rows.filter_map(|r| r.ok()).collect()
    }

    pub fn all_roster(&self) -> Vec<RosterModel> {
        let conn = self.lock();
        let mut stmt = conn
            .prepare("SELECT id, provider_id, model_slug, role_tag, enabled FROM roster_models")
            .unwrap();
        let rows = stmt
            .query_map([], |r| {
                Ok(RosterModel {
                    id: r.get(0)?,
                    provider_id: r.get(1)?,
                    model_slug: r.get(2)?,
                    role_tag: r.get(3)?,
                    enabled: r.get::<_, i64>(4)? != 0,
                })
            })
            .unwrap();
        rows.filter_map(|r| r.ok()).collect()
    }

    pub fn add_roster_model(&self, provider_id: i64, slug: &str, role: &str) -> rusqlite::Result<()> {
        let conn = self.lock();
        conn.execute(
            "INSERT INTO roster_models (provider_id, model_slug, role_tag, enabled) VALUES (?1, ?2, ?3, 1)",
            params![provider_id, slug, role],
        )?;
        Ok(())
    }

    // ---- MCP ----
    pub fn list_mcp(&self) -> Vec<McpServerRow> {
        let conn = self.lock();
        let mut stmt = conn
            .prepare(
                "SELECT id, name, transport, command_or_url, args_json, allowed_roles_json, enabled
                 FROM mcp_servers",
            )
            .unwrap();
        let rows = stmt
            .query_map([], |r| {
                Ok(McpServerRow {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    transport: r.get(2)?,
                    command_or_url: r.get(3)?,
                    args_json: r.get(4)?,
                    allowed_roles_json: r.get(5)?,
                    enabled: r.get::<_, i64>(6)? != 0,
                })
            })
            .unwrap();
        rows.filter_map(|r| r.ok()).collect()
    }

    // ---- Crews ----
    pub fn list_crews(&self) -> Vec<CrewRow> {
        let conn = self.lock();
        let mut stmt = conn
            .prepare("SELECT id, name, graph_json, created_at FROM crews")
            .unwrap();
        let rows = stmt
            .query_map([], |r| {
                Ok(CrewRow {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    graph_json: r.get(2)?,
                    created_at: r.get(3)?,
                })
            })
            .unwrap();
        rows.filter_map(|r| r.ok()).collect()
    }

    pub fn crew_by_name(&self, name: &str) -> Option<CrewRow> {
        let conn = self.lock();
        conn.query_row(
            "SELECT id, name, graph_json, created_at FROM crews WHERE name = ?1",
            params![name],
            |r| {
                Ok(CrewRow {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    graph_json: r.get(2)?,
                    created_at: r.get(3)?,
                })
            },
        )
        .ok()
    }

    // ---- Sessions / messages ----
    pub fn ensure_session(&self, id: &str) {
        let conn = self.lock();
        let ts = now_iso();
        let _ = conn.execute(
            "INSERT INTO sessions (id, title, created_at, updated_at) VALUES (?1, '', ?2, ?2)
             ON CONFLICT(id) DO NOTHING",
            params![id, ts],
        );
    }

    pub fn append_message(&self, session_id: &str, role: &str, content: &str, node_id: Option<&str>) {
        let conn = self.lock();
        let ts = now_iso();
        let _ = conn.execute(
            "INSERT INTO messages (session_id, role, content, node_id, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![session_id, role, content, node_id, ts],
        );
        let _ = conn.execute(
            "UPDATE sessions SET updated_at = ?2 WHERE id = ?1",
            params![session_id, ts],
        );
    }

    // ---- Usage ----
    pub fn log_usage(&self, u: &UsageRow) {
        let conn = self.lock();
        let _ = conn.execute(
            "INSERT INTO usage_logs (session_id, provider, model, role, prompt_tokens, completion_tokens,
                cached_tokens, tokens_saved, cost_usd, latency_ms, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![
                u.session_id, u.provider, u.model, u.role, u.prompt_tokens, u.completion_tokens,
                u.cached_tokens, u.tokens_saved, u.cost_usd, u.latency_ms, u.created_at
            ],
        );
    }

    pub fn usage_totals(&self, session_id: &str) -> (i64, i64, i64, f64) {
        // (prompt_tokens, completion_tokens, tokens_saved, cost_usd)
        let conn = self.lock();
        conn.query_row(
            "SELECT COALESCE(SUM(prompt_tokens),0), COALESCE(SUM(completion_tokens),0),
                    COALESCE(SUM(tokens_saved),0), COALESCE(SUM(cost_usd),0)
             FROM usage_logs WHERE session_id = ?1",
            params![session_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .unwrap_or((0, 0, 0, 0.0))
    }

    /// (local_tokens, total_tokens) for a session — used for the Local Split metric.
    pub fn token_split(&self, session_id: &str) -> (i64, i64) {
        let conn = self.lock();
        let total: i64 = conn
            .query_row(
                "SELECT COALESCE(SUM(prompt_tokens + completion_tokens),0) FROM usage_logs WHERE session_id = ?1",
                params![session_id],
                |r| r.get(0),
            )
            .unwrap_or(0);
        let local: i64 = conn
            .query_row(
                "SELECT COALESCE(SUM(prompt_tokens + completion_tokens),0) FROM usage_logs WHERE session_id = ?1 AND provider = 'strata'",
                params![session_id],
                |r| r.get(0),
            )
            .unwrap_or(0);
        (local, total)
    }

    pub fn recent_usage(&self, limit: i64) -> Vec<UsageRow> {
        let conn = self.lock();
        let mut stmt = conn
            .prepare(
                "SELECT id, session_id, provider, model, role, prompt_tokens, completion_tokens,
                        cached_tokens, tokens_saved, cost_usd, latency_ms, created_at
                 FROM usage_logs ORDER BY id DESC LIMIT ?1",
            )
            .unwrap();
        let rows = stmt
            .query_map(params![limit], |r| {
                Ok(UsageRow {
                    id: r.get(0)?,
                    session_id: r.get(1)?,
                    provider: r.get(2)?,
                    model: r.get(3)?,
                    role: r.get(4)?,
                    prompt_tokens: r.get(5)?,
                    completion_tokens: r.get(6)?,
                    cached_tokens: r.get(7)?,
                    tokens_saved: r.get(8)?,
                    cost_usd: r.get(9)?,
                    latency_ms: r.get(10)?,
                    created_at: r.get(11)?,
                })
            })
            .unwrap();
        rows.filter_map(|r| r.ok()).collect()
    }

    // ---- Provider admin ----
    pub fn delete_provider(&self, id: i64) {
        let conn = self.lock();
        let _ = conn.execute("DELETE FROM providers WHERE id = ?1", params![id]);
    }

    // ---- Roster admin ----
    pub fn set_roster_enabled(&self, id: i64, enabled: bool) {
        let conn = self.lock();
        let _ = conn.execute(
            "UPDATE roster_models SET enabled = ?2 WHERE id = ?1",
            params![id, enabled as i64],
        );
    }
    pub fn set_roster_role(&self, id: i64, role: &str) {
        let conn = self.lock();
        let _ = conn.execute(
            "UPDATE roster_models SET role_tag = ?2 WHERE id = ?1",
            params![id, role],
        );
    }
    pub fn delete_roster(&self, id: i64) {
        let conn = self.lock();
        let _ = conn.execute("DELETE FROM roster_models WHERE id = ?1", params![id]);
    }

    // ---- MCP admin ----
    pub fn add_mcp(
        &self,
        name: &str,
        transport: &str,
        command_or_url: &str,
        args_json: &str,
        allowed_roles_json: &str,
        enabled: bool,
    ) -> rusqlite::Result<()> {
        let conn = self.lock();
        conn.execute(
            "INSERT INTO mcp_servers (name, transport, command_or_url, args_json, allowed_roles_json, enabled)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(name) DO UPDATE SET transport=excluded.transport,
                command_or_url=excluded.command_or_url, args_json=excluded.args_json,
                allowed_roles_json=excluded.allowed_roles_json, enabled=excluded.enabled",
            params![name, transport, command_or_url, args_json, allowed_roles_json, enabled as i64],
        )?;
        Ok(())
    }
    pub fn delete_mcp(&self, id: i64) {
        let conn = self.lock();
        let _ = conn.execute("DELETE FROM mcp_servers WHERE id = ?1", params![id]);
    }
    pub fn set_mcp_enabled(&self, id: i64, enabled: bool) {
        let conn = self.lock();
        let _ = conn.execute(
            "UPDATE mcp_servers SET enabled = ?2 WHERE id = ?1",
            params![id, enabled as i64],
        );
    }

    // ---- Crew admin ----
    pub fn upsert_crew(&self, name: &str, graph_json: &str) {
        let conn = self.lock();
        let _ = conn.execute(
            "INSERT INTO crews (name, graph_json, created_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(name) DO UPDATE SET graph_json=excluded.graph_json",
            params![name, graph_json, now_iso()],
        );
    }
    pub fn delete_crew(&self, id: i64) {
        let conn = self.lock();
        let _ = conn.execute("DELETE FROM crews WHERE id = ?1", params![id]);
    }

    // ---- Project Board ----
    pub fn list_board(&self, session_id: &str) -> Vec<BoardTask> {
        let conn = self.lock();
        let mut stmt = conn
            .prepare(
                "SELECT id, session_id, node_id, label, assignee, state FROM board_tasks
                 WHERE session_id = ?1 ORDER BY id",
            )
            .unwrap();
        let rows = stmt
            .query_map(params![session_id], |r| {
                Ok(BoardTask {
                    id: r.get(0)?,
                    session_id: r.get(1)?,
                    node_id: r.get(2)?,
                    label: r.get(3)?,
                    assignee: r.get(4)?,
                    state: r.get(5)?,
                })
            })
            .unwrap();
        rows.filter_map(|r| r.ok()).collect()
    }

    pub fn replace_board(&self, session_id: &str, tasks: &[serde_json::Value]) {
        let conn = self.lock();
        let _ = conn.execute(
            "DELETE FROM board_tasks WHERE session_id = ?1",
            params![session_id],
        );
        for t in tasks {
            let label = t.get("label").and_then(|l| l.as_str()).unwrap_or("");
            let assignee = t.get("assignee").and_then(|a| a.as_str()).unwrap_or("");
            let state = t.get("state").and_then(|s| s.as_str()).unwrap_or("queued");
            let node_id = t.get("node_id").and_then(|n| n.as_str());
            let _ = conn.execute(
                "INSERT INTO board_tasks (session_id, node_id, label, assignee, state, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![session_id, node_id, label, assignee, state, now_iso()],
            );
        }
    }

    pub fn add_board_task(
        &self,
        session_id: &str,
        node_id: Option<&str>,
        label: &str,
        assignee: &str,
        state: &str,
    ) {
        let conn = self.lock();
        let _ = conn.execute(
            "INSERT INTO board_tasks (session_id, node_id, label, assignee, state, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![session_id, node_id, label, assignee, state, now_iso()],
        );
    }

    /// Step 13: drop the session's staged proposals. Called at the start of
    /// each write round so retries replace the previous round's staging
    /// instead of piling up duplicates.
    pub fn clear_proposed_files(&self, session_id: &str) {
        let conn = self.lock();
        let _ = conn.execute(
            "DELETE FROM proposed_files WHERE session_id = ?1",
            params![session_id],
        );
    }

    /// Step 13: close out (or flag) a finished run's ticket rows so the
    /// Project Board never sits at "queued". Proposal rows (assignee
    /// `ProjectFolder`) stay untouched so the user can still act on them.
    pub fn finish_board_tickets(&self, session_id: &str, state: &str) {
        let conn = self.lock();
        let _ = conn.execute(
            "UPDATE board_tasks SET state = ?2
             WHERE session_id = ?1 AND state = 'queued' AND assignee <> 'ProjectFolder'",
            params![session_id, state],
        );
    }

    // ---- MCP call telemetry ----
    pub fn increment_mcp_calls(&self, n: i64) {
        let conn = self.lock();
        let _ = conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS mcp_stats (id INTEGER PRIMARY KEY CHECK(id=1), count INTEGER NOT NULL DEFAULT 0);",
        );
        let _ = conn.execute(
            "INSERT INTO mcp_stats (id, count) VALUES (1, ?1)
             ON CONFLICT(id) DO UPDATE SET count = count + ?1",
            params![n],
        );
    }
    pub fn mcp_call_count(&self) -> i64 {
        let conn = self.lock();
        let _ = conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS mcp_stats (id INTEGER PRIMARY KEY CHECK(id=1), count INTEGER NOT NULL DEFAULT 0);",
        );
        conn.query_row("SELECT count FROM mcp_stats WHERE id = 1", [], |r| r.get(0))
            .unwrap_or(0)
    }

    /// (id, title, updated_at) for recent sessions.
    pub fn list_sessions(&self, limit: i64) -> Vec<(String, String, String)> {
        let conn = self.lock();
        let mut stmt = conn
            .prepare("SELECT id, title, updated_at FROM sessions ORDER BY updated_at DESC LIMIT ?1")
            .unwrap();
        let rows = stmt
            .query_map(params![limit], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap();
        rows.filter_map(|r| r.ok()).collect()
    }

    // ---- Settings (kv) ----
    pub fn get_setting(&self, key: &str) -> Option<String> {
        let conn = self.lock();
        conn.query_row("SELECT value FROM settings WHERE key = ?1", params![key], |r| r.get(0))
            .ok()
    }
    pub fn set_setting(&self, key: &str, value: &str) {
        let conn = self.lock();
        let _ = conn.execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            params![key, value],
        );
    }

    // ---- Proposed files (diff approval) ----
    /// Idempotent column migration for older databases.
    fn migrate_proposed_columns(&self) {
        let conn = self.lock();
        let _ = conn.execute(
            "ALTER TABLE proposed_files ADD COLUMN base_sha256 TEXT",
            [],
        );
        let _ = conn.execute(
            "ALTER TABLE proposed_files ADD COLUMN base_snapshot TEXT",
            [],
        );
    }
    pub fn add_proposed_file(&self, session_id: &str, node_id: Option<&str>, path: &str, content: &str) {
        self.add_proposed_file_with_base(session_id, node_id, path, content, "", None);
    }
    /// Step 12: proposed files carry the lease merge-base so apply-files can run
    /// the same optimistic hash + 3-way merge guard as auto_approve writes.
    pub fn add_proposed_file_with_base(
        &self,
        session_id: &str,
        node_id: Option<&str>,
        path: &str,
        content: &str,
        base_sha256: &str,
        base_snapshot: Option<String>,
    ) {
        self.migrate_proposed_columns();
        let conn = self.lock();
        let _ = conn.execute(
            "INSERT INTO proposed_files (session_id, node_id, path, content, created_at, base_sha256, base_snapshot)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![session_id, node_id, path, content, now_iso(), base_sha256, base_snapshot],
        );
    }
    pub fn list_proposed_files(
        &self,
        session_id: &str,
    ) -> Vec<(i64, String, String, Option<String>, String, Option<String>)> {
        self.migrate_proposed_columns();
        let conn = self.lock();
        let mut stmt = conn
            .prepare("SELECT id, path, content, node_id, COALESCE(base_sha256, ''), COALESCE(base_snapshot, '') FROM proposed_files WHERE session_id = ?1 ORDER BY id")
            .unwrap();
        let rows = stmt
            .query_map(params![session_id], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                ))
            })
            .unwrap();
        rows.filter_map(|r| r.ok()).collect()
    }
    pub fn delete_proposed_file(&self, id: i64) {
        let conn = self.lock();
        let _ = conn.execute("DELETE FROM proposed_files WHERE id = ?1", params![id]);
    }

    // ---- Step 12: SimHash semantic response cache (15-min TTL) ----
    /// Exact hit, or hamming_distance <= max_hamming when temperature is low.
    /// Returns (response, simhash). Sub-millisecond by design (single indexed query).
    pub fn cache_get(
        &self,
        role: &str,
        model: &str,
        merkle: &str,
        simhash: i64,
        max_hamming: u32,
        ttl_secs: i64,
    ) -> Option<(String, i64)> {
        let conn = self.lock();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        let cutoff = now - ttl_secs;
        let mut stmt = conn
            .prepare(
                "SELECT simhash, response FROM response_cache
                 WHERE role = ?1 AND model = ?2 AND merkle = ?3 AND created_at >= ?4
                 ORDER BY id DESC",
            )
            .ok()?;
        let rows = stmt
            .query_map(params![role, model, merkle, cutoff], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .ok()?;
        for row in rows.filter_map(|r| r.ok()) {
            let (h, resp): (i64, String) = row;
            if h == simhash {
                return Some((resp, h));
            }
            if max_hamming > 0 {
                let dist = (h as u64 ^ simhash as u64).count_ones();
                if dist <= max_hamming {
                    return Some((resp, h));
                }
            }
        }
        None
    }

    pub fn cache_put(&self, role: &str, model: &str, merkle: &str, simhash: i64, response: &str) {
        let conn = self.lock();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        let _ = conn.execute(
            "INSERT INTO response_cache (role, model, merkle, simhash, response, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![role, model, merkle, simhash, response, now],
        );
        // Keep the table small: prune entries older than the TTL window.
        let _ = conn.execute(
            "DELETE FROM response_cache WHERE created_at < ?1",
            params![now - 900],
        );
    }

    // ---- Session messages (for resume), chronological ----
    pub fn list_messages(&self, session_id: &str, limit: i64) -> Vec<(String, String, String)> {
        let conn = self.lock();
        let mut stmt = conn
            .prepare("SELECT role, content, created_at FROM messages WHERE session_id = ?1 ORDER BY id DESC LIMIT ?2")
            .unwrap();
        let rows = stmt
            .query_map(params![session_id, limit], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap();
        let mut v: Vec<(String, String, String)> = rows.filter_map(|r| r.ok()).collect();
        v.reverse();
        v
    }

    /// Most recently updated session id (used to default the active session on startup).
    pub fn latest_session_id(&self) -> Option<String> {
        let conn = self.lock();
        conn.query_row(
            "SELECT id FROM sessions ORDER BY updated_at DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .ok()
    }
}

/// Seed providers from .env on first run.
pub fn seed_providers(db: &Db) {
    let _ = dotenvy::dotenv();
    let strata_url =
        std::env::var("STRATA_BASE_URL").unwrap_or_else(|_| "http://localhost:8080/v1".into());
    let openrouter_key = std::env::var("OPENROUTER_API_KEY").unwrap_or_default();
    let venice_key = std::env::var("VENICE_API_KEY").unwrap_or_default();
    let exa_key = std::env::var("EXA_API_KEY").unwrap_or_default();

    let _ = db.upsert_provider("strata", &strata_url, "strata-local", true);
    let _ = db.upsert_provider(
        "openrouter",
        "https://openrouter.ai/api/v1",
        &openrouter_key,
        !openrouter_key.is_empty(),
    );
    let _ = db.upsert_provider(
        "venice",
        "https://api.venice.ai/api/v1",
        &venice_key,
        !venice_key.is_empty(),
    );
    let _ = db.upsert_provider("exa", "https://api.exa.ai", &exa_key, !exa_key.is_empty());
}

/// Seed default roster models mapping roles -> provider/model (idempotent per role).
pub fn seed_roster(db: &Db) {
    let existing = db.all_roster();
    let has = |pid: i64, role: &str| existing.iter().any(|r| r.provider_id == pid && r.role_tag == role);
    let strata_slug =
        std::env::var("STRATA_MODEL").unwrap_or_else(|_| "qwen4-35b-a3b-ud-iq4_xs".into());

    // Strata: local fallback for every agent role -> zero-key runs work.
    if let Some(p) = db.provider_by_name("strata") {
        for role in ["orchestrator", "architect", "swarm", "reviewer"] {
            if !has(p.id, role) {
                let _ = db.add_roster_model(p.id, &strata_slug, role);
            }
        }
    }
    if let Some(p) = db.provider_by_name("openrouter") {
        if !has(p.id, "architect") {
            let _ = db.add_roster_model(p.id, "~anthropic/claude-opus-latest", "architect");
        }
        if !has(p.id, "reviewer") {
            let _ = db.add_roster_model(p.id, "~anthropic/claude-sonnet-latest", "reviewer");
        }
        if !has(p.id, "swarm") {
            let _ = db.add_roster_model(p.id, "qwen/qwen3-coder", "swarm");
        }
    }
    if let Some(p) = db.provider_by_name("venice") {
        if !has(p.id, "image") {
            let _ = db.add_roster_model(p.id, "nano-banana-3", "image");
        }
    }
}

/// Seed built-in crew presets (idempotent via ON CONFLICT DO NOTHING).
pub fn seed_crews(db: &Db) {
    let strata_slug =
        std::env::var("STRATA_MODEL").unwrap_or_else(|_| "qwen4-35b-a3b-ud-iq4_xs".into());
    let slug = strata_slug.as_str();

    // Crew 1: Hybrid Architect + Local Strata Swarm (matches ui/src/data.ts).
    let hybrid = serde_json::json!({
        "nodes": [
            { "id": "orchestrator", "position": { "x": 20, "y": 210 }, "data": { "kind": "orchestrator", "title": "ORCHESTRATOR", "accent": "violet", "toolIcon": "hub", "status": "Routing -> Architect + Exa", "model": "or Claude Sonnet 4.6", "models": ["Rule-Based Engine", "or Claude Sonnet 4.6", "or gpt-5-sol"] } },
            { "id": "exa", "position": { "x": 330, "y": 60 }, "data": { "kind": "exa", "title": "EXA SEARCH", "accent": "cyan", "toolIcon": "travel_explore", "status": "4 docs injected", "provider": "MCP" } },
            { "id": "architect", "position": { "x": 330, "y": 250 }, "data": { "kind": "architect", "title": "ARCHITECT", "accent": "cyan", "provider": "OpenRouter", "model": "~anthropic/claude-opus-latest", "models": ["~anthropic/claude-opus-latest", "~anthropic/claude-sonnet-latest", "deepseek/deepseek-chat", "qwen/qwen3-coder-plus"], "spec": ["1. Setup Axum router...", "2. Wire SQLite...", "3. SSE passthrough..."], "status": "Blueprint Ready", "statusState": "ready" } },
            { "id": "swarm-a", "position": { "x": 660, "y": 70 }, "data": { "kind": "swarm", "title": "DEV SWARM", "tag": "#1 Core API", "accent": "emerald", "provider": "Strata Local", "model": "qwen4-35b-a3b-ud-iq4_xs", "models": ["qwen4-35b-a3b-ud-iq4_xs", "deepseek-v3.2-moe", "qwen3-coder"], "status": "Streaming 68 tok/s", "statusState": "live" } },
            { "id": "swarm-b", "position": { "x": 660, "y": 225 }, "data": { "kind": "swarm", "title": "DEV SWARM", "tag": "#2 Session Store", "accent": "emerald", "provider": "Strata Local", "model": "deepseek-v3.2-moe", "models": ["deepseek-v3.2-moe", "qwen4-35b-a3b-ud-iq4_xs"], "status": "Streaming 54 tok/s", "statusState": "live" } },
            { "id": "swarm-c", "position": { "x": 660, "y": 380 }, "data": { "kind": "swarm", "title": "DEV SWARM", "tag": "#3 CLI Parser", "accent": "blue", "provider": "OpenRouter", "model": "qwen/qwen3-coder", "models": ["qwen/qwen3-coder", "deepseek/deepseek-chat"], "status": "Completed", "statusState": "done" } },
            { "id": "reviewer", "position": { "x": 990, "y": 110 }, "data": { "kind": "reviewer", "title": "REVIEWER", "accent": "amber", "provider": "OpenRouter", "model": "~anthropic/claude-sonnet-latest", "models": ["~anthropic/claude-sonnet-latest", "openai/gpt-5-sol"], "status": "Inspecting Diffs (Round 1/3)", "statusState": "live" } },
            { "id": "image-studio", "position": { "x": 990, "y": 330 }, "data": { "kind": "image", "title": "IMAGE STUDIO", "accent": "magenta", "provider": "Venice AI", "model": "nano-banana-3", "models": ["nano-banana-3", "black-forest-labs/flux-2-pro", "venice/fluently-xl-image"], "status": "1024x1024 Ready", "statusState": "ready", "spec": ["neural_prism.png"] } }
        ],
        "edges": [
            { "id": "e-orch-exa", "source": "orchestrator", "target": "exa", "sourceHandle": "orch-out-top", "targetHandle": "exa-in", "wire": "violet" },
            { "id": "e-exa-arch", "source": "exa", "target": "architect", "sourceHandle": "exa-out", "targetHandle": "arch-in-top", "wire": "cyan" },
            { "id": "e-orch-arch", "source": "orchestrator", "target": "architect", "sourceHandle": "orch-out-mid", "targetHandle": "arch-in-left", "wire": "violet" },
            { "id": "e-arch-swarm-a", "source": "architect", "target": "swarm-a", "sourceHandle": "arch-out-1", "targetHandle": "swarm-a-in", "wire": "cyan" },
            { "id": "e-arch-swarm-b", "source": "architect", "target": "swarm-b", "sourceHandle": "arch-out-2", "targetHandle": "swarm-b-in", "wire": "emerald", "meta": { "breakpoint": true } },
            { "id": "e-arch-swarm-c", "source": "architect", "target": "swarm-c", "sourceHandle": "arch-out-3", "targetHandle": "swarm-c-in", "wire": "blue" },
            { "id": "e-swarm-a-rev", "source": "swarm-a", "target": "reviewer", "sourceHandle": "swarm-a-out", "targetHandle": "rev-in-top", "wire": "amber" },
            { "id": "e-swarm-b-rev", "source": "swarm-b", "target": "reviewer", "sourceHandle": "swarm-b-out", "targetHandle": "rev-in-bot", "wire": "amber" },
            { "id": "e-swarm-c-rev", "source": "swarm-c", "target": "reviewer", "sourceHandle": "swarm-c-out", "targetHandle": "rev-in-mid", "wire": "blue" },
            { "id": "e-orch-img", "source": "orchestrator", "target": "image-studio", "sourceHandle": "orch-out-bot", "targetHandle": "img-in", "wire": "magenta" }
        ]
    });

    // Crew 2: Pure Local Strata Crew — zero cloud keys, no breakpoint (runs straight through).
    let pure_local = serde_json::json!({
        "nodes": [
            { "id": "orchestrator", "position": { "x": 20, "y": 200 }, "data": { "kind": "orchestrator", "title": "ORCHESTRATOR", "accent": "violet", "toolIcon": "hub", "status": "Rule Engine", "model": "Rule-Based Engine", "models": ["Rule-Based Engine"] } },
            { "id": "architect", "position": { "x": 320, "y": 200 }, "data": { "kind": "architect", "title": "ARCHITECT", "accent": "cyan", "provider": "Strata Local", "model": slug, "models": [slug], "status": "Idle", "statusState": "idle" } },
            { "id": "swarm-a", "position": { "x": 640, "y": 110 }, "data": { "kind": "swarm", "title": "DEV SWARM", "tag": "#1", "accent": "emerald", "provider": "Strata Local", "model": slug, "models": [slug], "status": "Idle", "statusState": "idle" } },
            { "id": "swarm-b", "position": { "x": 640, "y": 300 }, "data": { "kind": "swarm", "title": "DEV SWARM", "tag": "#2", "accent": "emerald", "provider": "Strata Local", "model": slug, "models": [slug], "status": "Idle", "statusState": "idle" } },
            { "id": "reviewer", "position": { "x": 960, "y": 200 }, "data": { "kind": "reviewer", "title": "REVIEWER", "accent": "amber", "provider": "Strata Local", "model": slug, "models": [slug], "status": "Idle", "statusState": "idle" } }
        ],
        "edges": [
            { "id": "e-orch-arch", "source": "orchestrator", "target": "architect", "sourceHandle": "orch-out-mid", "targetHandle": "arch-in-left", "wire": "violet" },
            { "id": "e-arch-swarm-a", "source": "architect", "target": "swarm-a", "sourceHandle": "arch-out-1", "targetHandle": "swarm-a-in", "wire": "cyan" },
            { "id": "e-arch-swarm-b", "source": "architect", "target": "swarm-b", "sourceHandle": "arch-out-2", "targetHandle": "swarm-b-in", "wire": "emerald" },
            { "id": "e-swarm-a-rev", "source": "swarm-a", "target": "reviewer", "sourceHandle": "swarm-a-out", "targetHandle": "rev-in-top", "wire": "amber" },
            { "id": "e-swarm-b-rev", "source": "swarm-b", "target": "reviewer", "sourceHandle": "swarm-b-out", "targetHandle": "rev-in-bot", "wire": "amber" }
        ]
    });

    // Crew 4: Desktop & Browser Operator (Step 10) — Orchestrator -> Vision
    // Architect -> DesktopOperator -> Screenshot Reviewer.
    let desktop = serde_json::json!({
        "nodes": [
            { "id": "orchestrator", "position": { "x": 20, "y": 210 }, "data": { "kind": "orchestrator", "title": "ORCHESTRATOR", "accent": "violet", "toolIcon": "hub", "status": "Routing -> DesktopOperator", "model": "Rule-Based Engine", "models": ["Rule-Based Engine"] } },
            { "id": "vision-architect", "position": { "x": 330, "y": 210 }, "data": { "kind": "architect", "title": "VISION ARCHITECT", "accent": "cyan", "provider": "OpenRouter", "model": "~anthropic/claude-sonnet-latest", "models": ["~anthropic/claude-sonnet-latest", "~anthropic/claude-opus-latest"], "status": "Plans OS/browser steps", "statusState": "ready" } },
            { "id": "desktop-operator", "position": { "x": 660, "y": 210 }, "data": { "kind": "tool", "title": "DESKTOP OPERATOR", "accent": "cyan", "toolIcon": "touch_app", "status": "Idle", "statusState": "idle" } },
            { "id": "screenshot-reviewer", "position": { "x": 990, "y": 210 }, "data": { "kind": "reviewer", "title": "SCREENSHOT REVIEWER", "accent": "amber", "provider": "OpenRouter", "model": "~anthropic/claude-sonnet-latest", "models": ["~anthropic/claude-sonnet-latest"], "status": "Verifies pixels", "statusState": "idle" } }
        ],
        "edges": [
            { "id": "e-orch-vis", "source": "orchestrator", "target": "vision-architect", "sourceHandle": "orch-out-mid", "targetHandle": "arch-in-left", "wire": "violet" },
            { "id": "e-vis-desk", "source": "vision-architect", "target": "desktop-operator", "sourceHandle": "arch-out-1", "targetHandle": "tool-in", "wire": "cyan" },
            { "id": "e-desk-shot", "source": "desktop-operator", "target": "screenshot-reviewer", "sourceHandle": "tool-out", "targetHandle": "rev-in-top", "wire": "amber" }
        ]
    });

    let conn = db.lock();
    for (name, graph) in [
        ("Hybrid Architect + Local Strata Swarm", hybrid),
        ("Pure Local Strata Crew", pure_local),
        ("Desktop & Browser Operator", desktop),
    ] {
        let _ = conn.execute(
            "INSERT INTO crews (name, graph_json, created_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(name) DO NOTHING",
            params![name, graph.to_string(), now_iso()],
        );
    }
}

/// Open + seed a database at an explicit path (used by tests and alternate data dirs).
pub fn init_db_at(path: &Path) -> Db {
    let db = Db::open(path).expect("failed to open katana.db");
    seed_providers(&db);
    seed_roster(&db);
    seed_crews(&db);
    db
}

/// Open + seed the database at the resolved data dir.
pub fn init_db() -> Db {
    init_db_at(&data_dir().join("katana.db"))
}
