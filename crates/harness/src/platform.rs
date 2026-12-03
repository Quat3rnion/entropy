//! Execution capabilities fixed by the controller launcher, not by project policy.

use std::path::{Path, PathBuf};

pub const PHONE_REFUSAL: &str =
    "Not available on this phone. Connect to a controller for this tool.";
pub const PHONE_WORKSPACE_NOTICE: &str =
    "Checks cannot run on this phone. Edits stay in the app workspace, and checks show not run.";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Platform {
    #[default]
    Host,
    AndroidLocal,
}

impl Platform {
    pub(crate) fn allows_tool(self, name: &str) -> bool {
        self == Self::Host
            || matches!(
                name,
                "read"
                    | "glob"
                    | "grep"
                    | "attributed_edit"
                    | "git_status"
                    | "git_diff"
                    | "board_inspect"
                    | "session_recover"
                    | "goal_update"
                    | "web_fetch"
                    | "web_search"
                    | "provider_web_search"
                    | "web_lookup"
                    | "ask_operator"
                    | "question"
                    | "render"
                    | "secret_request"
                    | "notify"
                    | "memory"
                    | "dream"
                    | "skills_list"
                    | "skill_view"
                    | "schedule"
                    | "task"
                    | "update_plan"
            )
    }

    pub(crate) fn check_tool(self, name: &str) -> Result<(), String> {
        self.allows_tool(name)
            .then_some(())
            .ok_or_else(|| PHONE_REFUSAL.into())
    }
}

/// The workspace and all of its projects are siblings of the controller's
/// databases, never roots which include secrets or another project's files.
pub(crate) fn private_dir(parent: &Path, name: &str, create: bool) -> Result<PathBuf, String> {
    if name.is_empty() || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        return Err("Invalid phone workspace name.".into());
    }
    let parent = parent.canonicalize().map_err(|err| err.to_string())?;
    let path = parent.join(name);
    if create {
        match std::fs::create_dir(&path) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(err) => return Err(err.to_string()),
        }
    }
    if !std::fs::symlink_metadata(&path).is_ok_and(|meta| meta.is_dir())
        || path.canonicalize().ok().as_deref() != Some(path.as_path())
    {
        return Err("Invalid phone workspace directory.".into());
    }
    Ok(path)
}

pub(crate) fn assert_phone_workspace(state: Option<&Path>, root: &Path) -> Result<(), String> {
    let state = state.ok_or("Missing phone workspace state.")?;
    let canonical = root.canonicalize().map_err(|err| err.to_string())?;
    if !std::fs::symlink_metadata(root).is_ok_and(|meta| meta.is_dir()) {
        return Err("Invalid phone workspace directory.".into());
    }
    if ["workspace", "scratch"].into_iter().any(|name| {
        private_dir(state, name, false)
            .is_ok_and(|parent| canonical.parent() == Some(parent.as_path()))
    }) {
        Ok(())
    } else {
        Err("The folder is outside the phone workspace.".into())
    }
}

#[cfg(target_os = "android")]
pub(crate) fn open_phone_file(root: &Path, relative: &Path) -> std::io::Result<std::fs::File> {
    use rustix::fs::{open, openat, Mode, OFlags};
    use std::path::Component;

    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let mut dir = open(root, flags | OFlags::DIRECTORY, Mode::empty())?;
    let mut parts = relative.components().peekable();
    while let Some(part) = parts.next() {
        if part == Component::CurDir {
            continue;
        }
        let Component::Normal(part) = part else {
            return Err(std::io::ErrorKind::PermissionDenied.into());
        };
        if part.eq_ignore_ascii_case(".git") {
            return Err(std::io::ErrorKind::PermissionDenied.into());
        }
        if parts.peek().is_none() {
            return Ok(openat(dir, part, flags | OFlags::NONBLOCK, Mode::empty())?.into());
        }
        dir = openat(dir, part, flags | OFlags::DIRECTORY, Mode::empty())?;
    }
    Err(std::io::ErrorKind::InvalidInput.into())
}
