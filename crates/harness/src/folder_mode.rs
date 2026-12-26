//! A project folder needs no Git. A folder that is not the root of a Git
//! checkout with a commit runs its cards in the folder itself: the checkpoint
//! store supplies the files before and after, and checks are not clean
//! verification. The controller never initializes or commits in the folder.

use std::path::{Path, PathBuf};

pub(crate) const WORKTREE_FALLBACK: &str = "This project folder is not the root of a Git checkout with a commit, so the card runs in the folder itself, not in a separate worktree.";
pub(crate) const CHECKS_NOTICE: &str = "Checks ran in the project folder, not in a clean copy.";
pub(crate) const LIMITS_NOTICE: &str = "The controller does not show changes outside the project folder, in ignored files, in generated folders, or in files over 2 MiB.";

/// Folders that tools fill. A snapshot of a folder without a Git base skips
/// them, so that they do not use up its size limit.
pub(crate) const GENERATED: &[&str] = &[
    "node_modules",
    "target",
    ".verify-target",
    ".venv",
    "venv",
    "__pycache__",
    ".cache",
];

fn way_out(directory: &Path) -> &'static str {
    let below_a_repository = !directory.join(".git").exists()
        && directory.ancestors().any(|dir| dir.join(".git").exists());
    if below_a_repository {
        "this folder is a subfolder of a repository, so import the repository root"
    } else {
        "commit the project folder first"
    }
}

/// One sentence for a function that needs Git, with the way out.
pub(crate) fn needs_git(function: &str, directory: &Path) -> String {
    format!(
        "{function} needs a Git repository with a commit: {}, or run the card normally.",
        way_out(directory)
    )
}

/// True when the folder is the root of a Git checkout with a commit. A folder
/// whose Git state cannot be read also counts, so that the Git path reports
/// the fault.
pub(crate) fn has_git_base(directory: &Path) -> bool {
    let git = |args: &[&str]| {
        crate::execution::controller_git()
            .current_dir(directory)
            .args(args)
            .output()
    };
    match git(&["rev-parse", "--show-prefix", "--verify", "HEAD"]) {
        Ok(out) if out.status.success() => out.stdout.first() == Some(&b'\n'),
        Ok(_) => {
            // No `.git` here: a plain folder or a subfolder. A branch without
            // a commit: `git init` only.
            directory.join(".git").exists()
                && !git(&["symbolic-ref", "--quiet", "HEAD"]).is_ok_and(|out| out.status.success())
        }
        Err(_) => true,
    }
}

/// `/`, a home folder, a folder above one and a mount root hold far more than
/// a project. A folder without Git must not be one of them: every run scans it.
pub(crate) fn too_wide(directory: &Path) -> bool {
    directory.parent().is_none()
        || home_folders()
            .iter()
            .any(|home| home.starts_with(directory))
        || mount_root(directory)
}

fn home_folders() -> Vec<PathBuf> {
    let mut homes: Vec<PathBuf> = ["HOME", "USERPROFILE"]
        .into_iter()
        .filter_map(std::env::var_os)
        .map(PathBuf::from)
        .collect();
    homes.push("/root".into());
    for parent in ["/home", "/Users", "C:\\Users"] {
        homes.extend(
            std::fs::read_dir(parent)
                .into_iter()
                .flatten()
                .flatten()
                .map(|entry| entry.path()),
        );
    }
    // Accounts of persons can have a home folder in another place.
    if let Ok(accounts) = std::fs::read_to_string("/etc/passwd") {
        for line in accounts.lines() {
            let fields: Vec<_> = line.split(':').collect();
            let person = fields
                .get(2)
                .and_then(|id| id.parse::<u32>().ok())
                .is_some_and(|id| (1000..65534).contains(&id));
            if let Some(home) = fields.get(5).filter(|home| person && **home != "/") {
                homes.push(PathBuf::from(home));
            }
        }
    }
    homes
        .into_iter()
        .filter_map(|home| home.canonicalize().ok())
        .filter(|home| home.parent().is_some())
        .collect()
}

#[cfg(target_os = "linux")]
fn mount_root(directory: &Path) -> bool {
    let Ok(mounts) = std::fs::read_to_string("/proc/self/mountinfo") else {
        return false;
    };
    mounts
        .lines()
        .filter_map(|line| line.split(' ').nth(4))
        .any(|point| Path::new(&point.replace("\\040", " ")) == directory)
}

#[cfg(all(unix, not(target_os = "linux")))]
fn mount_root(directory: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let device = |path: &Path| std::fs::metadata(path).map(|meta| meta.dev()).ok();
    directory
        .parent()
        .is_some_and(|parent| device(parent) != device(directory))
}

#[cfg(not(unix))]
fn mount_root(_: &Path) -> bool {
    false
}

impl crate::controller::Controller {
    /// True when the cards of this project run in a folder without a Git base.
    pub(crate) fn folder_project(&self, project_id: &str) -> bool {
        !self.on_phone()
            && self
                .board
                .project(project_id)
                .ok()
                .and_then(|project| self.workspace_root(&project).ok().flatten())
                .is_some_and(|path| path.is_dir() && !has_git_base(&path))
    }
}

impl crate::controller::Controller {
    pub(crate) fn review_needs_git(&self, project_id: &str) -> String {
        let way = self
            .board
            .project(project_id)
            .ok()
            .and_then(|project| self.workspace_root(&project).ok().flatten())
            .map_or("commit the project folder first", |path| way_out(&path));
        format!("Automatic review needs a Git repository with a commit: {way}. Cards in this project wait for your review; turn on automatic dispatch to start them without you.")
    }

    /// True when the project folder is below a repository and not its root.
    pub(crate) fn subfolder_project(&self, project_id: &str) -> bool {
        self.board
            .project(project_id)
            .ok()
            .and_then(|project| self.workspace_root(&project).ok().flatten())
            .is_some_and(|path| way_out(&path).starts_with("this folder is a subfolder"))
    }
}
