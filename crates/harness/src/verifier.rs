//! Clean verifier: reconstruct only this card's patch, run the regression on
//! the base revision and then on the candidate, and name each revision tested.

use crate::attribution::Delta;
use crate::fixture::DisposableRepo;
use crate::sandbox::Sandbox;
use crate::types::Revision;
use crate::workspace::Workspace;
use std::path::{Path, PathBuf};
use std::process::Command;
use uuid::Uuid;
pub(crate) mod target_seed;
mod web_paths;

pub(crate) const WEB_CHECK: &str = "cd web && npm test && npm run build";

pub(crate) fn inputs(state: &Path, project: &str) -> Option<PathBuf> {
    let config = std::fs::read_to_string(state.join("verification-inputs.json")).ok()?;
    let paths: std::collections::BTreeMap<String, PathBuf> = serde_json::from_str(&config).ok()?;
    let path = paths.get(project)?;
    (path.is_absolute() && path.is_dir() && path.canonicalize().ok().as_ref() == Some(path))
        .then(|| path.clone())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckOutcome {
    NotRun,
    Failed,
    Passed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verification {
    pub card_id: String,
    pub base_revision: Revision,
    pub candidate_revision: Revision,
    pub regression_command: String,
    pub base: CheckOutcome,
    pub candidate: CheckOutcome,
    pub shared_tree: CheckOutcome,
    pub dirty_false_positive: bool,
    pub sandbox_notices: Vec<String>,
}

#[derive(Default)]
pub(crate) struct FailedExcerpts {
    pub web_checks: Option<(CheckOutcome, CheckOutcome)>,
    /// Bounded failure excerpt of the base check, as before.
    pub base: String,
    /// Bounded failure excerpt of the candidate check, as before.
    pub candidate: String,
    /// Full redacted output of every check phase that ran, keyed by phase
    /// name: `base`, `candidate` and `shared_tree`. Unlike the bounded
    /// failure excerpts above, each phase keeps its complete output on
    /// success and on failure alike.
    pub logs: Vec<(&'static str, String)>,
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub(crate) struct CandidatePatch {
    pub text: String,
    pub truncated: bool,
}

/// Only the independent verifier can use this host opt-in. A profile's
/// commands always retain their original restrictions. The runner still
/// checks the linked checkout and every trust exclusion for each phase.
pub(crate) fn card_verifier(mut sandbox: Sandbox, project_mode: crate::sandbox::Mode) -> Sandbox {
    if project_mode == crate::sandbox::Mode::Off
        && sandbox.settings.verification_command()
            == crate::policy::ProjectPolicy::DEFAULT_REVIEW_CHECK
        && sandbox.trusted_checkout.is_some()
        && sandbox.specialist_restricted()
        && sandbox.verification_inputs.as_ref().is_some_and(|inputs| {
            inputs
                .join("trusted-specialist-verification")
                .symlink_metadata()
                .is_ok_and(|m| m.is_file())
        })
    {
        // Specialist profiles force Required everywhere except a trusted link.
        sandbox.settings.sandbox.mode = project_mode;
    }
    sandbox
}

fn extended_check(dir: &Path, command: &str, sandbox: &Sandbox) -> bool {
    command == crate::policy::ProjectPolicy::DEFAULT_REVIEW_CHECK
        && sandbox.trusted_worktree(dir)
        && sandbox.verification_inputs.as_ref().is_some_and(|inputs| {
            inputs
                .join("cargo-check-30m")
                .symlink_metadata()
                .is_ok_and(|m| m.is_file())
        })
}

/// The start of the notice that a check failed with little free disk space.
/// Only [`note_low_disk`] writes it, from the controller's own measurement.
pub(crate) const LOW_DISK: &str = "Low disk space when the check failed";

/// Below this, a failed check can be the fault of a full disk.
const MIN_FREE_BYTES: u64 = 256 * 1024 * 1024;

#[cfg(test)]
thread_local! {
    /// Test seam: the free bytes that the controller measures.
    static FREE_BYTES: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
}

/// The free space for this user on the file system of `path`.
fn free_bytes(path: &Path) -> Option<u64> {
    #[cfg(test)]
    if let Some(bytes) = FREE_BYTES.get() {
        return Some(bytes);
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let path = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
        let mut stat = std::mem::MaybeUninit::<libc::statvfs>::uninit();
        // SAFETY: `path` ends with NUL and `stat` has room for the result,
        // which is read only when the call succeeds.
        let stat = unsafe {
            if libc::statvfs(path.as_ptr(), stat.as_mut_ptr()) != 0 {
                return None;
            }
            stat.assume_init()
        };
        #[allow(clippy::unnecessary_cast)]
        Some((stat.f_bavail as u64).saturating_mul(stat.f_frsize as u64))
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        None
    }
}

/// Measure at the failure, before the check's files are removed.
fn note_low_disk(dir: &Path, notices: &mut Vec<String>) {
    if notices.iter().any(|notice| notice.starts_with(LOW_DISK)) {
        return;
    }
    let scratch = free_bytes(&crate::types::scratch_root());
    let work = free_bytes(dir);
    if [scratch, work]
        .into_iter()
        .flatten()
        .any(|bytes| bytes < MIN_FREE_BYTES)
    {
        let show = |bytes: Option<u64>| {
            bytes.map_or_else(|| "unknown".into(), |b| format!("{} MiB", b >> 20))
        };
        notices.push(format!(
            "{LOW_DISK}: {} free for scratch files, {} free for the check directory",
            show(scratch),
            show(work)
        ));
    }
}

/// The private `TMPDIR` of one check. It is removed when the check ends.
struct CheckTmp(PathBuf);

impl CheckTmp {
    fn new() -> std::io::Result<Self> {
        let root = crate::types::scratch_root();
        std::fs::create_dir_all(&root)?;
        let mut builder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        loop {
            // Short: a test suite creates Unix sockets below this path.
            let id = Uuid::new_v4().simple().to_string();
            let path = root.join(format!("vt-{}", &id[..8]));
            match builder.create(&path) {
                Ok(()) => return Ok(Self(path)),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
        }
    }
}

impl Drop for CheckTmp {
    fn drop(&mut self) {
        if let Err(error) = crate::execution::remove_private_dir(&self.0) {
            eprintln!(
                "Could not remove the check temporary directory {}: {error}",
                self.0.display()
            );
        }
    }
}

/// No check is configured and the default does not fit the project.
pub(crate) const NO_DEFAULT_CHECK: &str =
    "No check is set for this project, and the project root has no Cargo.toml. Nothing was run.";

/// Cargo without a manifest in the root searches the parent folders and can
/// build a foreign workspace.
const NO_MANIFEST: &str = "The project root has no Cargo.toml, so the Cargo check was not run. Set a check command that fits the project.";

fn cargo_without_manifest(command: &str, dir: &Path) -> bool {
    command.trim_start().starts_with("cargo ")
        && !command.contains("--manifest-path")
        && !dir.join("Cargo.toml").is_file()
}

/// The command that a check of this root runs, or none when it runs nothing.
pub(crate) fn running_check<'a>(
    settings: &'a crate::sandbox::ProjectSettings,
    root: &Path,
) -> Option<&'a str> {
    Some(settings.verification_command()).filter(|command| !cargo_without_manifest(command, root))
}

fn run(
    dir: &std::path::Path,
    command: &str,
    sandbox: &Sandbox,
    notices: &mut Vec<String>,
    cancel: Option<&crate::subagents::Cancellation>,
) -> (CheckOutcome, String, String) {
    if cargo_without_manifest(command, dir) {
        let reason = if sandbox.settings.verification_command.is_none() {
            NO_DEFAULT_CHECK
        } else {
            NO_MANIFEST
        };
        notices.push(reason.into());
        return (CheckOutcome::NotRun, reason.into(), reason.into());
    }
    if notices
        .iter()
        .any(|n| n == crate::resource_guard::HOLD_TIMEOUT)
    {
        let reason = "Skipped after an earlier verification phase exceeded its resource hold.";
        return (CheckOutcome::NotRun, reason.into(), reason.into());
    }
    // A per-checkout cargo target dir keeps artifacts from one verification
    // from satisfying another's fingerprints (same package name, shared
    // target dir => cargo skips compilation and stale binaries pass).
    let script = if command == crate::policy::ProjectPolicy::DEFAULT_REVIEW_CHECK
        && !sandbox.trusted_worktree(dir)
        && sandbox.verification_root().is_some()
    {
        // Probe before running any project code. A failed test is never retried.
        format!("exec 2>&1\nexport CARGO_PROFILE_TEST_DEBUG=0\nif [ -x /tmp/sccache ] && /tmp/sccache --start-server; then export RUSTC_WRAPPER=/tmp/sccache CARGO_INCREMENTAL=0; fi\n{command}")
    } else {
        format!("exec 2>&1\n{command}")
    };
    // Keep the exact permit through result classification. A program can
    // exit 124 itself, so its status alone cannot establish a guard timeout.
    let mut scoped = sandbox.clone();
    let tmp = match CheckTmp::new() {
        Ok(tmp) => tmp,
        Err(error) => {
            let error = format!("create the check temporary directory: {error}");
            notices.push(error.clone());
            return (CheckOutcome::NotRun, error.clone(), error);
        }
    };
    scoped.check_tmp = Some(tmp.0.clone());
    if extended_check(dir, command, sandbox) {
        scoped.resources = scoped
            .resources
            .map(|scope| scope.explicit("build", false, Some(1800)));
    }
    let sandbox = match scoped.prepare_command("sh", &["-c", &script]) {
        Ok(sandbox) => sandbox,
        Err(error) => {
            let excerpt = output_tail(&error);
            notices.push(excerpt.clone());
            return (CheckOutcome::NotRun, excerpt, redacted_log(&error));
        }
    };
    if command == crate::policy::ProjectPolicy::DEFAULT_REVIEW_CHECK {
        if let Err(error) = sandbox.seed_target(dir, ".verify-target") {
            notices.push(error.clone());
            return (
                CheckOutcome::NotRun,
                output_tail(&error),
                redacted_log(&error),
            );
        }
    }
    match sandbox.run_interruptible(
        dir,
        "sh",
        &["-c", &script],
        &[],
        None,
        ".verify-target",
        cancel,
    ) {
        Ok(out) => {
            let stdout = String::from_utf8_lossy(&out.output.stdout);
            let stderr = String::from_utf8_lossy(&out.output.stderr);
            let combined = format!("{stdout}\n{stderr}");
            if sandbox
                .resource_permit
                .as_ref()
                .is_some_and(|p| p.timed_out())
            {
                let reason = crate::resource_guard::HOLD_TIMEOUT;
                notices.push(reason.into());
                return (
                    CheckOutcome::NotRun,
                    reason.into(),
                    redacted_log(&format!("{combined}\n{reason}")),
                );
            }
            if let Some(reason) = out.interrupted {
                notices.push(reason.into());
                return (CheckOutcome::NotRun, reason.into(), redacted_log(&combined));
            }
            if let Some(reason) = out.unconfined {
                notices.push(format!("unconfined: {reason}"));
            }
            if out.output.status.success() {
                (CheckOutcome::Passed, String::new(), redacted_log(&combined))
            } else {
                note_low_disk(dir, notices);
                (
                    CheckOutcome::Failed,
                    output_tail(&combined),
                    redacted_log(&combined),
                )
            }
        }
        Err(err) => {
            note_low_disk(dir, notices);
            let excerpt = output_tail(&err);
            notices.push(excerpt.clone());
            (
                CheckOutcome::NotRun,
                excerpt,
                crate::traces::TraceStore::redact(&err),
            )
        }
    }
}

/// The complete redacted output of one check phase, without the bounded
/// tail cut that `output_tail` applies to failure excerpts.
fn redacted_log(text: &str) -> String {
    crate::traces::TraceStore::redact(text)
        .trim_end()
        .to_owned()
}

/// Run the check in the project folder itself. This is not clean
/// verification: the folder has no committed base.
pub(crate) fn check_folder(
    directory: &Path,
    command: &str,
    sandbox: &Sandbox,
    cancel: Option<&crate::subagents::Cancellation>,
) -> (CheckOutcome, String, String, Vec<String>) {
    let mut notices = Vec::new();
    let (outcome, excerpt, log) = run(directory, command, sandbox, &mut notices, cancel);
    (outcome, excerpt, log, notices)
}

fn output_tail(text: &str) -> String {
    let safe = crate::traces::TraceStore::redact(text);
    let safe = safe.trim_end();
    let mut start = safe.len().saturating_sub(4096);
    if let Some((offset, _)) = safe.match_indices('\n').rev().nth(59) {
        start = start.max(offset + 1);
    }
    while !safe.is_char_boundary(start) {
        start += 1;
    }
    safe[start..].to_owned()
}

#[derive(Clone, Copy)]
pub(crate) enum GitMode {
    Standard,
    PinnedLocal,
}

impl GitMode {
    fn command(self, dir: &Path) -> Result<Command, String> {
        let mut command = crate::execution::checkout_git(dir).map_err(|error| error.to_string())?;
        if matches!(self, Self::PinnedLocal) {
            crate::execution::local_git_checkout(&mut command);
        }
        Ok(command)
    }

    fn git(self, dir: &Path, args: &[&str]) -> Result<String, String> {
        let output = self
            .command(dir)?
            .args(["-c", "commit.gpgSign=false"])
            .args(args)
            .output()
            .map_err(|error| error.to_string())?;
        if output.status.success() {
            Ok(String::from_utf8_lossy(&output.stdout).trim().into())
        } else {
            Err(output_tail(&String::from_utf8_lossy(&output.stderr)))
        }
    }
}

struct VerifierCheckout<'a> {
    repo: &'a DisposableRepo,
    dir: PathBuf,
    cleaned: bool,
}

impl<'a> VerifierCheckout<'a> {
    fn remove(mut self) -> Result<(), String> {
        self.cleaned = true;
        remove_checkout(self.repo, &self.dir)
    }
}

impl std::ops::Deref for VerifierCheckout<'_> {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.dir
    }
}

