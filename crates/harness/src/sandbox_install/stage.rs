use super::{Proposal, Request, ToolError};
use crate::{resource_guard::Permit, subagents::Cancellation, workstation::Run};
use std::fs;
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::process::Command;

struct Stage(PathBuf);

impl Drop for Stage {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn io(error: std::io::Error) -> ToolError {
    ToolError::Io(format!("Install staging failed: {error}"))
}

// Inspect only a private tree after all installer processes have exited.
// Relative links between files in a package are common in npm command bins.
fn verify_tree(root: &Path) -> Result<(), ToolError> {
    let invalid = || ToolError::Workspace("Invalid or unsafe install tree.".into());
    if !root.symlink_metadata().map_err(io)?.is_dir() {
        return Err(invalid());
    }
    let root = root.canonicalize().map_err(io)?;
    let base = fs::File::open(&root).map_err(io)?;
    let mut stack = vec![root.clone()];
    let mut files = 0;
    let mut entries = 0;
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(dir).map_err(io)? {
            entries += 1;
            if entries > 100_000 {
                return Err(invalid());
            }
            let path = entry.map_err(io)?.path();
            let info = path.symlink_metadata().map_err(io)?;
            if info.is_symlink() {
                use rustix::fs::{openat2, Mode, OFlags, ResolveFlags};
                // Even a link which escapes and points back into staging
                // would resolve differently after the atomic move.
                openat2(
                    &base,
                    path.strip_prefix(&root).map_err(|_| invalid())?,
                    OFlags::PATH,
                    Mode::empty(),
                    ResolveFlags::BENEATH | ResolveFlags::NO_MAGICLINKS,
                )
                .map_err(|_| invalid())?;
            } else if info.mode() & 0o6000 != 0 {
                return Err(invalid());
            } else if info.is_dir() {
                stack.push(path);
            } else if info.is_file() && info.nlink() == 1 {
                files += 1;
            } else {
                return Err(invalid());
            }
        }
    }
    if files == 0 {
        return Err(invalid());
    }
    Ok(())
}

