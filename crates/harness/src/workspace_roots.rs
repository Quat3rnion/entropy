//! Owner-eligible host roots for the Managed workspace mode.
//!
//! The owner lists the host directories that workspace grants may mount.
//! Grants live in each project's settings and must fall under one of these
//! roots. This store is controller-level and Admin-only; it is a small
//! JSON file of its own, never part of the board database.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Upper bound on the owner's list; grants stay reviewable.
pub const MAX_ROOTS: usize = 64;

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Saved {
    roots: Vec<PathBuf>,
}

pub struct Store {
    path: PathBuf,
    lock: Mutex<()>,
}

impl Store {
    pub fn open(state: &Path) -> Result<Self, String> {
        std::fs::create_dir_all(state).map_err(|err| err.to_string())?;
        Ok(Self {
            path: state.join("workspace-roots.json"),
            lock: Mutex::new(()),
        })
    }

    /// The eligible host roots, canonical and in owner order.
    pub fn list(&self) -> Result<Vec<PathBuf>, String> {
        let _guard = self.lock.lock().map_err(|err| err.to_string())?;
        self.read()
    }

    /// Replace the eligible roots. Every entry must be an existing absolute
    /// directory; stored entries are canonical and deduplicated. An empty
    /// list clears the store, which then refuses every grant.
    pub fn replace(&self, roots: &[PathBuf]) -> Result<Vec<PathBuf>, String> {
        if roots.len() > MAX_ROOTS {
            return Err(format!("at most {MAX_ROOTS} eligible host roots"));
        }
        let _guard = self.lock.lock().map_err(|err| err.to_string())?;
        let mut canonical = Vec::new();
        for root in roots {
            if !root.is_absolute() {
                return Err(format!(
                    "eligible host root {} must be an absolute path",
                    root.display()
                ));
            }
            let root = root
                .canonicalize()
                .map_err(|err| format!("eligible host root {}: {err}", root.display()))?;
            if !root.is_dir() {
                return Err(format!(
                    "eligible host root {} is not a directory",
                    root.display()
                ));
            }
            if !canonical.contains(&root) {
                canonical.push(root);
            }
        }
        let saved = Saved {
            roots: canonical.clone(),
        };
        let text = serde_json::to_string_pretty(&saved).map_err(|err| err.to_string())?;
        let staging = self.path.with_extension("json.staging");
        std::fs::write(&staging, format!("{text}\n")).map_err(|err| err.to_string())?;
        std::fs::rename(&staging, &self.path).map_err(|err| err.to_string())?;
        Ok(canonical)
    }

    fn read(&self) -> Result<Vec<PathBuf>, String> {
        match std::fs::read_to_string(&self.path) {
            Ok(text) => serde_json::from_str::<Saved>(&text)
                .map(|saved| saved.roots)
                .map_err(|err| format!("read {}: {err}", self.path.display())),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(err) => Err(format!("read {}: {err}", self.path.display())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Store;
    use std::path::PathBuf;

    #[test]
    fn roots_round_trip_and_validate() {
        let state = crate::fixture::DisposableRepo::new("workspace-roots");
        let store = Store::open(&state.root.join("state")).unwrap();
        assert!(store.list().unwrap().is_empty());
        let dir = state.path("roots");
        std::fs::create_dir_all(&dir).unwrap();
        let stored = store
            .replace(&[dir.clone(), dir.clone(), state.root.clone()])
            .unwrap();
        assert_eq!(stored.len(), 2, "duplicates collapse");
        assert_eq!(store.list().unwrap(), stored);
        // Relative and missing paths are refused; the stored list survives.
        assert!(store.replace(&[PathBuf::from("relative")]).is_err());
        assert!(store
            .replace(&[PathBuf::from("/nonexistent/root/xyzzy")])
            .is_err());
        assert_eq!(store.list().unwrap(), stored);
        // An empty replacement clears the store.
        assert!(store.replace(&[]).unwrap().is_empty());
        assert!(store.list().unwrap().is_empty());
    }
}
