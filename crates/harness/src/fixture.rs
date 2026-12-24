//! Disposable Git fixtures and scripted workers for deterministic tests.

use crate::types::{scratch_root, ClaimError, FileClaim, Revision};
use crate::workspace::Workspace;
use std::path::{Path, PathBuf};
use std::process::Output;
use uuid::Uuid;

/// A throwaway repository with a committed baseline and an uncommitted
/// maintainer edit. Removed on drop.
pub struct DisposableRepo {
    pub root: PathBuf,
    /// Owned fixtures delete their tree on drop; wrapped ones never do.
    owned: bool,
}

impl DisposableRepo {
    /// Build a fixture with:
    ///  * a committed baseline (`app.rs`, `parser.rs`, `config.rs`)
    ///  * an uncommitted maintainer edit to `config.rs`
    ///  * scripted workers that operate through the workspace service
    /// Wrap an existing checkout (a card worktree or enrolled project
    /// directory) without creating or owning it. `Drop` does nothing, so the
    /// verifier can read a live directory without deleting it.
    pub fn wrap(directory: PathBuf) -> Self {
        Self {
            root: directory,
            owned: false,
        }
    }

    pub fn new(label: &str) -> Self {
        let base = scratch_root();
        std::fs::create_dir_all(&base).expect("create scratch root");
        let root = base.join(format!("{}-{}", label, Uuid::new_v4()));
        std::fs::create_dir_all(&root).expect("create fixture dir");

        let repo = Self { root, owned: true };
        repo.git(&["init", "-q"]);
        repo.git(&["config", "user.email", "fixture@entropy.local"]);
        repo.git(&["config", "user.name", "Entropy Fixture"]);
        repo.write("app.rs", "pub fn add(a: i32, b: i32) -> i32 { a + b }\n");
        repo.write("parser.rs", "pub fn parse(s: &str) -> usize { s.len() }\n");
        repo.write("config.rs", "pub const MODE: &str = \"base\";\n");
        repo.git(&["add", "."]);
        repo.git(&["commit", "-q", "-m", "baseline"]);

        // The human edit is deliberately left uncommitted in the shared tree.
        repo.write("config.rs", "pub const MODE: &str = \"maintainer\";\n");
        repo
    }

    pub fn path(&self, rel: &str) -> PathBuf {
        self.root.join(rel)
    }

    pub fn write(&self, rel: &str, content: &str) {
        let path = self.path(rel);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("create parent dir");
        }
        std::fs::write(path, content).expect("write fixture file");
    }

    pub fn read(&self, rel: &str) -> String {
        std::fs::read_to_string(self.path(rel)).expect("read fixture file")
    }

    pub fn git(&self, args: &[&str]) -> Output {
        let mut git = if args.starts_with(&["worktree", "add"]) {
            crate::execution::checkout_git(&self.root).expect("inspect Git checkout filters")
        } else {
            crate::execution::controller_git()
        };
        git.args(args).current_dir(&self.root);
        if args.first() == Some(&"worktree") {
            crate::execution::worktree_turn(&self.root, || git.output())
        } else {
            git.output()
        }
        .expect("run git")
    }

    pub fn git_ok(&self, args: &[&str]) {
        let out = self.git(args);
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    /// Revision of the committed baseline file, not the dirty tree.
    pub fn baseline_revision(&self, rel: &str) -> Revision {
        let out = self.git(&["show", &format!("HEAD:{rel}")]);
        assert!(out.status.success(), "no baseline for {rel}");
        crate::types::revision_of(&out.stdout)
    }

    pub fn head(&self) -> String {
        let out = self.git(&["rev-parse", "HEAD"]);
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    }

    /// Dirty-tree content of the maintainer edit, for gate evidence.
    pub fn human_diff(&self) -> String {
        let out = self.git(&["diff", "--", "config.rs"]);
        String::from_utf8(out.stdout).unwrap()
    }

    pub fn workspace(&self) -> Workspace {
        let ws = Workspace::new(self.root.clone());
        ws.protect("config.rs");
        ws
    }
}

impl Drop for DisposableRepo {
    fn drop(&mut self) {
        // A wrapped directory is borrowed, not owned: never delete it. Owned
        // fixtures are created through `new`, which sets owned_root.
        if self.owned {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }
}

/// A worker whose actions are fixed in advance, so tests are deterministic.
#[derive(Debug, Clone)]
pub struct ScriptedWorker {
    pub name: String,
    pub claim_path: String,
    pub edit: &'static str,
}

impl ScriptedWorker {
    pub fn new(name: &str, claim_path: &str, edit: &'static str) -> Self {
        Self {
            name: name.to_string(),
            claim_path: claim_path.to_string(),
            edit,
        }
    }

    /// Claim the configured path and write the configured edit through the
    /// workspace service. Returns the accepted claim.
    pub fn run(&self, ws: &Workspace) -> Result<FileClaim, ClaimError> {
        let claim = ws.claim(&self.claim_path, &self.name)?;
        let path: &Path = &ws.root.join(&self.claim_path);
        std::fs::write(path, self.edit)
            .map_err(|e| ClaimError::Io(format!("write {}: {e}", self.claim_path)))?;
        Ok(claim)
    }
}
