//! Execution capabilities fixed by the controller launcher, not by project policy.
//! Detection gives priority to Android, then Flatpak, AppImage, a container,
//! and finally Linux. A nested launcher cannot override a Flatpak restriction.

use std::{
    path::{Path, PathBuf},
    sync::OnceLock,
};

pub const PHONE_REFUSAL: &str =
    "Not available on this phone. Connect to a controller for this tool.";
pub const PHONE_WORKSPACE_NOTICE: &str =
    "Checks cannot run on this phone. Edits stay in the app workspace, and checks show not run.";
pub(crate) const FLATPAK_REFUSAL: &str =
    "The Flatpak cannot start a worker sandbox. Connect to a remote controller for agent runs.";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Linux,
    Flatpak,
    AppImage,
    Android,
    Container,
    Windows,
    Other,
}

/// Platform features, not the result of probing local binaries or the kernel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlatformCapabilities(Kind);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkerSandbox {
    Bubblewrap,
    RemoteController,
    Unsupported,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShellFamily {
    /// A POSIX shell (`/bin/sh`, `/bin/bash`) runs worker commands.
    Managed,
    /// Windows PowerShell runs worker commands (milestone W2 of the port).
    PowerShell,
    Unavailable,
}

impl ShellFamily {
    /// Whether the controller can start a shell for worker commands. The
    /// refusal paths check for `Unavailable`; everything else can run a
    /// command, just through a different shell.
    pub fn runs_commands(self) -> bool {
        matches!(self, Self::Managed | Self::PowerShell)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Git {
    System,
    Bundled,
}

impl Default for PlatformCapabilities {
    fn default() -> Self {
        Self::detect()
    }
}

impl PlatformCapabilities {
    /// The launcher and library callers share one detection per process.
    pub fn detect() -> Self {
        static PLATFORM: OnceLock<PlatformCapabilities> = OnceLock::new();
        *PLATFORM.get_or_init(|| {
            Self::classify(
                std::env::consts::OS,
                || Path::new("/.flatpak-info").is_file(),
                || std::env::var_os("APPIMAGE").is_some_and(|path| !path.is_empty()),
                || {
                    [
                        "/.dockerenv",
                        "/run/.containerenv",
                        "/run/systemd/container",
                    ]
                    .iter()
                    .any(|path| Path::new(path).is_file())
                },
            )
        })
    }

    fn classify(
        os: &str,
        flatpak: impl FnOnce() -> bool,
        appimage: impl FnOnce() -> bool,
        container: impl FnOnce() -> bool,
    ) -> Self {
        Self(match os {
            "android" => Kind::Android,
            "linux" if flatpak() => Kind::Flatpak,
            "linux" if appimage() => Kind::AppImage,
            "linux" if container() => Kind::Container,
            "linux" => Kind::Linux,
            "windows" => Kind::Windows,
            _ => Kind::Other,
        })
    }

    pub fn worker_sandbox(self) -> WorkerSandbox {
        match self.0 {
            Kind::Flatpak => WorkerSandbox::RemoteController,
            Kind::Android | Kind::Windows | Kind::Other => WorkerSandbox::Unsupported,
            Kind::Linux | Kind::AppImage | Kind::Container => WorkerSandbox::Bubblewrap,
        }
    }

    /// The tool family offered by the controller, not permission to run it.
    pub fn shell_family(self) -> ShellFamily {
        if self.app_private() {
            ShellFamily::Unavailable
        } else if self.0 == Kind::Windows {
            ShellFamily::PowerShell
        } else {
            ShellFamily::Managed
        }
    }

    pub fn git(self) -> Git {
        if self.app_private() {
            Git::Bundled
        } else {
            Git::System
        }
    }

    /// Whether a worker can use a Docker environment when the daemon is ready.
    pub fn docker_workers(self) -> bool {
        !matches!(self.0, Kind::Android | Kind::Flatpak)
    }

    /// An app-private controller needs the app launch token and private roots.
    pub fn app_private(self) -> bool {
        self.0 == Kind::Android
    }

    /// The desktop uses portal notifications instead of the native tray.
    pub fn desktop_portals(self) -> bool {
        self.0 == Kind::Flatpak
    }

    pub(crate) fn remote_worker_refusal(self) -> Option<&'static str> {
        (self.worker_sandbox() == WorkerSandbox::RemoteController).then_some(FLATPAK_REFUSAL)
    }

    #[cfg(test)]
    const fn for_test(kind: Kind) -> Self {
        Self(kind)
    }

    #[cfg(test)]
    pub(crate) const fn linux_for_test() -> Self {
        Self::for_test(Kind::Linux)
    }

    #[cfg(test)]
    pub(crate) const fn android_for_test() -> Self {
        Self::for_test(Kind::Android)
    }

    pub(crate) fn allows_tool(self, name: &str) -> bool {
        self.shell_family().runs_commands()
            || crate::board_tools::WriteTool::find(name).is_some()
            || crate::working_context::is_tool(name)
            || matches!(
                name,
                "read"
                    | "glob"
                    | "grep"
                    | "attributed_edit"
                    | "git_status"
                    | "git_diff"
                    | "board_inspect"
                    | "agent_create"
                    | "agent_edit"
                    | "agent_delete"
                    | "skill_add"
                    | "skill_create"
                    | "skill_import"
                    | "skill_remove"
                    | "mcp_add"
                    | "mcp_remove"
                    | "plugin_add"
                    | "plugin_import"
                    | "plugin_remove"
                    | "session_recover"
                    | "goal_update"
                    | "web_fetch"
                    | "web_search"
                    | "plugin_settings"
                    | "provider_models_list"
                    | "provider_web_search"
                    | "web_lookup"
                    | "ask_operator"
                    | "question"
                    | "render"
                    | "secret_request"
                    | "notify"
                    | "memory"
                    | "dream"
                    | "memory_search"
                    | "skills_list"
                    | "skill_view"
                    | "schedule"
                    | "task"
                    | "update_plan"
                    | "agents_list"
                    | "agent_show"
                    | "tool_catalog"
                    | "settings_show"
                    | "profiles_list"
                    | "profile_show"
                    | "permissions_show"
                    | "usage_show"
                    | "recipes_list"
                    | "providers_list"
                    | "provider_test"
                    | "card_transcript_read"
            )
    }

    pub(crate) fn check_tool(self, name: &str) -> Result<(), String> {
        self.allows_tool(name)
            .then_some(())
            .ok_or_else(|| PHONE_REFUSAL.into())
    }
}

/// Selector for integration tests. Normal builds cannot construct a platform.
#[cfg(feature = "test-platform")]
#[doc(hidden)]
pub enum Platform {
    AndroidLocal,
}

#[cfg(feature = "test-platform")]
impl From<Platform> for PlatformCapabilities {
    fn from(platform: Platform) -> Self {
        match platform {
            Platform::AndroidLocal => Self(Kind::Android),
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn platform_capability_table() {
        use Git::{Bundled, System};
        use ShellFamily::{Managed, PowerShell, Unavailable};
        use WorkerSandbox::{Bubblewrap, RemoteController, Unsupported};

        for (platform, sandbox, shell, git, docker, private, portals) in [
            (Kind::Linux, Bubblewrap, Managed, System, true, false, false),
            (
                Kind::Flatpak,
                RemoteController,
                Managed,
                System,
                false,
                false,
                true,
            ),
            (
                Kind::AppImage,
                Bubblewrap,
                Managed,
                System,
                true,
                false,
                false,
            ),
            (
                Kind::Android,
                Unsupported,
                Unavailable,
                Bundled,
                false,
                true,
                false,
            ),
            (
                Kind::Container,
                Bubblewrap,
                Managed,
                System,
                true,
                false,
                false,
            ),
            (
                Kind::Windows,
                Unsupported,
                PowerShell,
                System,
                true,
                false,
                false,
            ),
        ] {
            let capabilities = PlatformCapabilities::for_test(platform);
            assert_eq!(capabilities.worker_sandbox(), sandbox, "{platform:?}");
            assert_eq!(capabilities.shell_family(), shell, "{platform:?}");
            assert_eq!(capabilities.git(), git, "{platform:?}");
            assert_eq!(capabilities.docker_workers(), docker, "{platform:?}");
            assert_eq!(capabilities.app_private(), private, "{platform:?}");
            assert_eq!(capabilities.desktop_portals(), portals, "{platform:?}");
        }
    }

    #[test]
    fn platform_markers_have_fixed_precedence() {
        for (os, flatpak, appimage, container, expected) in [
            ("android", true, true, true, Kind::Android),
            ("linux", true, true, true, Kind::Flatpak),
            ("linux", false, true, true, Kind::AppImage),
            ("linux", false, false, true, Kind::Container),
            ("linux", false, false, false, Kind::Linux),
            ("windows", false, false, false, Kind::Windows),
        ] {
            assert_eq!(
                PlatformCapabilities::classify(os, || flatpak, || appimage, || container),
                PlatformCapabilities::for_test(expected),
            );
        }
    }
}
