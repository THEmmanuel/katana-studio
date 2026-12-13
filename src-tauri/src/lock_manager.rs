//! Resource Lock Manager (Step 11): fine-grained leases so parallel swarm
//! workers, external IDE clients, and Desktop Operator tasks never clash.
//!
//! Resource keys:
//! - `file:<normalized_relative_path>` — one writer per file,
//! - `symbol:<path>::<symbol_name>` — advisory symbol locks,
//! - `desktop:io` — hardware mutex (one Desktop Operator at a time).
//!
//! Leases carry a TTL (default 60s) with heartbeat renewal during active
//! streaming; an RAII [`LeaseGuard`] releases on worker finish, error, or
//! watchdog timeout so dead workers never leave stale locks. Expired leases
//! are pruned lazily on every access.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Mutex as StdMutex, MutexGuard, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;
use serde_json::json;
use crate::events::{EventBus, OrchEvent};

/// Default lease TTL (heartbeat renewal extends it during active streaming).
pub const DEFAULT_TTL_MS: i64 = 60_000;

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Workspace used to snapshot lease base contents for 3-way merges.
static WS: StdMutex<Option<PathBuf>> = StdMutex::new(None);

/// Event bus for live `LocksUpdated` broadcasts (wired at engine build).
static BUS: OnceLock<EventBus> = OnceLock::new();

/// Wire the shared event bus once (engine build time).
pub fn init_bus(bus: &EventBus) {
    let _ = BUS.set(bus.clone());
}

fn broadcast_locks(summary: String) {
    if let Some(b) = BUS.get() {
        b.emit(OrchEvent::LocksUpdated {
            summary: Some(summary),
        });
    }
}

/// Record the active workspace (called from `context_engine::resolve_workspace`).
pub fn init_workspace(ws: &PathBuf) {
    if let Ok(mut g) = WS.lock() {
        *g = Some(ws.clone());
    }
}

fn workspace() -> Option<PathBuf> {
    WS.lock().ok().and_then(|g| g.clone())
}

/// Normalize a workspace-relative path: strips leading `./` or `.\`, converts
/// `\` -> `/`, drops a leading `/`. Single source of truth for file keys.
pub fn normalize_file_key(rel: &str) -> String {
    let mut s = rel.trim().replace('\\', "/");
    while s.starts_with("./") {
        s = s[2..].to_string();
    }
    if s.starts_with('/') {
        s = s[1..].to_string();
    }
    s
}

/// Canonical `file:` resource key for a workspace-relative path.
pub fn file_key(rel: &str) -> String {
    format!("file:{}", normalize_file_key(rel))
}

/// A live lease row.
#[derive(Clone, Debug)]
pub struct Lease {
    pub id: String,
    pub resource_key: String,
    pub holder_id: String,
    pub holder_model: String,
    pub ticket_id: String,
    pub base_sha256: String,
    /// Snapshot of the file content at acquisition (base blob for merges).
    pub base_snapshot: Option<PathBuf>,
    pub acquired_at: i64,
    pub expires_at: i64,
}

/// Serializable view of a held lease (GET /api/locks + LocksUpdated events).
#[derive(Clone, Debug, Serialize)]
pub struct ActiveLock {
    pub id: String,
    pub resource_key: String,
    pub holder_id: String,
    pub holder_model: String,
    pub ticket_id: String,
    pub remaining_ttl_ms: i64,
}

impl From<&Lease> for ActiveLock {
    fn from(l: &Lease) -> Self {
        Self {
            id: l.id.clone(),
            resource_key: l.resource_key.clone(),
            holder_id: l.holder_id.clone(),
            holder_model: l.holder_model.clone(),
            ticket_id: l.ticket_id.clone(),
            remaining_ttl_ms: (l.expires_at - now_ms()).max(0),
        }
    }
}

/// Who holds a contested resource + remaining TTL.
#[derive(Clone, Debug, Serialize)]
pub struct ConflictInfo {
    pub resource_key: String,
    pub holder_id: String,
    pub holder_model: String,
    pub ticket_id: String,
    pub remaining_ttl_ms: i64,
}

/// Thread-safe lease table. Cloning shares the same table (Arc interior).
#[derive(Clone, Default)]
pub struct LockManager {
    table: std::sync::Arc<StdMutex<HashMap<String, Lease>>>,
}

impl std::fmt::Debug for LockManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LockManager")
            .field("held", &self.active_locks().len())
            .finish()
    }
}

impl LockManager {
    pub fn new() -> Self {
        Self::default()
    }

