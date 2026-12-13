//! Windows-safe workspace path jail (audit C4).
//!
//! Model-supplied relative paths are normalized and canonicalized against the
//! active workspace root. Rejects `..` traversal, absolute/UNC/drive-letter
//! paths, NTFS Alternate Data Streams (`a.rs:evil`), reserved Windows device
//! names (`CON`, `NUL`, `COM1`..`COM9`, `LPT1`..`LPT9`, incl. `aux.rs`),
//! trailing `.`/` ` (NTFS-normalized-away), and symlink/junction escapes.
//! `dunce::canonicalize` strips the `\\?\` verbatim prefix so canonicalized
//! roots/joins stay Windows-friendly.

use std::fmt;
use std::path::{Component, Path, PathBuf};

/// Why a model-supplied relative path was rejected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PathError {
    /// Empty / whitespace-only input.
    Empty,
    /// Absolute path, UNC share, or drive-letter (`C:`) form.
    Absolute,
    /// Contains a `..` component.
    Traversal,
    /// Reserved Windows device name (`CON`, `NUL`, `aux.rs`, ...).
    WindowsReserved(String),
    /// NTFS Alternate Data Stream (`file.rs:hidden`).
    AltStream,
    /// Segment ends in `.` or ` ` (silently rewritten by NTFS -> escape trick).
    TrailingDotSpace,
    /// Canonical path escapes the jail root (symlink/junction).
    Escapes,
    /// Underlying filesystem error.
    Io(String),
}

impl fmt::Display for PathError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PathError::Empty => write!(f, "empty path"),
            PathError::Absolute => write!(f, "absolute paths are not allowed; use a workspace-relative path"),
            PathError::Traversal => write!(f, "path traversal (`..`) is not allowed"),
            PathError::WindowsReserved(n) => write!(f, "`{n}` uses a reserved Windows device name"),
            PathError::AltStream => write!(f, "NTFS alternate data streams (`:`) are not allowed"),
            PathError::TrailingDotSpace => write!(f, "path segments may not end with `.` or a space"),
            PathError::Escapes => write!(f, "path resolves outside the workspace root"),
            PathError::Io(e) => write!(f, "filesystem error: {e}"),
        }
    }
}

impl std::error::Error for PathError {}

/// A resolved, jailed workspace path.
#[derive(Debug, Clone)]
pub struct Jailed {
    /// Normalized forward-slash relative path (`src/main.rs`).
    pub rel: String,
    /// Case-folded cache/ledger key (lowercase on Windows/macOS).
    pub key: String,
    /// Canonicalized absolute path inside the jail (no `\\?\` prefix).
    pub abs: PathBuf,
    /// Whether the target exists on disk right now.
    pub exists: bool,
}

/// Reserved Windows device names (checked on the stem before the first dot).
const RESERVED: &[&str] = &[
    "con", "prn", "aux", "nul",
    "com1", "com2", "com3", "com4", "com5", "com6", "com7", "com8", "com9",
    "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
];

/// Canonical case-folding key for ledger/lock identity.
pub fn key_for(n: &str) -> String {
    if cfg!(any(windows, target_os = "macos")) {
        n.to_lowercase()
    } else {
        n.to_string()
    }
}

/// Workspace jail. `PathJail::new` canonicalizes the root with `dunce`
/// (strips the Windows `\\?\` verbatim prefix) so every joined path stays
/// canonical.
#[derive(Debug, Clone)]
pub struct PathJail {
    root: PathBuf,
}

impl PathJail {
    pub fn new(root: &Path) -> std::io::Result<Self> {
        std::fs::create_dir_all(root)?;
        Ok(Self {
            root: dunce::canonicalize(root)?,
        })
    }

    /// Build a jail around an already-verified canonical root (no I/O).
    pub fn with_root(root: PathBuf) -> Self {
        Self { root }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }
}

impl PathJail {
    /// Pure lexical normalization + component validation (no filesystem access).
    /// Returns the canonical forward-slash relative path.
    pub fn normalize(rel: &str) -> Result<String, PathError> {
        // Only leading whitespace is tolerated: a trailing `.`/` ` is an NTFS
        // escape trick (`a.rs.` == `a.rs`) and must be rejected, so we don't
        // trim the end.
        let s = rel.trim_start().replace('\\', "/");
        if s.is_empty() {
            return Err(PathError::Empty);
        }
        // Absolute POSIX (`/x`, `//server/share`), verbatim (`?\C:\`), or
        // drive-letter (`C:`, `C:\`, and drive-relative `C:foo`).
        if s.starts_with('/') || s.starts_with("?/") {
            return Err(PathError::Absolute);
        }
        let b = s.as_bytes();
        if b.len() >= 2 && b[1] == b':' && b[0].is_ascii_alphabetic() {
            return Err(PathError::Absolute);
        }
        for seg in s.split('/') {
            match seg {
                "" | "." => continue,
                ".." => return Err(PathError::Traversal),
                _ => {}
            }
            // ADS anywhere in a segment (a.rs:evil, a:.$DATA, ...).
            if seg.contains(':') {
                return Err(PathError::AltStream);
            }
            // NTFS strips trailing dots/spaces -> `a.rs.` == `a.rs`.
            if seg.ends_with('.') || seg.ends_with(' ') {
                return Err(PathError::TrailingDotSpace);
            }
            // Reserved device names (`CON`, `aux.rs`, ...) and Windows-illegal chars.
            let stem = seg.split('.').next().unwrap_or("");
            if RESERVED.contains(&stem.to_ascii_lowercase().as_str())
                || seg.chars().any(|c| matches!(c, '<' | '>' | '"' | '|' | '?' | '*') || (c as u32) < 32)
            {
                return Err(PathError::WindowsReserved(seg.to_string()));
            }
        }
        // Rebuild canonically (drops empty/`.` segments, folds `\` -> `/`).
        let parts: Vec<&str> = s.split('/').filter(|p| !p.is_empty() && *p != ".").collect();
        if parts.is_empty() {
            return Err(PathError::Empty);
        }
        Ok(parts.join("/"))
    }