impl AsRef<Path> for VerifierCheckout<'_> {
    fn as_ref(&self) -> &Path {
        &self.dir
    }
}

impl Drop for VerifierCheckout<'_> {
    fn drop(&mut self) {
        if !self.cleaned {
            self.cleaned = true;
            if remove_checkout(self.repo, &self.dir).is_err() {
                let _ = std::fs::remove_dir_all(&self.dir);
            }
        }
    }
}

fn checkout<'a>(
    repo: &'a DisposableRepo,
    label: &str,
    revision: &str,
    mode: GitMode,
) -> Result<VerifierCheckout<'a>, String> {
    let path = crate::types::scratch_root().join(format!("{label}-{}", Uuid::new_v4()));
    crate::execution::add_worktree(
        &repo.root,
        || mode.command(&repo.root),
        None,
        &path,
        revision,
    )
    .map_err(|error| format!("create verifier checkout: {}", output_tail(&error)))?;
    Ok(VerifierCheckout {
        repo,
        dir: path,
        cleaned: false,
    })
}

/// Verify a card in two clean checkouts: the untouched base and the base plus
/// only that card's deltas. Also run the shared tree to expose false positives
/// caused by unrelated dirty changes.
pub fn verify(
    repo: &DisposableRepo,
    ws: &Workspace,
    card_id: &str,
    regression_command: &str,
) -> Result<Verification, String> {
    verify_with_deltas(repo, card_id, &ws.deltas_for(card_id), regression_command)
}

/// Verify from a durable delta list. This lets a fresh CLI process verify a
/// patch recorded by an earlier run without keeping the workspace in memory.
pub fn verify_with_deltas(
    repo: &DisposableRepo,
    card_id: &str,
    deltas: &[Delta],
    regression_command: &str,
) -> Result<Verification, String> {
    verify_with_evidence(
        repo,
        card_id,
        deltas,
        regression_command,
        &Sandbox::default(),
        false,
        None,
    )
    .map(|(proof, _, _)| proof)
}

