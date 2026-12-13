//! Shared swarm read/write ledger (jcode pattern, audit H5).
//!
//! Every worker records `(agent, file_key) -> ReadStamp` when it reads a file.
//! When any worker writes, every *other* agent's stamp for that file is
//! invalidated, so a subsequent `edit_file` fails with `STALE_READ` and the
//! model must re-read before editing (prevents blind edits over changed
//! content). Per-file async mutexes serialize concurrent writes.

use std::collections::HashMap;
use std::sync::{Arc, Mutex as StdMutex};

/// Fingerprint of file content at read time.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReadStamp {
    /// Hex sha256 of the file bytes.
    pub sha256: String,
    /// Byte length of the file.
    pub len: u64,
}

#[derive(Default)]
struct Inner {
    /// (agent, file_key) -> stamp of the content the agent last saw.
    reads: HashMap<(String, String), ReadStamp>,
    /// file_key -> per-file write mutex (one writer at a time per file).
    locks: HashMap<String, Arc<tokio::sync::Mutex<()>>>,
}

/// Cloneable shared ledger (Arc interior).
#[derive(Clone, Default)]
pub struct WorkspaceLedger {
    inner: Arc<StdMutex<Inner>>,
}

impl WorkspaceLedger {
    /// Record that `agent` read `key` and saw content matching `stamp`.
    pub fn record_read(&self, agent: &str, key: &str, stamp: ReadStamp) {
        self.inner
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .reads
            .insert((agent.to_string(), key.to_string()), stamp);
    }

    /// The stamp `agent` last recorded for `key`, if any.
    pub fn last_read(&self, agent: &str, key: &str) -> Option<ReadStamp> {
        self.inner
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .reads
            .get(&(agent.to_string(), key.to_string()))
            .cloned()
    }

    /// Register a write: refresh the writer's stamp to the new content. Other
    /// agents' stamps are intentionally *retained* (not deleted): they now
    /// mismatch the on-disk sha, so their next mutation fails with
    /// `STALE_READ` (forcing a re-read) instead of the harsher
    /// `FILE_NOT_READ` — the jcode stale-read invalidation contract.
    pub fn on_write(&self, writer: &str, key: &str, new_stamp: ReadStamp) {
        let mut g = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        g.reads.insert((writer.to_string(), key.to_string()), new_stamp);
    }

    /// Per-file async write lock (created lazily, shared by all callers).
    pub fn file_lock(&self, key: &str) -> Arc<tokio::sync::Mutex<()>> {
        self.inner
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .locks
            .entry(key.to_string())
            .or_default()
            .clone()
    }

    /// Drop all state for `key` (e.g. after deleting a file).
    pub fn forget(&self, key: &str) {
        let mut g = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        g.reads.retain(|(_, k), _| k != key);
        g.locks.remove(key);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stamp(s: &str) -> ReadStamp {
        ReadStamp {
            sha256: s.to_string(),
            len: s.len() as u64,
        }
    }

    #[test]
    fn write_invalidates_other_agents_via_stale_stamp() {
        let l = WorkspaceLedger::default();
        l.record_read("agentA", "src/foo.rs", stamp("v1"));
        l.record_read("agentB", "src/foo.rs", stamp("v1"));
        l.record_read("agentA", "src/other.rs", stamp("v1"));
        l.on_write("agentA", "src/foo.rs", stamp("v2"));
        // A keeps the fresh stamp; B's v1 stamp is retained but now stale
        // (sha mismatch vs disk triggers STALE_READ); other files untouched.
        assert_eq!(l.last_read("agentA", "src/foo.rs"), Some(stamp("v2")));
        assert_eq!(l.last_read("agentB", "src/foo.rs"), Some(stamp("v1")));
        assert_eq!(l.last_read("agentA", "src/other.rs"), Some(stamp("v1")));
    }

    #[test]
    fn file_locks_are_shared_per_key() {
        let l = WorkspaceLedger::default();
        let a = l.file_lock("k");
        let b = l.file_lock("k");
        let c = l.file_lock("other");
        assert!(Arc::ptr_eq(&a, &b));
        assert!(!Arc::ptr_eq(&a, &c));
    }

    #[test]
    fn forget_clears_reads_and_locks() {
        let l = WorkspaceLedger::default();
        l.record_read("agentA", "src/foo.rs", stamp("v1"));
        l.forget("src/foo.rs");
        assert_eq!(l.last_read("agentA", "src/foo.rs"), None);
    }
}