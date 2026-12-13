//! Native workspace file tools for the Katana orchestrator.
//!
//! Deterministic, jailed, offline tool implementations backing the OpenAI
//! `tools` array (`read_file`, `write_file`, `edit_file`, `list_files`,
//! `glob_files`, `grep_files`). Every path is resolved through [`PathJail`]
//! (Windows-safe canonicalization: `\\?\` stripping, ADS, reserved device
//! names, traversal) and every read/write participates in the shared
//! [`WorkspaceLedger`] (jcode-style stale-read invalidation + per-file write
//! serialization).

pub mod ledger;
pub mod path;
pub mod tools;

pub use ledger::{ReadStamp, WorkspaceLedger};
pub use path::{Jailed, PathError, PathJail};