pub(crate) fn verify_with_evidence(
    repo: &DisposableRepo,
    card_id: &str,
    deltas: &[Delta],
    regression_command: &str,
    sandbox: &Sandbox,
    capture_patch: bool,
    cancel: Option<&crate::subagents::Cancellation>,
) -> Result<(Verification, FailedExcerpts, Option<CandidatePatch>), String> {
    let head = repo.git(&["rev-parse", "--verify", "HEAD"]);
    if !head.status.success() {
        return Err(format!(
            "resolve verifier base: {}",
            output_tail(&String::from_utf8_lossy(&head.stderr))
        ));
    }
    let base_revision = String::from_utf8_lossy(&head.stdout).trim().to_owned();
    verify_at_revision(
        repo,
        card_id,
        deltas,
        regression_command,
        sandbox,
        capture_patch,
        &base_revision,
        GitMode::Standard,
        cancel,
    )
}

/// Build an attributable candidate, but do not invoke any test command.
pub(crate) fn seal_without_checks(
    repo: &DisposableRepo,
    card_id: &str,
    deltas: &[Delta],
    base: Option<&str>,
    mode: GitMode,
) -> Result<(Verification, FailedExcerpts, Option<CandidatePatch>), String> {
    let base = match base {
        Some(base) => base.to_string(),
        None => mode.git(&repo.root, &["rev-parse", "--verify", "HEAD"])?,
    };
    let dir = checkout(repo, "phone-candidate", &base, mode)?;
    let result = (|| -> Result<_, String> {
        for delta in deltas {
            let destination = dir.join(&delta.path);
            if let Some(parent) = destination.parent() {
                std::fs::create_dir_all(parent).map_err(|err| err.to_string())?;
            }
            std::fs::write(destination, &delta.after).map_err(|err| err.to_string())?;
        }
        let patch = candidate_patch(&dir, deltas, mode)?;
        let revision = seal_candidate(&dir, &base, card_id, deltas, false, mode)?;
        Ok((patch, revision))
    })();
    let cleaned = dir.remove();
    let (patch, revision) = result?;
    cleaned?;
    Ok((
        Verification {
            card_id: card_id.into(),
            base_revision: base,
            candidate_revision: revision,
            regression_command: String::new(),
            base: CheckOutcome::NotRun,
            candidate: CheckOutcome::NotRun,
            shared_tree: CheckOutcome::NotRun,
            dirty_false_positive: false,
            sandbox_notices: Vec::new(),
        },
        FailedExcerpts {
            web_checks: None,
            base: String::new(),
            candidate: String::new(),
            logs: Vec::new(),
        },
        Some(patch),
    ))
}

pub(crate) fn verify_at_revision(
    repo: &DisposableRepo,
    card_id: &str,
    deltas: &[Delta],
    regression_command: &str,
    sandbox: &Sandbox,
    capture_patch: bool,
    base_revision: &str,
    mode: GitMode,
    cancel: Option<&crate::subagents::Cancellation>,
) -> Result<(Verification, FailedExcerpts, Option<CandidatePatch>), String> {
    let base_revision = base_revision.to_string();
    let mut sandbox_notices = Vec::new();
    check_cancel(cancel)?;
    let candidate_dir = checkout(repo, "verify-candidate", &base_revision, mode)?;

    let checked = (|| -> Result<_, String> {
        for delta in deltas {
            let target = candidate_dir.join(&delta.path);
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            std::fs::write(&target, &delta.after).map_err(|e| e.to_string())?;
        }
        let patch = capture_patch
            .then(|| candidate_patch(&candidate_dir, deltas, mode))
            .transpose()?;
        let revision = capture_patch
            .then(|| seal_candidate(&candidate_dir, &base_revision, card_id, deltas, true, mode))
            .transpose()?;
        if let Some(sha) = &revision {
            if web_only(
                &candidate_dir,
                &base_revision,
                sha,
                regression_command,
                sandbox,
                mode,
            ) {
                return Ok((None, patch, revision));
            }
        }
        let base = check_revision(
            repo,
            &base_revision,
            regression_command,
            sandbox,
            &mut sandbox_notices,
            mode,
            cancel,
        )?;
        check_cancel(cancel)?;
        let (check, output, log) = if let Some(sha) = &revision {
            check_revision(
                repo,
                sha,
                regression_command,
                sandbox,
                &mut sandbox_notices,
                mode,
                cancel,
            )?
        } else {
            run(
                &candidate_dir,
                regression_command,
                sandbox,
                &mut sandbox_notices,
                cancel,
            )
        };
        Ok((Some((base, (check, output, log))), patch, revision))
    })();
    let cleanup = candidate_dir.remove();
    let (checks, patch, sealed) = checked?;
    cleanup?;
    check_cancel(cancel)?;
    let Some(((base, base_output, base_log), (candidate, candidate_output, candidate_log))) =
        checks
    else {
        return verify_web(
            repo,
            card_id,
            &base_revision,
            sealed.as_deref().ok_or("Missing sealed candidate")?,
            patch,
            sandbox,
            mode,
            cancel,
        );
    };
    let applied = deltas;
    let candidate_revision = if let Some(sealed) = sealed {
        sealed
    } else if applied.is_empty() {
        base_revision.clone()
    } else {
        let mut ids: Vec<String> = applied.iter().map(|d| d.result_revision.clone()).collect();
        ids.sort();
        format!(
            "patch-{}",
            crate::types::revision_of(ids.join("").as_bytes())
        )
    };
    let (shared_tree, _, shared_log) = run(
        &repo.root,
        regression_command,
        sandbox,
        &mut sandbox_notices,
        cancel,
    );
    // The per-checkout cargo target must not stay behind in the wrapped
    // project directory; the worktree checkouts are removed whole below.
    let _ = std::fs::remove_dir_all(repo.root.join(".verify-target"));
    check_cancel(cancel)?;

    let result = Verification {
        card_id: card_id.to_string(),
        base_revision,
        candidate_revision,
        regression_command: regression_command.to_string(),
        base,
        candidate,
        shared_tree,
        dirty_false_positive: shared_tree == CheckOutcome::Passed
            && candidate == CheckOutcome::Failed,
        sandbox_notices,
    };

    Ok((
        result,
        FailedExcerpts {
            web_checks: None,
            base: base_output,
            candidate: candidate_output,
            logs: vec![
                ("base", base_log),
                ("candidate", candidate_log),
                ("shared_tree", shared_log),
            ],
        },
        patch,
    ))
}

fn web_only(
    dir: &Path,
    base: &str,
    candidate: &str,
    command: &str,
    sandbox: &Sandbox,
    mode: GitMode,
) -> bool {
    let Some(inputs) = sandbox.verification_root().or_else(|| {
        if sandbox.trusted_worktree(dir) {
            sandbox.verification_inputs.as_deref()
        } else {
            None
        }
    }) else {
        return false;
    };
    command == crate::policy::ProjectPolicy::DEFAULT_REVIEW_CHECK
        && inputs.join("web/node_modules").is_dir()
        && dir.join("web").symlink_metadata().is_ok_and(|m| m.is_dir())
        && ["web/package.json", "web/package-lock.json"]
            .iter()
            .all(|name| {
                let file = dir.join(name);
                file.symlink_metadata().is_ok_and(|m| m.is_file())
                    && std::fs::read(file).is_ok_and(|data| {
                        std::fs::read(inputs.join(name)).is_ok_and(|expected| data == expected)
                    })
            })
        && web_paths::eligible(dir, base, candidate, mode)
}