    fn table(&self) -> MutexGuard<'_, HashMap<String, Lease>> {
        self.table.lock().expect("lock table poisoned")
    }

    /// Drop expired leases (lazy TTL enforcement).
    fn prune(&self) {
        let now = now_ms();
        self.table().retain(|_, l| l.expires_at > now);
    }

    /// Try to acquire `resource_key`. On contention returns who holds it,
    /// which model they use, and the remaining TTL. The returned
    /// [`LeaseGuard`] releases the lease on Drop (worker finish/error/watchdog).
    pub fn try_acquire(
        &self,
        resource_key: &str,
        holder_id: &str,
        holder_model: &str,
        ticket_id: &str,
        base_hash: &str,
    ) -> Result<LeaseGuard, ConflictInfo> {
        self.prune();
        // Canonicalize file keys so "./x", ".\x" and "/x" all map to one lease.
        let key = if resource_key.starts_with("file:") {
            file_key(&resource_key[5..])
        } else {
            resource_key.to_string()
        };
        let mut table = self.table();
        if let Some(existing) = table.get(&key) {
            let same_holder = existing.holder_id == holder_id;
            if !same_holder {
                return Err(ConflictInfo {
                    resource_key: key.clone(),
                    holder_id: existing.holder_id.clone(),
                    holder_model: existing.holder_model.clone(),
                    ticket_id: existing.ticket_id.clone(),
                    remaining_ttl_ms: (existing.expires_at - now_ms()).max(0),
                });
            }
            // Same holder re-acquiring = heartbeat renewal.
            let l = table.get_mut(&key).expect("key present");
            l.expires_at = now_ms() + DEFAULT_TTL_MS;
            return Ok(LeaseGuard {
                id: l.id.clone(),
                mgr: self.clone(),
            });
        }
        // Snapshot the base content for file leases (3-way merge base blob).
        let base_snapshot = snapshot_base(&key, base_hash);
        let id = format!("lease-{}", uuid::Uuid::new_v4());
        let lease = Lease {
            id: id.clone(),
            resource_key: key.clone(),
            holder_id: holder_id.to_string(),
            holder_model: holder_model.to_string(),
            ticket_id: ticket_id.to_string(),
            base_sha256: base_hash.to_string(),
            base_snapshot,
            acquired_at: now_ms(),
            expires_at: now_ms() + DEFAULT_TTL_MS,
        };
        table.insert(key.clone(), lease);
        drop(table);
        broadcast_locks(format!("acquired {key} by {holder_id}"));
        Ok(LeaseGuard {
            id,
            mgr: self.clone(),
        })
    }

    /// Clone a live lease row by id (used to keep merge-base info alive).
    pub fn get_by_id(&self, id: &str) -> Option<Lease> {
        self.prune();
        self.table().values().find(|l| l.id == id).cloned()
    }

    /// Heartbeat renewal during active streaming.
    pub fn renew(&self, lease_id: &str) -> bool {
        let mut table = self.table();
        if let Some(l) = table.values_mut().find(|l| l.id == lease_id) {
            l.expires_at = now_ms() + DEFAULT_TTL_MS;
            true
        } else {
            false
        }
    }

    /// Release a lease explicitly (also happens via LeaseGuard Drop).
    pub fn release(&self, lease_id: &str) -> bool {
        let mut table = self.table();
        let found = table
            .values()
            .find(|l| l.id == lease_id)
            .map(|l| l.resource_key.clone());
        let did = match found {
            Some(k) => table.remove(&k).is_some(),
            None => false,
        };
        drop(table);
        if did {
            broadcast_locks(format!("released {lease_id}"));
        }
        did
    }

    /// Currently held (non-expired) leases.
    pub fn active_locks(&self) -> Vec<ActiveLock> {
        self.prune();
        let mut out: Vec<ActiveLock> = self
            .table()
            .values()
            .map(ActiveLock::from)
            .collect();
        out.sort_by(|a, b| a.resource_key.cmp(&b.resource_key));
        out
    }

    /// Lease currently holding a `file:` key (used by the merge guard).
    pub fn get_by_file(&self, rel_path: &str) -> Option<Lease> {
        self.prune();
        let key = file_key(rel_path);
        self.table().get(&key).cloned()
    }

    /// JSON view for GET /api/locks.
    pub fn json(&self) -> serde_json::Value {
        json!({ "locks": self.active_locks() })
    }
}

/// Copy the current disk content of a `file:` lease into
/// `.katana/merge_base/<sha8>_<name>` so 3-way merges survive restarts.
fn snapshot_base(resource_key: &str, base_hash: &str) -> Option<PathBuf> {
    let rel = normalize_file_key(resource_key.strip_prefix("file:")?);
    let ws = workspace()?;
    let src = ws.join(&rel);
    let content = std::fs::read(&src).ok()?;
    let dir = ws.join(".katana").join("merge_base");
    let _ = std::fs::create_dir_all(&dir);
    let safe = rel.replace(['/', '\\'], "_");
    let path = dir.join(format!(
        "{}_{}",
        &base_hash.chars().take(8).collect::<String>(),
        safe
    ));
    std::fs::write(&path, &content).ok()?;
    Some(path)
}

/// RAII lease guard: releases the lease when the worker finishes, errors, or
/// is dropped by a watchdog timeout — dead workers never leave stale locks.
#[derive(Debug)]
pub struct LeaseGuard {
    pub id: String,
    mgr: LockManager,
}

impl Drop for LeaseGuard {
    fn drop(&mut self) {
        self.mgr.release(&self.id);
    }
}