    /// Resolve a model-supplied relative path inside the jail.
    ///
    /// For non-existent targets the deepest existing ancestor is canonicalized
    /// (so a symlinked ancestor can't smuggle the tail outside), then the
    /// missing tail is re-joined and re-verified against the root.
    pub fn resolve(&self, rel: &str) -> Result<Jailed, PathError> {
        let norm = Self::normalize(rel)?;
        let cand = self.root.join(&norm);
        // Walk up to the deepest existing ancestor, remembering the missing tail.
        let mut existing = cand.as_path();
        let mut tail: Vec<std::ffi::OsString> = Vec::new();
        while !existing.exists() {
            let name = existing
                .file_name()
                .ok_or(PathError::Escapes)?
                .to_os_string();
            tail.push(name);
            existing = existing.parent().ok_or(PathError::Escapes)?;
        }
        let mut abs = dunce::canonicalize(existing).map_err(|e| PathError::Io(e.to_string()))?;
        if !abs.starts_with(&self.root) {
            return Err(PathError::Escapes);
        }
        for t in tail.iter().rev() {
            abs.push(t);
        }
        // Belt-and-braces: no ParentDir and still rooted inside the jail.
        if abs
            .components()
            .any(|c| matches!(c, Component::ParentDir))
            || !abs.starts_with(&self.root)
        {
            return Err(PathError::Escapes);
        }
        let exists = abs.exists();
        Ok(Jailed {
            key: key_for(&norm),
            rel: norm,
            abs,
            exists,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn jail() -> PathJail {
        let dir = std::env::temp_dir().join(format!(
            "katana-jail-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        PathJail::new(&dir).unwrap()
    }

    #[test]
    fn normalize_folds_forms() {
        assert_eq!(PathJail::normalize("src\\main.rs").unwrap(), "src/main.rs");
        assert_eq!(
            PathJail::normalize("./src//./main.rs").unwrap(),
            "src/main.rs"
        );
        assert_eq!(PathJail::normalize(" src/main.rs").unwrap(), "src/main.rs");
    }

    #[test]
    fn normalize_rejects_escapes_and_tricks() {
        assert_eq!(PathJail::normalize("../x.rs"), Err(PathError::Traversal));
        assert_eq!(PathJail::normalize("a/../../x"), Err(PathError::Traversal));
        assert_eq!(PathJail::normalize("/etc/passwd"), Err(PathError::Absolute));
        assert_eq!(PathJail::normalize("C:\\Windows\\x"), Err(PathError::Absolute));
        assert_eq!(PathJail::normalize("C:foo"), Err(PathError::Absolute));
        assert_eq!(PathJail::normalize("?\\C:\\x"), Err(PathError::Absolute));
        assert_eq!(PathJail::normalize("//server/share/x"), Err(PathError::Absolute));
        assert_eq!(PathJail::normalize(""), Err(PathError::Empty));
        assert_eq!(PathJail::normalize("a.rs:evil"), Err(PathError::AltStream));
        assert_eq!(PathJail::normalize("CON"), Err(PathError::WindowsReserved("CON".into())));
        assert_eq!(
            PathJail::normalize("nul.txt"),
            Err(PathError::WindowsReserved("nul.txt".into()))
        );
        assert_eq!(
            PathJail::normalize("src/aux.rs"),
            Err(PathError::WindowsReserved("aux.rs".into()))
        );
        assert_eq!(PathJail::normalize("a.rs."), Err(PathError::TrailingDotSpace));
        assert_eq!(PathJail::normalize("a.rs "), Err(PathError::TrailingDotSpace));
        assert_eq!(
            PathJail::normalize("a<b.rs"),
            Err(PathError::WindowsReserved("a<b.rs".into()))
        );
    }

    #[test]
    fn jail_root_never_verbatim() {
        let j = jail();
        let s = j.root().to_string_lossy().to_string();
        assert!(!s.starts_with("\\\\?\\"), "root kept verbatim prefix: {s}");
    }

    #[test]
    fn resolve_missing_nested_stays_inside() {
        let j = jail();
        let res = j.resolve("new/dir/f.rs").unwrap();
        assert!(!res.exists);
        assert!(res.abs.starts_with(j.root()));
        assert_eq!(res.rel, "new/dir/f.rs");
    }

    #[test]
    fn resolve_existing_file() {
        let j = jail();
        let f = j.root().join("src").join("main.rs");
        std::fs::create_dir_all(f.parent().unwrap()).unwrap();
        std::fs::write(&f, b"fn main() {}").unwrap();
        let res = j.resolve("src/main.rs").unwrap();
        assert!(res.exists);
        assert_eq!(res.abs, dunce::canonicalize(&f).unwrap());
    }

    #[test]
    fn case_keys_fold_on_windows() {
        if cfg!(windows) {
            assert_eq!(key_for("Src/Foo.rs"), key_for("src/foo.rs"));
        }
        let j = jail();
        std::fs::write(j.root().join("src_main.rs"), b"").unwrap();
        assert_eq!(
            j.resolve("Src_Main.rs").unwrap().key,
            j.resolve("src_main.rs").unwrap().key
        );
    }
}