#[allow(clippy::too_many_arguments)]
fn verify_web(
    repo: &DisposableRepo,
    card: &str,
    base: &str,
    candidate: &str,
    patch: Option<CandidatePatch>,
    sandbox: &Sandbox,
    mode: GitMode,
    cancel: Option<&crate::subagents::Cancellation>,
) -> Result<(Verification, FailedExcerpts, Option<CandidatePatch>), String> {
    let mut notices = Vec::new();
    // Vite writes temporary files inside node_modules. Copy the immutable
    // snapshot inside the sandbox, never install from the network.
    let web = format!(
        "cp -a \"${{ENTROPY_WEB_MODULES:-/tmp/entropy-modules}}\" web/node_modules && {WEB_CHECK}"
    );
    let (baseline, base_excerpt, base_log) =
        check_revision(repo, base, &web, sandbox, &mut notices, mode, cancel)?;
    check_cancel(cancel)?;
    let (frontend, mut excerpt, mut log) =
        check_revision(repo, candidate, &web, sandbox, &mut notices, mode, cancel)?;
    check_cancel(cancel)?;
    let command = crate::policy::ProjectPolicy::DEFAULT_REVIEW_CHECK;
    let rust = if frontend == CheckOutcome::Passed {
        let (outcome, tail, full) = check_revision(
            repo,
            candidate,
            command,
            sandbox,
            &mut notices,
            mode,
            cancel,
        )?;
        check_cancel(cancel)?;
        excerpt = tail;
        log.push_str(&format!("\n$ {command}\n{full}"));
        outcome
    } else {
        CheckOutcome::NotRun
    };
    Ok((
        Verification {
            card_id: card.into(),
            base_revision: base.into(),
            candidate_revision: candidate.into(),
            regression_command: command.into(),
            base: baseline,
            candidate: if frontend == CheckOutcome::Passed {
                rust
            } else {
                frontend
            },
            shared_tree: CheckOutcome::NotRun,
            dirty_false_positive: false,
            sandbox_notices: notices,
        },
        FailedExcerpts {
            base: base_excerpt,
            candidate: excerpt,
            web_checks: Some((frontend, rust)),
            logs: vec![
                ("base", format!("$ {WEB_CHECK}\n{base_log}")),
                ("candidate", format!("$ {WEB_CHECK}\n{log}")),
            ],
        },
        patch,
    ))
}

pub(crate) fn git(dir: &std::path::Path, args: &[&str]) -> Result<String, String> {
    GitMode::Standard.git(dir, args)
}

fn commit_index(
    dir: &std::path::Path,
    base: &str,
    card: &str,
    checks: bool,
    mode: GitMode,
) -> Result<Revision, String> {
    let tree = mode.git(dir, &["write-tree"])?;
    let revision = mode.git(
        dir,
        &[
            "-c",
            "user.name=Entropy Verifier",
            "-c",
            "user.email=verifier@entropy.local",
            "commit-tree",
            &tree,
            "-p",
            base,
            "-m",
            &if checks {
                format!("Verified candidate for {card}")
            } else {
                format!("Candidate for {card} (checks not run)")
            },
        ],
    )?;
    mode.git(
        dir,
        &[
            "update-ref",
            &format!("refs/entropy/verified/{revision}"),
            &revision,
        ],
    )?;
    Ok(revision)
}

fn check_revision(
    repo: &DisposableRepo,
    sha: &str,
    command: &str,
    sandbox: &Sandbox,
    notices: &mut Vec<String>,
    mode: GitMode,
    cancel: Option<&crate::subagents::Cancellation>,
) -> Result<(CheckOutcome, String, String), String> {
    // Verify a fresh checkout of the same commit the publisher will push.
    let dir = checkout(repo, "verify-sealed", sha, mode)?;
    let checked = run(&dir, command, sandbox, notices, cancel);
    dir.remove()?;
    Ok(checked)
}

fn check_cancel(cancel: Option<&crate::subagents::Cancellation>) -> Result<(), String> {
    cancel
        .and_then(crate::subagents::Cancellation::reason)
        .map_or(Ok(()), |reason| Err(reason.into()))
}

fn seal_candidate(
    dir: &std::path::Path,
    base: &str,
    card: &str,
    deltas: &[Delta],
    checks: bool,
    mode: GitMode,
) -> Result<Revision, String> {
    let paths: std::collections::BTreeSet<_> = deltas.iter().map(|d| d.path.as_str()).collect();
    for batch in paths.into_iter().collect::<Vec<_>>().chunks(100) {
        let mut args = vec!["--literal-pathspecs", "add", "-f", "--"];
        args.extend_from_slice(batch);
        mode.git(dir, &args)?;
    }
    commit_index(dir, base, card, checks, mode)
}

/// Reapply only the verified candidate's delta onto a newly observed target.
/// Keep project checkouts untouched and stop if the patch no longer applies.
pub(crate) fn rebuild(
    repo: &DisposableRepo,
    card: &str,
    base: &str,
    candidate: &str,
    new_base: &str,
    command: &str,
    sandbox: &Sandbox,
) -> Result<(Revision, CheckOutcome), String> {
    let mode = GitMode::Standard;
    let base_dir = checkout(repo, "publish-base", new_base, mode)?;
    let (base_check, _, _) = run(&base_dir, command, sandbox, &mut Vec::new(), None);
    base_dir.remove()?;
    let dir = checkout(repo, "publish-candidate", new_base, mode)?;
    let result = (|| {
        // Send the binary patch as bytes. Converting to text could corrupt paths.
        let patch = crate::execution::controller_git()
            .current_dir(&dir)
            .args([
                "diff",
                "--binary",
                "--full-index",
                "--no-ext-diff",
                "--no-textconv",
                "--no-renames",
                "--src-prefix=a/",
                "--dst-prefix=b/",
                base,
                candidate,
                "--",
            ])
            .output()
            .map_err(|e| e.to_string())?;
        if !patch.status.success() {
            return Err("could not read the approved candidate delta".into());
        }
        if patch.stdout.is_empty() {
            return Err("the approved candidate has no changes".into());
        }
        let path = dir.with_extension("patch");
        std::fs::write(&path, patch.stdout).map_err(|e| e.to_string())?;
        let applied = mode
            .command(&dir)
            .and_then(|mut command| {
                command
                    .args(["-c", "commit.gpgSign=false", "apply", "--index", "--"])
                    .arg(&path)
                    .output()
                    .map_err(|error| error.to_string())
            })
            .and_then(|output| {
                if output.status.success() {
                    Ok(())
                } else {
                    Err(output_tail(&String::from_utf8_lossy(&output.stderr)))
                }
            });
        let _ = std::fs::remove_file(path);
        applied.map_err(|message| {
            format!("the approved patch does not apply on {new_base}: {message}")
        })?;
        let revision = commit_index(&dir, new_base, card, true, mode)?;
        let (check, log, _) = check_revision(
            repo,
            &revision,
            command,
            sandbox,
            &mut Vec::new(),
            mode,
            None,
        )?;
        if check != CheckOutcome::Passed {
            return Err(format!(
                "verification on {new_base} did not pass ({check:?}): {log}"
            ));
        }
        Ok((revision, base_check))
    })();
    let cleanup = dir.remove();
    let result = result?;
    cleanup?;
    Ok(result)
}

/// Read the candidate before the check can generate files or otherwise change
/// the checkout. Use the verifier's temporary index, never the live project.
fn candidate_patch(
    dir: &std::path::Path,
    deltas: &[Delta],
    mode: GitMode,
) -> Result<CandidatePatch, String> {
    if !deltas.is_empty() {
        let paths: std::collections::BTreeSet<_> = deltas.iter().map(|d| &d.path).collect();
        for batch in paths.into_iter().collect::<Vec<_>>().chunks(100) {
            let add = mode
                .command(dir)?
                .args([
                    "--literal-pathspecs",
                    "add",
                    "--intent-to-add",
                    "--force",
                    "--",
                ])
                .args(batch)
                .output()
                .map_err(|err| err.to_string())?;
            if !add.status.success() {
                return Err(format!(
                    "record candidate paths: {}",
                    output_tail(&String::from_utf8_lossy(&add.stderr))
                ));
            }
        }
    }
    patch_against(dir, "HEAD", None, mode)
}