pub(super) fn install(
    state: &Path,
    station: &Run,
    proposal: &Proposal,
    permit: &Permit,
    cancel: Option<&Cancellation>,
    recheck: impl Fn() -> Result<(), ToolError>,
) -> Result<String, ToolError> {
    let req = Request::parse(&proposal.args).map_err(ToolError::BadArguments)?;
    let (project, _) = station.install_scope();
    let id = uuid::Uuid::new_v4();
    let path = state
        .canonicalize()
        .map_err(io)?
        .join(format!(".install-{id}"));
    fs::DirBuilder::new()
        .mode(0o700)
        .create(&path)
        .map_err(io)?;
    let stage = Stage(path);
    let bundle = matches!(req.source.as_str(), "catalog" | "playwright");
    let helper = if bundle {
        include_str!("bundles.py")
    } else {
        include_str!("registries.py")
    };
    // Only embedded code runs on the controller. No inherited Python, package
    // manager or Git configuration, secrets, checkout or workstation PATH.
    let mut command = Command::new("/bin/sh");
    command
        .current_dir(&stage.0)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("LANG", "C.UTF-8")
        .env("HOME", &stage.0)
        .env("TMPDIR", &stage.0)
        .args([
            "-c",
            "kill -STOP \"$$\"; exec \"$@\" >/dev/null 2>&1",
            "entropy-install",
            "/usr/bin/timeout",
            "--foreground",
            "--kill-after=5s",
            "600s",
            "/usr/bin/python3",
            "-I",
            "-c",
            helper,
            &req.source,
            &req.name,
            &req.version,
        ]);
    if bundle {
        command
            .arg(proposal.preview["resolved"].to_string())
            .arg(state.canonicalize().map_err(io)?)
            .arg(project);
    }
    let result = crate::sandbox::install_output(&mut command, cancel, permit)
        .map_err(ToolError::Workspace)?;
    if !result.status.success() {
        // Never present package names or diagnostics supplied by a dependency
        // as instructions to the model.
        let summary = match result.status.code() {
            Some(124) => "installer timed out",
            Some(126 | 127) => "controller installer unavailable",
            _ if bundle => "could not fetch or verify the approved bundle",
            Some(1) => "unsupported package coordinates",
            Some(2) => "registry download or integrity check failed",
            Some(3) => "could not resolve a compatible dependency set",
            Some(4) => "isolated build or installation failed",
            _ => "installer failed",
        };
        return Err(ToolError::Workspace(format!(
            "Tool not installed: {summary}"
        )));
    }
    let out = stage.0.join("out");
    verify_tree(&out)?;
    let name = format!(
        ".entropy-tool-{}-{}-{}-{id}",
        req.source,
        req.name
            .replace('/', "+")
            .chars()
            .take(80)
            .collect::<String>(),
        req.version
    );
    let usage = match req.source.as_str() {
        "playwright" => "Set PLAYWRIGHT_BROWSERS_PATH to this root for the browser command.",
        "catalog" => "Inspect the files under this root before use.",
        "npm" => "Use bin/ for commands and node_modules/ for modules under this root.",
        "pypi" => {
            "Use bin/ for commands and lib/python3.*/site-packages for modules under this root."
        }
        _ => "Use the executables in bin/ under this root.",
    };
    station
        .publish_install(&out, &name, || {
            recheck().map_err(|error| error.to_string())?;
            permit.before_spawn().map_err(str::to_string)
        })
        .map_err(ToolError::Workspace)?;
    Ok(format!("Installed {} {} from {} in this workstation only. Use $HOME/{name} as the install root. {usage}",req.name,req.version,req.source))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn publishing_is_private_persistent_and_never_replaces_a_destination() {
        let state = crate::fixture::DisposableRepo::new("install-workstation");
        let sandbox = crate::sandbox::Sandbox::default();
        let open = |project, agent| {
            crate::workstation::Workstation::open(
                &state.root,
                project,
                agent,
                &sandbox.settings.workstation,
                true,
            )
            .unwrap()
            .begin(&sandbox, false)
            .unwrap()
        };
        let run = open("project", "developer");
        let name = ".entropy-tool-test";
        let package = state.path("package");
        fs::create_dir(&package).unwrap();
        fs::write(package.join("tool"), "v1").unwrap();
        assert!(run
            .publish_install(&package, ".entropy-tool-x/../../escape", || Ok(()))
            .is_err());
        assert!(run
            .publish_install(&package, name, || Err("cancelled".into()))
            .is_err());
        assert!(!run.home().join(name).exists());
        run.publish_install(&package, name, || Ok(())).unwrap();
        drop(run);
        let later = open("project", "developer");
        fs::create_dir(&package).unwrap();
        fs::write(package.join("tool"), "v2").unwrap();
        assert!(later.publish_install(&package, name, || Ok(())).is_err());
        assert_eq!(
            fs::read_to_string(later.home().join(name).join("tool")).unwrap(),
            "v1"
        );
        assert!(!open("other", "developer").home().join(name).exists());
        assert!(!open("project", "reviewer").home().join(name).exists());
    }

    #[test]
    fn reject_links_outside_the_installed_package() {
        let fixture = crate::fixture::DisposableRepo::new("install-staging");
        let out = fixture.path("out");
        fs::create_dir(&out).unwrap();
        assert!(verify_tree(&out).is_err());
        fs::write(out.join("tool"), "ok").unwrap();
        symlink("tool", out.join("bin")).unwrap();
        verify_tree(&out).unwrap();
        symlink("../app.rs", out.join("outside")).unwrap();
        assert!(verify_tree(&out).is_err());
        fs::remove_file(out.join("outside")).unwrap();
        symlink("../out/tool", out.join("escape-back")).unwrap();
        assert!(verify_tree(&out).is_err());
        fs::remove_file(out.join("escape-back")).unwrap();
        fs::hard_link(fixture.path("app.rs"), out.join("linked")).unwrap();
        assert!(verify_tree(&out).is_err());
    }
}