fn patch_against(
    dir: &std::path::Path,
    base: &str,
    candidate: Option<&str>,
    mode: GitMode,
) -> Result<CandidatePatch, String> {
    let output = mode
        .command(dir)?
        .args([
            "-c",
            "core.quotePath=true",
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            "--no-renames",
            "--src-prefix=a/",
            "--dst-prefix=b/",
            "--output-indicator-new=+",
            "--output-indicator-old=-",
            "--output-indicator-context= ",
            "--unified=3",
            "--inter-hunk-context=0",
            base,
        ])
        .args(candidate)
        .arg("--")
        .output()
        .map_err(|err| err.to_string())?;
    if !output.status.success() {
        return Err(format!(
            "record candidate diff: {}",
            output_tail(&String::from_utf8_lossy(&output.stderr))
        ));
    }
    const LIMIT: usize = 256 * 1024;
    let text = String::from_utf8_lossy(&output.stdout);
    let truncated = text.len() > LIMIT;
    let text = if truncated {
        let end = crate::instructions::floor_boundary(&text, LIMIT);
        &text[..text[..end].rfind('\n').map_or(0, |line| line + 1)]
    } else {
        &text
    };
    Ok(CandidatePatch {
        text: text.into(),
        truncated,
    })
}

/// Seal only the new worker's attributed edits on top of the original
/// predecessor tree, but publish the full diff against the original base.
pub(crate) fn verify_rework(
    repo: &DisposableRepo,
    card_id: &str,
    deltas: &[Delta],
    command: &str,
    sandbox: &Sandbox,
    base_revision: &str,
    predecessor: &str,
    cancel: Option<&crate::subagents::Cancellation>,
) -> Result<(Verification, FailedExcerpts, Option<CandidatePatch>), String> {
    use crate::types::revision_of;
    if deltas.is_empty() {
        return Err("The rework produced no new attributed edits.".into());
    }
    if git(&repo.root, &["rev-parse", "--verify", "HEAD"])? != predecessor
        || git(&repo.root, &["show", "-s", "--format=%P", predecessor])? != base_revision
    {
        return Err("The original rework base no longer matches the verified predecessor.".into());
    }
    let mode = GitMode::Standard;
    let dir = checkout(repo, "verify-rework", predecessor, mode)?;
    let result = (|| {
        // Each successful edit advances the claim. Validate the chain in
        // observation order, anchored at the sealed predecessor for each file.
        let mut paths = std::collections::BTreeMap::<&str, Vec<&Delta>>::new();
        for delta in deltas {
            paths.entry(&delta.path).or_default().push(delta);
        }
        for edits in paths.values() {
            let delta = edits.last().unwrap();
            if std::path::Path::new(&delta.path)
                .components()
                .any(|part| !matches!(part, std::path::Component::Normal(name) if name != ".git"))
            {
                return Err("An attributed rework path is outside the candidate.".into());
            }
            let target = dir.join(&delta.path);
            let mut checked_path = dir.to_path_buf();
            for component in std::path::Path::new(&delta.path).components() {
                checked_path.push(component);
                if std::fs::symlink_metadata(&checked_path)
                    .is_ok_and(|metadata| metadata.file_type().is_symlink())
                {
                    return Err("An attributed rework path traverses a symbolic link.".into());
                }
            }
            let before = match std::fs::read(&target) {
                Ok(before) => before,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
                Err(error) => return Err(error.to_string()),
            };
            let mut expected = revision_of(&before);
            for edit in edits {
                if edit.card_id != card_id || edit.base_revision != expected {
                    return Err("An attributed rework edit does not match its predecessor.".into());
                }
                expected = revision_of(edit.after.as_bytes());
                if edit.result_revision != expected {
                    return Err(
                        "An attributed rework edit does not match its recorded result.".into(),
                    );
                }
            }
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
            }
            std::fs::write(target, &delta.after).map_err(|error| error.to_string())?;
        }
        let candidate = seal_candidate(&dir, base_revision, card_id, deltas, true, mode)?;
        let tree = |commit| git(&dir, &["show", "-s", "--format=%T", commit]);
        if tree(&candidate)? == tree(predecessor)? {
            return Err("The rework did not change the verified predecessor.".into());
        }
        let patch = patch_against(&dir, base_revision, Some(&candidate), mode)?;
        if patch.truncated || patch.text.trim().is_empty() {
            return Err("The rework does not have a complete, non-empty candidate patch.".into());
        }
        if web_only(&dir, base_revision, &candidate, command, sandbox, mode) {
            return verify_web(
                repo,
                card_id,
                base_revision,
                &candidate,
                Some(patch),
                sandbox,
                mode,
                cancel,
            );
        }
        let mut sandbox_notices = Vec::new();
        let (base, base_output, base_log) = check_revision(
            repo,
            base_revision,
            command,
            sandbox,
            &mut sandbox_notices,
            mode,
            cancel,
        )?;
        check_cancel(cancel)?;
        let (candidate_check, candidate_output, candidate_log) = check_revision(
            repo,
            &candidate,
            command,
            sandbox,
            &mut sandbox_notices,
            mode,
            cancel,
        )?;
        check_cancel(cancel)?;
        Ok((
            Verification {
                card_id: card_id.into(),
                base_revision: base_revision.into(),
                candidate_revision: candidate,
                regression_command: command.into(),
                base,
                candidate: candidate_check,
                shared_tree: CheckOutcome::NotRun,
                dirty_false_positive: false,
                sandbox_notices,
            },
            FailedExcerpts {
                web_checks: None,
                base: base_output,
                candidate: candidate_output,
                logs: vec![("base", base_log), ("candidate", candidate_log)],
            },
            Some(patch),
        ))
    })();
    let cleanup = dir.remove();
    let result = result?;
    cleanup?;
    Ok(result)
}

fn remove_checkout(repo: &DisposableRepo, dir: &std::path::Path) -> Result<(), String> {
    let output = crate::execution::worktree_turn(&repo.root, || {
        crate::execution::controller_git()
            .current_dir(&repo.root)
            .args(["worktree", "remove", "--force", "--"])
            .arg(dir)
            .output()
    })
    .map_err(|error| format!("remove verifier checkout: {error}"))?;
    if output.status.success() {
        Ok(())
    } else {
        Err(format!(
            "remove verifier checkout: {}",
            output_tail(&String::from_utf8_lossy(&output.stderr))
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::{run, CheckOutcome, GitMode};
    use crate::sandbox::{Mode, Sandbox};
    use crate::types::scratch_root;
    #[cfg(target_os = "linux")]
    use std::path::{Path, PathBuf};
    use uuid::Uuid;

    /// A scratch directory for one check run under test.
    fn scratch_dir(label: &str) -> std::path::PathBuf {
        let dir = scratch_root().join(format!("verifier-logs-{label}-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("create scratch dir");
        dir
    }

    /// Mode Off keeps every test on the unconfined path on any host.
    fn unconfined_sandbox() -> Sandbox {
        let mut sandbox = Sandbox::default();
        sandbox.settings.sandbox.mode = Mode::Off;
        sandbox
    }

    #[test]
    fn rework_checks_the_entire_revision_chain_and_seals_only_final_bytes() {
        let repo = crate::fixture::DisposableRepo::new("rework-chain");
        let base = repo.head();
        repo.write("app.rs", "predecessor\n");
        repo.git_ok(&["commit", "-am", "predecessor"]);
        let predecessor = repo.head();
        let ws = repo.workspace();
        for body in ["first\n", "second\n", "final\n"] {
            ws.apply_command_output("card", "app.rs", "worker", body)
                .unwrap();
        }
        let verify = |edits: &[super::Delta]| {
            super::verify_rework(
                &repo,
                "card",
                edits,
                "git status --short",
                &unconfined_sandbox(),
                &base,
                &predecessor,
                None,
            )
        };
        let edits = ws.deltas_for("card");
        let (checked, _, patch) = verify(&edits).unwrap();
        assert_eq!(checked.candidate, CheckOutcome::Passed);
        let patch = patch.unwrap().text;
        assert!(patch.contains("+final\n"));
        assert!(!patch.contains("+first\n") && !patch.contains("+second\n"));
        assert_eq!(repo.head(), predecessor);
        for i in 0..edits.len() {
            let mut stale = edits.clone();
            stale[i].base_revision = crate::types::revision_of(b"unrecorded");
            assert!(verify(&stale).is_err());
        }
        let mut corrupt = edits.clone();
        corrupt[0].after = "not recorded".into();
        assert!(verify(&corrupt).is_err());
        let mut foreign = edits;
        foreign[1].card_id = "other".into();
        assert!(verify(&foreign).is_err());
    }

    #[test]
    fn a_final_error_beyond_the_excerpt_limit_stays_in_the_full_log() {
        // The bounded failure excerpt keeps at most the last 4 KiB, so the
        // head of a final error longer than that is lost there. The full
        // log must keep every byte of the failing run instead.
        let dir = scratch_dir("huge-error");
        let script = r#"
i=0
while [ "$i" -lt 200 ]; do
  printf 'filler line %03d of the regression run\n' "$i"
  i=$((i + 1))
done
printf 'FATAL-START'
head -c 6000 /dev/zero | tr '\0' 'x'
printf 'FATAL-END'
exit 1
"#;
        let mut notices = Vec::new();
        let (outcome, excerpt, log) = run(&dir, script, &unconfined_sandbox(), &mut notices, None);
        assert_eq!(outcome, CheckOutcome::Failed);
        // The existing bounded excerpt behaviour is unchanged.
        assert!(excerpt.len() <= 4096, "excerpt grew past the 4 KiB bound");
        assert!(!excerpt.contains("FATAL-START"));
        // The full log keeps the head of the final error and all earlier output.
        assert!(log.contains("FATAL-START"));
        assert!(log.contains("FATAL-END"));
        assert!(log.contains("filler line 000"));
        assert!(log.len() > excerpt.len());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_full_log_redacts_secrets() {
        let dir = scratch_dir("secrets");
        let script = r#"
printf 'api_key=sk-ant-api03-SUPERSECRETVALUE123\n'
printf 'ghp_ABCDEFGHIJKLMNOPQRSTUVWX1234567890\n'
exit 1
"#;
        let mut notices = Vec::new();
        let (outcome, _excerpt, log) = run(&dir, script, &unconfined_sandbox(), &mut notices, None);
        assert_eq!(outcome, CheckOutcome::Failed);
        assert!(!log.contains("SUPERSECRETVALUE123"));
        assert!(!log.contains("ghp_ABCDEFGHIJKLMNOPQRSTUVWX1234567890"));
        assert!(log.contains("[redacted]"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_passing_run_keeps_its_output_in_the_full_log() {
        let dir = scratch_dir("passing");
        let script = r#"
printf 'all 12 checks passed\n'
printf 'candidate revision verified\n'
"#;
        let mut notices = Vec::new();
        let (outcome, excerpt, log) = run(&dir, script, &unconfined_sandbox(), &mut notices, None);
        assert_eq!(outcome, CheckOutcome::Passed);
        // Success keeps no bounded excerpt, as before.
        assert_eq!(excerpt, "");
        assert!(log.contains("all 12 checks passed"));
        assert!(log.contains("candidate revision verified"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    #[cfg(target_os = "linux")]
    #[ignore = "requires a host-prepared Entropy verification snapshot and bubblewrap"]
    fn offline_entropy_inputs_smoke() {
        let inputs = PathBuf::from(std::env::var_os("ENTROPY_TEST_INPUTS").unwrap());
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap();
        let repo = crate::fixture::DisposableRepo::wrap(root.to_owned());
        let sandbox = Sandbox {
            verification_inputs: Some(inputs),
            ..Default::default()
        };
        let web = format!(
            "cp -a /tmp/entropy-modules web/node_modules && {}",
            super::WEB_CHECK
        );
        let (status, tail, _) = super::check_revision(
            &repo,
            &repo.head(),
            &web,
            &sandbox,
            &mut vec![],
            GitMode::Standard,
            None,
        )
        .unwrap();
        assert_eq!(status, CheckOutcome::Passed, "{tail}");
        let (status,tail,log) = super::check_revision(&repo,&repo.head(),
            "set -e; /tmp/sccache --start-server; export RUSTC_WRAPPER=/tmp/sccache CARGO_INCREMENTAL=0; cargo build --offline --locked -p harness --lib; /tmp/sccache --show-stats",
            &sandbox,&mut vec![],GitMode::Standard,None).unwrap();
        assert_eq!(status, CheckOutcome::Passed, "{tail}");
        let hits = log
            .lines()
            .find(|line| line.starts_with("Cache hits (Rust)"))
            .unwrap();
        println!("{hits}");
        assert!(
            hits.split_whitespace()
                .last()
                .unwrap()
                .parse::<usize>()
                .unwrap()
                > 0
        );
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn compiler_seed_is_project_scoped_and_read_only() {
        if !crate::sandbox::runtime().available {
            return;
        }
        let repo = crate::fixture::DisposableRepo::new("compiler-seed");
        let inputs = crate::fixture::DisposableRepo::new("trusted-inputs");
        inputs.write("compiler/marker", "seed");
        inputs.write("sccache", "#!/bin/sh\nexit 1\n");
        repo.write(
            "verification-inputs.json",
            &serde_json::json!({"trusted":inputs.root}).to_string(),
        );
        assert!(super::inputs(&repo.root, "other").is_none());
        let sandbox = Sandbox {
            verification_inputs: super::inputs(&repo.root, "trusted"),
            ..Default::default()
        };
        let (result,_,log) = run(&repo.root, "test -f /tmp/compiler/marker && ! touch /tmp/compiler/new && test -n \"$SCCACHE_SERVER_UDS\"", &sandbox,&mut vec![],None);
        assert_eq!(result, CheckOutcome::Passed, "{log}");
        assert!(!inputs.path("compiler/new").exists());
        let (result, _, _) = run(
            &repo.root,
            "test ! -e /tmp/compiler/marker && test -z \"$RUSTC_WRAPPER\"",
            &Sandbox::default(),
            &mut vec![],
            None,
        );
        assert_eq!(result, CheckOutcome::Passed);
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn web_only_verifies_sealed_candidate_without_running_shared_tree() {
        if !crate::sandbox::runtime().available || !Path::new("/usr/bin/npm").exists() {
            return;
        }
        let repo = crate::fixture::DisposableRepo::new("web-fast");
        let inputs = crate::fixture::DisposableRepo::new("web-inputs");
        let package = r#"{"scripts":{"test":"echo WEB_TEST && grep good src/app.js","build":"echo WEB_BUILD && touch ../generated"}}"#;
        for root in [&repo, &inputs] {
            root.write("web/package.json", package);
            root.write("web/package-lock.json", "{}");
        }
        inputs.write("web/node_modules/fixture", "test");
        repo.write("web/src/app.js", "good baseline");
        repo.write(
            "Cargo.toml",
            "[package]\nname='probe'\nversion='0.1.0'\nedition='2021'\n",
        );
        repo.write(
            "src/lib.rs",
            r#"#[test] fn clean(){
                assert!(!std::path::Path::new("generated").exists());
                assert!(!include_str!("../web/src/app.js").contains("reject"));
            }"#,
        );
        repo.git_ok(&["add", "web", "Cargo.toml", "src"]);
        repo.git_ok(&["commit", "-qm", "fixture"]);
        let sandbox = Sandbox {
            verification_inputs: Some(inputs.root.clone()),
            ..Default::default()
        };
        for (source, expected, rust) in [
            ("good candidate", CheckOutcome::Passed, CheckOutcome::Passed),
            ("bad", CheckOutcome::Failed, CheckOutcome::NotRun),
            (
                "good web, reject in Rust",
                CheckOutcome::Failed,
                CheckOutcome::Failed,
            ),
        ] {
            let delta = crate::attribution::Delta {
                card_id: "card-web".into(),
                path: "web/src/app.js".into(),
                owner: "worker".into(),
                claim_generation: 1,
                base_revision: repo.baseline_revision("web/src/app.js"),
                result_revision: crate::types::revision_of(source.as_bytes()),
                after: source.into(),
                recorded_at: chrono::Utc::now(),
            };
            let (v, logs, _) = super::verify_at_revision(
                &repo,
                "card-web",
                &[delta],
                "cargo test --quiet",
                &sandbox,
                true,
                &repo.head(),
                GitMode::Standard,
                None,
            )
            .unwrap();
            assert_eq!(v.shared_tree, CheckOutcome::NotRun);
            assert_eq!(v.base, CheckOutcome::Passed, "{:?}", logs.logs);
            assert_eq!(v.candidate, expected, "{:?}", logs.logs);
            assert!(logs.logs[0].1.contains("WEB_BUILD"));
            let candidate = &logs.logs[1].1;
            assert!(candidate.contains("WEB_TEST"));
            assert_eq!(
                candidate.contains("running 1 test"),
                rust != CheckOutcome::NotRun
            );
            assert_eq!(logs.web_checks.unwrap().1, rust);
        }
    }

    #[test]
    #[cfg(target_os = "linux")]
    #[ignore = "runs the full default check with host-prepared Entropy inputs"]
    fn entropy_worktree_verification() {
        use crate::resource_guard::{Scope, Store};
        let state = crate::fixture::DisposableRepo::new("cold-verify-state");
        let root = PathBuf::from(std::env::var_os("ENTROPY_TEST_CHECKOUT").unwrap());
        let repo = crate::fixture::DisposableRepo::wrap(root.clone());
        std::fs::create_dir(state.path("profile-memory")).unwrap();
        state.write(
            "trusted-worktrees.json",
            &serde_json::json!({"entropy":root}).to_string(),
        );
        let sandbox = Sandbox {
            state_dir: Some(state.root.clone()),
            trusted_checkout: crate::sandbox::trusted_checkout(&state.root, "entropy", &root),
            verification_inputs: Some(PathBuf::from(
                std::env::var_os("ENTROPY_TEST_INPUTS").unwrap(),
            )),
            resources: Some(Scope::new(
                std::sync::Arc::new(Store::open(&state.root).unwrap()),
                "cold-check",
                None,
                None,
            )),
            ..unconfined_sandbox()
        };
        let mut notices = vec![];
        let (status, tail, log) = super::check_revision(
            &repo,
            &repo.head(),
            crate::policy::ProjectPolicy::DEFAULT_REVIEW_CHECK,
            &sandbox,
            &mut notices,
            GitMode::Standard,
            None,
        )
        .unwrap();
        println!("{log}");
        assert!(
            notices.iter().any(|s| s.contains("operator-authorized")),
            "{notices:?}"
        );
        assert_eq!(status, CheckOutcome::Passed, "{tail}");
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn trusted_worktree_allows_nested_verification_only_for_pinned_checkout() {
        use crate::fixture::DisposableRepo;
        let state = DisposableRepo::new("trust-state");
        let repo = DisposableRepo::new("trust-project");
        let other = DisposableRepo::new("other-project");
        std::fs::create_dir(state.path("profile-memory")).unwrap();
        state.write(
            "trusted-worktrees.json",
            &serde_json::json!({"trusted":repo.root}).to_string(),
        );
        let mut sandbox = unconfined_sandbox();
        sandbox.state_dir = Some(state.root.clone());
        sandbox.trusted_checkout =
            crate::sandbox::trusted_checkout(&state.root, "trusted", &repo.root);
        assert!(crate::sandbox::trusted_checkout(&state.root, "other", &repo.root).is_none());
        assert!(crate::sandbox::trusted_checkout(&state.root, "trusted", &other.root).is_none());
        let dir = super::checkout(&repo, "trust-test", &repo.head(), GitMode::Standard).unwrap();
        assert!(!sandbox.trusted_worktree(&repo.root));
        assert!(sandbox.trusted_worktree(&dir));
        let command = crate::policy::ProjectPolicy::DEFAULT_REVIEW_CHECK;
        sandbox.verification_inputs = Some(state.root.clone());
        assert!(!super::extended_check(&dir, command, &sandbox));
        state.write("cargo-check-30m", "");
        assert!(super::extended_check(&dir, command, &sandbox));
        let mut worker = sandbox.clone();
        worker.settings.sandbox.mode = Mode::Required;
        worker.settings.sandbox.network = crate::sandbox::Network::None;
        assert!(!super::card_verifier(worker.clone(), Mode::Off).trusted_worktree(&dir));
        state.write("trusted-specialist-verification", "");
        let verifier = super::card_verifier(worker.clone(), Mode::Off);
        assert!(super::extended_check(&dir, command, &verifier));
        assert!(!worker.trusted_worktree(&dir));
        assert!(!verifier.trusted_worktree(&repo.root));
        assert!(!verifier.trusted_worktree(&other.root));
        assert!(!super::card_verifier(worker.clone(), Mode::Required).trusted_worktree(&dir));
        worker.settings.offline = true;
        assert!(!super::card_verifier(worker.clone(), Mode::Off).trusted_worktree(&dir));
        worker.settings.offline = false;
        worker.settings.verification_command = Some("custom".into());
        assert!(!super::card_verifier(worker, Mode::Off).trusted_worktree(&dir));
        assert!(!super::extended_check(&dir, super::WEB_CHECK, &sandbox));
        assert!(!super::extended_check(&other.root, command, &sandbox));
        sandbox.read_only = true;
        assert!(!sandbox.trusted_worktree(&dir));
        sandbox.read_only = false;
        sandbox.settings.offline = true;
        assert!(!super::extended_check(&dir, command, &sandbox));
        assert!(!sandbox.trusted_worktree(&dir));
        sandbox.settings.offline = false;
        let nested = "bwrap --unshare-all --unshare-user --disable-userns --ro-bind /usr /usr --ro-bind /lib /lib --ro-bind /lib64 /lib64 --proc /proc /usr/bin/true";
        let mut notices = vec![];
        let (status, _, log) = run(&dir, nested, &verifier, &mut notices, None);
        dir.remove().unwrap();
        assert_eq!(status, CheckOutcome::Passed, "{log}");
        assert!(notices.iter().any(|s| s.contains("unconfined")));
        assert_ne!(
            run(&other.root, nested, &sandbox, &mut vec![], None).0,
            CheckOutcome::Passed
        );
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn verifier_distinguishes_expired_hold_from_exit_124() {
        use crate::resource_guard::{Scope, Store, HOLD_TIMEOUT};
        let repo = crate::fixture::DisposableRepo::new("hold-expiry");
        let state = crate::fixture::DisposableRepo::new("hold-state");
        let mut sandbox = unconfined_sandbox();
        sandbox.resources = Some(
            Scope::new(
                std::sync::Arc::new(Store::open(&state.root).unwrap()),
                "fixture",
                None,
                None,
            )
            .explicit("build", false, Some(1)),
        );
        let mut notices = Vec::new();
        let (status, _, _) = run(&repo.root, "exit 124", &sandbox, &mut notices, None);
        assert_eq!(status, CheckOutcome::Failed);
        let (v, logs, _) = super::verify_at_revision(
            &repo,
            "fixture",
            &[],
            "echo compiling; sleep 5",
            &sandbox,
            false,
            &repo.head(),
            GitMode::Standard,
            None,
        )
        .unwrap();
        assert_eq!(v.base, CheckOutcome::NotRun);
        assert_eq!(v.candidate, CheckOutcome::NotRun);
        assert_eq!(v.shared_tree, CheckOutcome::NotRun);
        assert_eq!(
            v.sandbox_notices
                .iter()
                .filter(|s| s.as_str() == HOLD_TIMEOUT)
                .count(),
            1
        );
        assert!(logs.logs[0].1.contains("compiling"));
        assert!(logs.logs[0].1.contains(HOLD_TIMEOUT));
    }

    #[test]
    fn every_phase_is_logged_under_its_own_key() {
        let repo = crate::fixture::DisposableRepo::new("verifier-phase-logs");
        let (result, excerpts, patch) = super::verify_at_revision(
            &repo,
            "card-phase-logs",
            &[],
            r#"printf 'phase output\n'"#,
            &unconfined_sandbox(),
            false,
            &repo.head(),
            GitMode::Standard,
            None,
        )
        .expect("verification runs");
        assert_eq!(result.base, CheckOutcome::Passed);
        assert_eq!(result.candidate, CheckOutcome::Passed);
        assert_eq!(result.shared_tree, CheckOutcome::Passed);
        let keys: Vec<&str> = excerpts.logs.iter().map(|(key, _)| *key).collect();
        assert_eq!(keys, ["base", "candidate", "shared_tree"]);
        for (_, log) in &excerpts.logs {
            assert!(log.contains("phase output"));
        }
        assert!(patch.is_none());
    }

    /// Run one check in a trusted linked checkout, as the controller does on
    /// the host, and return its outcome and the `TMPDIR` that it saw.
    #[cfg(target_os = "linux")]
    fn trusted_check(
        tail: &str,
        cancel: Option<&crate::subagents::Cancellation>,
        hold: Option<u64>,
        marker: &Path,
    ) -> (CheckOutcome, PathBuf) {
        use crate::fixture::DisposableRepo;
        let state = DisposableRepo::new("tmp-state");
        let repo = DisposableRepo::new("tmp-project");
        std::fs::create_dir(state.path("profile-memory")).unwrap();
        state.write(
            "trusted-worktrees.json",
            &serde_json::json!({"trusted":repo.root}).to_string(),
        );
        let mut sandbox = unconfined_sandbox();
        sandbox.state_dir = Some(state.root.clone());
        sandbox.trusted_checkout =
            crate::sandbox::trusted_checkout(&state.root, "trusted", &repo.root);
        if let Some(hold) = hold {
            sandbox.resources = Some(
                crate::resource_guard::Scope::new(
                    std::sync::Arc::new(crate::resource_guard::Store::open(&state.root).unwrap()),
                    "fixture",
                    None,
                    None,
                )
                .explicit("build", false, Some(hold)),
            );
        }
        let dir = super::checkout(&repo, "tmp-test", &repo.head(), GitMode::Standard).unwrap();
        assert!(sandbox.trusted_worktree(&dir));
        let command = format!("printf %s \"$TMPDIR\" > '{}'\n{tail}", marker.display());
        let (status, _, _) = run(&dir, &command, &sandbox, &mut Vec::new(), cancel);
        dir.remove().unwrap();
        (
            status,
            PathBuf::from(std::fs::read_to_string(marker).unwrap()),
        )
    }

    #[cfg(target_os = "linux")]
    fn assert_private_and_removed(tmp: &Path) {
        assert_eq!(tmp.parent(), Some(scratch_root().as_path()), "{tmp:?}");
        let name = tmp.file_name().unwrap().to_str().unwrap();
        assert!(name.starts_with("vt-") && name.len() == 11, "{tmp:?}");
        assert!(!tmp.exists(), "{tmp:?} was not removed");
        assert!(scratch_root().is_dir());
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn a_check_gets_a_private_temporary_directory_that_is_removed() {
        let outside = scratch_dir("tmp-outside");
        std::fs::write(outside.join("keep"), "keep").unwrap();
        // A read-only subdirectory and a link that leaves the private directory.
        let fill = format!(
            "mkdir -p \"$TMPDIR/a/b\" && touch \"$TMPDIR/a/b/file\" && \
             ln -s '{}' \"$TMPDIR/a/link\" && chmod 500 \"$TMPDIR/a/b\"",
            outside.display()
        );
        let mut seen = Vec::new();
        for (tail, expected) in [
            (fill.clone(), CheckOutcome::Passed),
            (format!("{fill}\nexit 1"), CheckOutcome::Failed),
        ] {
            let marker = outside.join("marker");
            let (status, tmp) = trusted_check(&tail, None, None, &marker);
            assert_eq!(status, expected);
            assert_private_and_removed(&tmp);
            assert!(outside.join("keep").exists());
            seen.push(tmp);
        }
        assert_ne!(seen[0], seen[1]);
        let marker = outside.join("marker");
        let (status, tmp) =
            trusted_check("touch \"$TMPDIR/file\"; sleep 30", None, Some(1), &marker);
        assert_eq!(status, CheckOutcome::NotRun);
        assert_private_and_removed(&tmp);
        std::fs::remove_dir_all(&outside).unwrap();
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn a_cancelled_check_removes_its_temporary_directory() {
        let outside = scratch_dir("tmp-cancel");
        let marker = outside.join("marker");
        let controller = crate::controller::Controller::open_fixture(
            &crate::controller::Controller::scratch("tmp-cancel"),
            1,
        )
        .unwrap();
        let session = controller
            .sessions
            .create("worker", "project", "cancel")
            .unwrap();
        let cancel = crate::subagents::Cancellation::new(&controller.sessions, &session.id);
        let started = outside.join("started");
        let (status, tmp) = std::thread::scope(|threads| {
            threads.spawn(|| {
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
                while !started.exists() && std::time::Instant::now() < deadline {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                controller
                    .sessions
                    .stop(&session.id, Some("project"))
                    .unwrap();
            });
            trusted_check(
                &format!("touch \"$TMPDIR/file\" '{}'; sleep 30", started.display()),
                Some(&cancel),
                None,
                &marker,
            )
        });
        assert_eq!(status, CheckOutcome::NotRun);
        assert_private_and_removed(&tmp);
        std::fs::remove_dir_all(&outside).unwrap();
    }

    #[test]
    fn low_disk_space_is_measured_by_the_controller_only() {
        use super::{run, FREE_BYTES, LOW_DISK};
        let repo = crate::fixture::DisposableRepo::new("verifier-disk");
        let low = |notices: &[String]| notices.iter().any(|n| n.starts_with(LOW_DISK));
        let check = |command: &str| {
            let mut notices = Vec::new();
            let (outcome, ..) = run(&repo.root, command, &Sandbox::default(), &mut notices, None);
            assert_eq!(outcome, CheckOutcome::Failed, "{notices:?}");
            notices
        };
        assert!(!low(&check("echo 'No space left on device'; exit 1")));
        FREE_BYTES.set(Some(1024 * 1024));
        let notices = check("exit 1");
        FREE_BYTES.set(None);
        assert!(low(&notices), "{notices:?}");
    }

    #[test]
    fn verifier_remove_checkout_uses_worktree_turn_and_cleans_up_on_panic() {
        let repo = crate::fixture::DisposableRepo::new("verifier-wt-turn");
        let mut dir = super::checkout(&repo, "turn-rm", &repo.head(), GitMode::Standard).unwrap();
        let dir_path = dir.to_path_buf();
        dir.cleaned = true;
        let (send, done) = std::sync::mpsc::channel();
        let thread = crate::execution::worktree_turn(&repo.root, || {
            let repo_root = repo.root.clone();
            let dir_copy = dir_path.clone();
            let handle = std::thread::spawn(move || {
                let wrapped = crate::fixture::DisposableRepo::wrap(repo_root);
                let result = super::remove_checkout(&wrapped, &dir_copy);
                send.send(result).unwrap();
            });
            assert!(
                done.recv_timeout(std::time::Duration::from_millis(200))
                    .is_err(),
                "remove_checkout must wait for worktree_turn"
            );
            handle
        });
        done.recv_timeout(std::time::Duration::from_secs(60))
            .unwrap()
            .unwrap();
        thread.join().unwrap();
        assert!(!dir_path.exists());

        let panic_checkout =
            super::checkout(&repo, "panic-rm", &repo.head(), GitMode::Standard).unwrap();
        let panic_path = panic_checkout.to_path_buf();
        assert!(panic_path.exists());
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = panic_checkout;
            panic!("simulated verifier panic");
        }));
        assert!(outcome.is_err());
        assert!(!panic_path.exists(), "guard must remove checkout on panic");
        let list = repo.git(&["worktree", "list", "--porcelain"]);
        assert!(list.status.success());
        let panic_name = panic_path.file_name().unwrap().as_encoded_bytes();
        assert!(
            !list
                .stdout
                .windows(panic_name.len())
                .any(|chunk| chunk == panic_name),
            "panic-dropped checkout must be unregistered from git"
        );

        #[cfg(unix)]
        {
            use std::ffi::OsStr;
            use std::os::unix::ffi::OsStrExt;
            let name = format!("verifier-nonutf8-{}-", Uuid::new_v4());
            let mut bytes = name.into_bytes();
            bytes.push(0xff);
            let non_utf8 = scratch_root().join(OsStr::from_bytes(&bytes));
            let _ = std::fs::remove_dir_all(&non_utf8);
            crate::execution::add_worktree(
                &repo.root,
                || GitMode::Standard.command(&repo.root),
                None,
                &non_utf8,
                &repo.head(),
            )
            .unwrap();
            super::remove_checkout(&repo, &non_utf8).unwrap();
            assert!(!non_utf8.exists());
        }
    }
}
